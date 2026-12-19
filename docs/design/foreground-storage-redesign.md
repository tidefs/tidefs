# Foreground storage redesign: independent placement, ordered durability

**Status: design proposal, not implemented.** The current TideFS path was
traced at `fafc6997cfe2e14b0e6f717aca7f7632e12c8001`. The private
host-worker experiment and the installed baselines below are separate
results. This design changes where work and authority sit. It does not
reduce the durability contract or change deployed Pools.

## Succession design and acceptance

### Keep fixed-read range assembly

For a read-only local FUSE import, the [paced worker comparison](../../validation/owner-cache-scan/README.md#compare-the-read-only-worker-at-a-fixed-scan-rate)
shows that bounded workers let warm hits progress, but increase cold
latency. Keep that separation. At `tidefs/tidefs@9ad6aa0168`, the member
reader verifies a plain frame, then assembles another buffer even when
the entire requested range is inside that frame.

The [single-frame trial](../../validation/owner-cache-scan/README.md#keep-the-existing-fixed-read-copy)
passed the byte checks but did not show a repeatable cold-latency win.
Keep assembly. The prototype let FUSE use a range inside the original
allocation after the same frame checks. It preserved reply and cache
fill boundaries and left worker limits unchanged. It saved one buffer
per qualifying read, not a member transfer. The result does not justify
changing the reply interface or holding frame allocations through FUSE
completion. Locate a larger cold cost before proposing another handoff.

The [read-only worker trace](../../validation/owner-cache-scan/README.md#locate-cold-time-in-the-read-only-worker)
places more time in member work and range assembly than in worker
admission, handoff or planning. A [scheduler trace](../../validation/owner-cache-scan/README.md#split-member-time-by-worker-scheduler-state)
found no blocking in that stage on the RAM-backed member. Keep worker
credit and handoff unchanged. The cache can avoid this work on a hit;
check for repeat misses under mixed pressure before changing the
one-pass scan policy. The guest trace does not measure storage wait on
a physical member or CPU time lost to host preemption.

### Keep scan protection for a formerly hot set

At `tidefs/tidefs@c9b6aa3be8`, the mounted owner checks the current byte
charge first. If the dataset is full and the clock is entirely hot,
`HotScan::Full` remembers the skipped inode, generation, and width. A
repeat can enter the normal refill path. The current clock and byte
accounting still decide which payload to evict. The prior heat of an
evicted copy does not authorize a new fill.

The [one-pass replay fixture](../../validation/mounted-ram-admission/README.md#replay-a-formerly-hot-set-once)
uses the same history and requests until the end of B's first replay.
Only then does the reader resume A or repeat B. Remembering that B
used to be hot cannot distinguish these two cases in time to admit B
on that pass. Holding both full payloads requires more memory; giving B
space in the existing budget removes some of A. Keep the current policy
rather than giving historical heat authority to evict A.

To improve under the same byte limit, test changes that reduce the work
of a returning miss without consuming more resident payload. Compare
against the current owner at the same offered rate and use both replay
continuations. Reject a change that raises owner misses or backing reads
on either return-to-A pass, exceeds the current charge or adds sibling
grants. A lower fill count alone does not qualify: require faster
scheduled completion on repeat B with exact mounted and reimported
bytes, and track any work done before the repeat. Keep owner telemetry,
normal miss recovery and the on-disk contract unchanged.

The [member trace](../../validation/mounted-ram-admission/README.md#identify-the-member-reads)
separates foreground misses from idle reclaim. In this singleton
fixture, the foreground reads on each miss include the full file body;
the hit passes issued no foreground member reads. Keep foreground
miss delivery and reclaim scheduling as separate experiments. Compare
scheduled completion without tracing and do not trade away reclaim
progress or any current placement, integrity, or durability checks.

### Keep the second-window refusal at the byte limit

An [equal-byte exchange](../../validation/mounted-ram-admission/README.md#count-misses-after-a-cold-copy-returns)
kept two repeated windows without raising the charge, but lost more
hits than it gained. The returning 8 KiB file could refill by evicting
a larger clock-head copy. Rereading the remaining files in clock order
then displaced the next copy on each refill. Keep the existing
refusal. In the [return-order control](../../validation/mounted-ram-admission/README.md#vary-the-return-order-and-read-the-set-twice),
reverse order saved three misses but increased fill bytes 52-fold.
Putting the evicted file last delayed the cascade, but the next pass
still missed on the entire whole-file set. Check the first refill's
victim size and measure at least two return passes before considering
another mixed-width exchange.

### Keep dataset headroom for competing arrivals

Storing the union of two overlapping interior windows costs one extra
page. That saved repeated backing reads, but spending the headroom
forced a later 4 KiB admission to evict a 128 KiB file. In the
[mounted return test](../../validation/mounted-ram-admission/README.md#measure-the-shared-pages-competition-for-headroom),
that first eviction led to 129 misses on each of two passes. Restore
the previous window policy. Future growth proposals must account for
the bytes needed by later admissions, not just the victim at refill time.

### Keep the raw 2+1 dependency readback on the owner

The [matched result](../../validation/performance/hosted-ec/OPTIMIZED-WRITE.md#join-member-readbacks)
missed the gate below. Keep the serial path. The next write design has to
change the unit of ownership or the persistence rounds of a complete
transaction, not move another isolated verifier.

The [optimized mounted write baseline](../../validation/performance/hosted-ec/OPTIMIZED-WRITE.md)
puts almost all owner CPU on one thread. Use one immutable dependency batch
as the unit of work. Once every member flush has succeeded, each of the
three direct Stores owns a separate bounded readback buffer and frame scan.
Use the existing Pool and host worker admission to run up to two scans
beside the owner. If slots or threads are unavailable, scan those members
inline. Do not copy buffers or add a queue. Shared backing still serializes
member flushes; this change targets CPU time, not device independence.

Keep the Pool owner through the join. A failed scan or missing worker result
fences the batch with the existing recovery path. Collect every admitted
scan even after a failure, returning the first error in roster order. No
worker can validate a whole receipt, publish a root or change custody. The
owner still verifies exact payloads, shard placements and receipts, carries
pending work through the full dependency barrier, and selects the root in
the existing order. No format switch or recovery fallback is needed.

Use the matched eight-client FUSE/RAIDZ1 fixture in the baseline. Require
at least a 10% improvement in both mounted throughput and p95 in two
rotated optimized series, exact cold bytes, and exact predecessor recovery
when a scan fails on each of the three members. Inject errors on the active
path and show the joined scans finish before the failure reaches FUSE. Run
with no extra-worker credit as a serial control. Reject the candidate
if the gain fails or if it moves rather than reduces the work, including
through clean export. This does not replace the OpenZFS release target.

### Keep the existing raw 2+1 Store drain

The [receipt-owned root trial](../../validation/performance/hosted-ec/OPTIMIZED-WRITE.md#receipt-owned-root-shards)
removed the duplicate Store transaction for canonical root shards on the
complete direct roster. It reused exact immutable seals only when no
independent Store work remained. It did not meet the mounted performance
gate. Keep the existing publisher and drains. Do not retry this scoped
change as the next route to parity: it leaves independent content, metadata,
and root publication turns intact.

The next implementation changes the units of allocation and durable
publication. A physical append frontier cannot serve as both allocator and
recovery index once independent writes can complete out of order. Moving an
unchanged Store call to another thread does not solve that. A useful local
fix may ship on its own merits; it does not advance this redesign unless it
removes an identified architectural constraint and is used by the new path.

This is a proposal under the [Product Contract](../../README.md), not a claim
of parity or a new format authorization. It applies the design workflow in
[CONTRIBUTING.md](../../CONTRIBUTING.md#architecture-first-work). The later
sections retain the detailed contracts and previous experiments. Where a
private trial used a fixed pair of slots, a speculative append after a gap,
or a separate executor join, that trial is evidence, not the target.

### Mapped singleton turnover at saturation

The 256 MiB mixed loop case isolates a limit inside Store. With the
truncate selected before it returns, Strict can refill 264,241,152 bytes
on its first replacement pass, complete 2,649 overlapping named flushes
across five refills, and reopen cold without changing the member. It
still loses file length on every refill. The failing allocation is for
one contiguous 131,116-byte encoded chunk when 344,064 bytes are free
in aggregate but the largest usable run is 40,960 bytes. Changing the
global chunk grain to 32 KiB loses first-fill capacity; 512 KiB passes
first-fill capacity but fails replacement. Packing wide bodies first
and using smaller gaps for metadata reduced the first refill to
41,549,824 bytes. Neither a fixed reserve lane nor a weaker reserve
addresses this geometry.

Test a bounded run list for a detached Store body when it cannot fit in
one run. Keep one logical object name, birth, length, checksum and Pool
receipt. A selected placement row authenticates its small run descriptor
at a specific member offset. That descriptor binds logical byte order,
physical offsets and lengths, and the digest of the complete body. Use
the existing reserved `FragmentMap` placement kind, not a second selector
or a versioned fallback. The contiguous detached path remains the fast
path. Canonical controls stay framed; no filesystem or volume adapter
interprets a run list or publishes it separately.

Reserve the descriptor and a bounded number of runs from whole free
sectors under the same plan that prices pages and peer claims. All staged
writes must be disjoint across the batch and from the predecessor's held
sectors. Only the selected successor can release a predecessor's runs.
Projection on owner loss must verify the descriptor, geometry and body
before serving bytes, using the same validation in native and userspace
readers. Retain the existing fencing and prepare/readback/selection
barriers. A malformed span, a wrong digest, an exact-bound miss or an
unfunded reserve must fail closed; this is not authority to relocate other
files or to acknowledge more data from an advisory quote.

Reject the design if the unchanged 256 MiB Strict and Writeback tests
cannot keep first-fill capacity at least 266,338,304 bytes, reproduce
all file sizes, metadata and contents in five uncapped refills, complete
a concurrent named flush in every interval, and verify both paths cold
with no member changes. Also require failures before and after selection,
corrupt or aliased run rejection in both readers, and a one-run fast-path
check. Extra reads and placements must be bounded and measured; this
proposal does not resolve the existing equal-durability OpenZFS deficit.

**Give reclaim a bounded turn after a selected truncate.** At default grain,
settling an already-staged file group before admitting more growth let all
five refills run and recover, but it lowered first fill and left short
files. At 512 KiB, first fill met the target, but every refill still lost
file length. Eagerly adding predecessor metadata to the same selection and
always choosing the smallest fitting gap both made first-refill progress
worse. Exact page reuse alone did not open the first truncate.

Test the existing authenticated reclaim path after the old EOF has been
selected and before the next write holds its claim. This places bounded
work in the interval with the old file's newly released space, rather than
adding a large retirement set to the truncate closure or spending the next
file's reserve. The filesystem supplies selected and retained roots; Pool
and Store verify and select exact current pairs. A clean refusal leaves
persistent reclaim debt for later; an uncertain I/O result fences reuse
and cannot roll back the completed truncate. No extra global reserve,
read fallback, or change to the named flush contract. Limit this trial to
the owned ordinary mapped root and bound its walk, retirement batch and
extra barriers. Reject it on the gates above or if the added turn does not
actually release future whole sectors. Separately measure the added I/O.

**Finalize a contiguous pending allocation as one dense extent.** An
admitted complete fresh file already has one authenticated content image
at selection. Do not retain hundreds of syscall write boundaries in its
extent map when they cover one exact, uninterrupted locator run and share
the same pending state. Confirm both coverages, preserve the first locator,
use the digest of the complete selected image, and keep the existing extent
format. Take the live allocator replacement from the prepared candidate only
after the checkpoint selects. A partial overwrite, sparse/past-EOF range,
shared or transformed allocation, or a gap in either coordinate keeps the
ordinary route. This is not a new verification grain for the body reader.
It must reduce whole-sector cost and pass the same mounted/cold gates; an
extent-row count alone is not progress.

**Carry only outstanding retirement debt into the truncate successor.**
The selecting checkpoint currently writes queue pages for file pairs that
it also retires, and a later checkpoint removes those entries. Omit those
entries only in a candidate that requires all of the corresponding exact
pairs to retire in that very selection. Old filesystem and queue remain
unchanged until selection. On a clean miss retain the ordinary candidate
with full nominations; never try it after an uncertain I/O result. Check
that neither snapshots nor read pins protect the nominated births. This
moves no unselected credit into staging, does not weaken the 64 KiB floor,
and removes work rather than requiring another barrier. It is rejected by
the existing uncapped mixed gate or a cut that loses outstanding debt.

**Plan the exact placement tree before assigning payload offsets.**
Route order and encoded page sizes are determined by the selected tree,
exact edits, and reserved birth numbers. Body locations and hashes are
fixed-width references, so they need not choose the tree shape. Plan the
changed pages once, fit their exact half/full slots against the selected
member's free sectors, and then fit the bodies and finalize the typed
pointers from leaves to root. Keep a single unchanged disjointness and
successor-floor check. No candidate page may refer to a temporary address
or an unverified predecessor. Unlike a fixed control lane, this charges
only the exact pages of the current commit. Packing the page and body
classes together is not assumed to be optimal: a plan can still fail if
exactly usable space or run count is insufficient. Constrain scratch with
the existing prepared-page and route bounds; do not make a whole-member
search part of the foreground path. Compare the same uncapped mixed loop
fixture, both profiles, and recovery of the previous and next roots at
selector cuts. If all staging fits but the next-turn floor still fails
at the same lengths, this layout change does not meet the release gate.

The page-first order did not fix the working-space limit. Strict filled
265,814,016 bytes and all five refills stayed short at 264,765,440 bytes.
When the first full replacement failed, both placement plans fit the
staged bodies but neither left the unchanged 64 KiB floor. Named writes
also stopped partway through the third refill. The observed cold bytes
were exact. Do not carry this allocator order into the next trial.

**Rejected: put the exact receipt in its selected leaf.** This trial removed
the separate ordinary receipt allocation, reconstructed the exact compact
receipt from its selected route and unchanged tail, and kept the canonical
receipt and both durability barriers. Both native modules compiled. On a
real Strict loop/FUSE and ublk carrier, the first refill gained about
512 KiB over page-first, but the named writer hit `ENOSPC` and the fourth
refill stopped at 116,785,152 bytes. The harness detected a replacement
metadata mismatch before it reached cold recovery. The earliest short
replacement still failed the 64 KiB floor. Later offers could allocate
bodies but not the complete COW tree in the remaining gaps. Removing a
receipt write did not remove the need for the old and new placement trees
to coexist until selection. Do not carry the new leaf layout into the
replacement design or claim native recovery from the successful build.

#### Plan mapped file dependencies without selecting them first

The ordinary buffered claim estimates a future split publication. At
refill pressure, a 128 KiB write can fail that estimate even when its
complete signed checkpoint might fit. Do not waive the estimate when
that would leave more unfunded buffered work. Test an exact, synchronous
checkpoint as a distinct option under the same exclusive owner.

The Pool must assign data and dependent-manifest receipts in the same
order as selection. Use the existing placement policy, digest and
receipt codec. The filesystem supplies the dependent content and retains
its own signed-root validation. Tentative receipts cannot be read as
published receipts. Revalidate the canonical predecessor and receipt
frontier under the selected owner, and do not spend retired sectors at
prepare time. Selection must fund both the actual predecessor-free
staging and the actual successor with the full peer and recovery reserve.
A clean refusal cannot publish a dependency, consume a receipt generation
or change the writer's accepted prefix; a late failure fences the owner.

Start with a bounded fresh immutable batch on the private raw singleton.
Do not introduce a second publisher or relax the buffered path. Check an
exact write and an unfundable write on Linux loop media, then require
actual mixed mounted refills and cold recovery before claiming a fix.
Measure barriers and end-to-end performance rather than count successful
quotes. Any full signed closure that still cannot stage must refuse.

#### Finish an admitted mapped edit whose Data credit has moved

The burst admission check and flush can see different selected roots. On a
private mounted raw singleton, a delayed Writeback flush saw 7,975 bytes of
Data credit for an already admitted 9,190-byte claim. It refused before the
Store saw the exact replacement. This neither proves the replacement could
fit nor authorizes relaxing the reserve for buffered or new work.

For an already admitted small local volume edit only, allow the final Pool
owner to try the same fully checked selecting turn used after initial claim
refusal. It must still own the old volume reference and the dirty edit.
Require an exact, pinned-safe retirement closure, predecessor-free staging,
and a complete successor which restores the recovery floor and all other
claims, including live unwritten file grants. Never fund preparation with
bytes released by candidate selection. Do not retry an uncertain operation
or fall through to ordinary unfunded publication. Keep the claim and dirty
image until verified selection; otherwise return the real flush error.
Test delayed and ordinary Writeback and Strict, then verify exact cold
imports and measure cost; a clean `ENOSPC` on the exact quote is not a fix.

#### Try another layout before refusing an exact mapped overwrite

Free bytes are not interchangeable with free sectors. New rows can occupy a
sector that contains no other surviving data, while an old row may release
nothing because it shares a sector with a retained row. Keep the existing
placement first. On a clean physical no-fit for a fully funded replacement,
the Store may quote once from the other ends of its existing free gaps, with
the same complete dependency set and unchanged claims. Reuse the same staging
and exact successor checks. Neither quote can stage over predecessor data or
inherit a partial write from the other; once the first write starts, never
try another layout. Recovery still elects the existing selector and needs no
knowledge of placement order. Bound this work to the existing small exact
named fallback. Measure the selected alternative and the refusal at both
layouts separately from file progress and ordinary write latency.

#### Store the populated bytes of the final extent-map leaf

The immutable B-tree stream sizes its last leaf as if it were an
addressable block page. A typical 32-row file map occupies 5,055 bytes
including tracking; the last 1,194 bytes of its leaf are zeros. The
outer Pool receipt and manifest already bind the exact immutable object.
Keep the checked leaf header, rows and BLAKE3 digest. Full intermediate
leaves keep the fixed stride. Derive the final leaf length from its row
count and reject trailing bytes, short rows, bad digests or empty
intermediate leaves; never infer a format after failed validation.
Fixed-page readers keep their own format. Do not change the in-memory
allocator, manifest accounting or selector. Native editing must emit the
same bytes as userspace for the same rows.

Compare current durable `cp` and repeated FUSE/ublk copies against the
cutover on fresh Linux members. Check sparse/retained reads, a native
mutation across the inline/B-tree and final-leaf boundaries, and a cold
userspace open of the native successor. Reject the slice if it costs
capacity or durability, or does not yield useful mounted capacity or
write savings. Removing padding cannot by itself fund an arbitrary
future commit or establish OpenZFS throughput.

The matched 256 MiB trial gained only one 128 KiB chunk on first fill,
regressed later refills, and restored no named writes. Keep the current
layout; the change did not restore physical turnover.

#### Repack the selected placement tree during an existing truncate turn

A whole-sector census of the private mapped singleton on VM 104 verified
that a full truncate normally returns about 4 MiB. The selected tree
nevertheless grew from about 160 to about 290 occupied sectors as files
were replaced. Small objects hold about another half MiB of unused bytes
inside their sectors. Removing only a local pair of leaves returned much
less space. First try rewriting the bounded small tree of placement pages
as a dense set in the existing truncate publication. Do not copy data or
receipts. Keep every surviving route and value, including exact serial
omissions, and apply the same authorized edits. Use the existing page
codec, selector, barriers, and native admission. Verify predecessor pages
and inherited fences before quoting the rewrite.

This is a trial for the small raw singleton, not a foreground whole-Pool
scan. Bound traversal, scratch and prepared writes. Require a meaningful
whole-sector reduction and reject the new plan without writes if it cannot
fund both the exact staging work and the unchanged recovery-plus-peer floor.
Retain ordinary publication on a clean no-fit only. No repack may change
logical bytes, object births, the discard of old claims, or read-pin custody.
At scale the work would need an incremental bounded owner; do not extend
this scan to larger members. On small hardware the cost is extra page I/O
and one longer owner turn, not new payload reads or a third barrier.

Reject this as a refill fix if the uncapped Strict and Writeback Linux
FUSE/ublk copies do not preserve first-fill capacity and file lengths,
make repeated named progress, and recover all bytes exactly. If it passes,
measure the extra owner time and compare full equal-durability runs against
the ordinary publisher and OpenZFS, and cut on both sides of selection.
Do not treat faster repetition of a smaller first fill as progress.

#### One complete file as one placement

The complete-file checkpoint already owns a bounded contiguous image of a
file with an authenticated empty predecessor. Today it encodes that image
as many placements and receipts plus a content manifest; each logical
chunk also appears in the signed transaction. For this trial, store a
single checksummed content object using the format the two readers already
decode. Its receipt and signed content entry must identify the same
inode, data version, size and checked bytes. No new layout, selector,
receipt policy or relaxed staging/recovery budget. Only the complete-file
transaction chooses this representation, and only for plain data with no
retained predecessor, incompatible owner or competing writer buffer.

This targets the amount of live and staged work, not the order of its
allocation. The bounded body may still need several runs and simultaneous
custody of the predecessor and successor stays mandatory. A later patch
cannot publish a whole-file object on this path from a nonempty base.
The ordinary patch path may still need to read and convert the old image
once. Measure that conversion, sparse extension, and the next 4 KiB
sync separately: the trial is not a fix if it trades better refill for
unacceptable rewrite work. A production replacement must keep surviving
ranges without repeatedly materializing the same prefix.

Compare the unchanged six-pass 256 MiB Strict and Writeback FUSE-plus-ublk
fixture, cold reads with exact bytes and metadata, and cuts on both sides
of selection. Independently damage the object's bytes and its binding;
no fallback is allowed. Check that the native reader accepts the same
bounded record on a fixture within its resident limit. The current native
resident limit and compared OpenZFS durability and drain costs still apply.

**Result: not shipped.** The default Strict fixture missed the first-fill
requirement by 512 KiB, every refill had short files, and the named writer
hit `ENOSPC` during the fourth refill. The first 4 MiB replacement refusal
had 4,239,360 free bytes and a largest run of 4,120,576 bytes. Allocation
of the new placement pages failed even without synchronous retirement.
The 1 MiB environment setting restored the initial fill and named progress
but still left four short files per refill. Both Strict runs recovered
exact bytes and metadata for what they accepted. Reducing the number of
records improved refill occupancy but did not make both authorities fit
for the last replacement. Do not trade the chunked update path for this
format on the strength of the reduced record count.

#### Keep selected whole chunks when staging a new suffix

For the private mapped singleton, test a dense append with an aligned
EOF and an authenticated chunk manifest. The Filesystem owns the new
EOF, index and version; retain the exact checked mappings and signed
entries for its complete unchanged chunks. Encode only the append. A
bounded dirty prefix may be selected before admitting more bytes. A clean
refusal preserves that prefix; an uncertain selection fences the owner.
The proposal does not rely on relinquishing a still-selected chunk or on
reducing the protected Pool reserve. Do not mix in sparse or partial
predecessors, snapshots, policy-dependent content or a second owner.

Bound the new payload and compare against the full-file trial on the
same 256 MiB Strict and Writeback FUSE/ublk fixture, including the stock
first fill. A turn must still fund its complete signed metadata and COW
pages; if those dominate, reducing payload alone will not pass. Measure
refills, idle and overlapping named flushes, both selector cuts, exact
cold reads, damage refusal and equal-durability I/O. Extra prefix
publications cost real barriers and must count against the OpenZFS gate.

**Result: not shipped.** Selecting prefixes once they reached 1 MiB
kept first fill above the 266,338,304-byte floor. On the first refill,
the named writer had no room for its first 4 KiB overwrite, and the
filesystem fell from 266,469,376 to 263,323,648 bytes. The run stopped
on a metadata mismatch before cold verification. The bound reduced
how much file payload a late append had to stage, not how much room the
selected file chunks, receipts and tree consumed together. Preserve
this distinction: a cheaper late append is no guarantee of progress
for the next owner at the selected-space floor. This failure does not
establish whether a different mapping or a publish-only-on-refusal
policy could pass.

### What the comparison demands

OpenZFS is the local reference. Its [transaction-group code][zfs-txg] separates
open, quiescing, and syncing groups. The [ZFS intent log][zfs-zil] can cover
synchronous operations before a later transaction-group commit. Compare the
cost of the durable operation *and* of folding, retiring and recovering its
work. A new TideFS root selection per caller is not the performance floor.

Use CephFS for clustered filesystems and RBD for clustered volumes within
TideFS's product scope. [Ceph's architecture][ceph-architecture] distributes
object placement and primary authority over placement groups; a primary
orders writes for its own group, and peering establishes the group's state
across changes in the acting set. [Multiple active CephFS metadata servers][ceph-mds]
can distribute metadata work. This comparison therefore tests whether one
TideFS Pool publication stream saturates as hosts and clients are added.
Running independent Pools is not a scaling result for a single Pool. A local
mirror is not evidence for node or rack failure. No RADOS API or placement
compatibility is implied.

### Keep authority small and physical work independent

**Choose an authenticated copy-on-write mapping with allocation groups, a
bounded intent log, and a single publication stream per Pool.** Allocation
groups are member ranges with their own space maps and local concurrency;
they are not transaction or recovery authorities. This is a proposed change
to the durable state model. Prefer existing typed roots, placement receipts
and carrier APIs where they can express that model without replay aliases.

| State | Owner and rule |
| --- | --- |
| Unpublished allocation | Pool admission pairs a disjoint range and an allocation birth with exact byte, work, completion and recovery credit. An unfinished range does not extend an existing append window or affect recovered contents. Reserving or writing it can overlap other disjoint work. |
| Prepared dependency | A write worker returns terminal transfer evidence against its nominated member and range. The owner certifies the exact immutable bytes and matching durable coverage under the current authority. Preparation grants neither visibility nor permission to reuse the range. |
| Durable intent | The Pool may acknowledge a log-eligible operation after the selected, authenticated intent prefix covers the operation, its dependencies and the required replicas. Admission reserves its bounded replay and fold cost. Intent that cannot be replayed as one exact edit waits for the selected checkpoint. |
| Selected checkpoint | The Pool publisher installs one successor for the current predecessor. The root binds the dataset and mapping roots, allocation state, topology, selected intent cuts, and retirement state. Recovery selects that closure and replays only the admitted uncovered cuts. A damaged selected closure must produce an integrity failure, not silently choose an older acknowledged view. |
| Retired allocation | The space map can return the exact range only after the selected recovery views, snapshots, readers, provider custody and protection obligations release that birth. An unreferenced address is not free just because the newest root does not name it. Reissue increments the birth; an old completion cannot verify or release the replacement. |

Build the first mounted cut with checkpoint acknowledgement only. The
checkpoint must select the changed mappings and the exact allocation births
that back them in one transaction. Recovery starts from the authenticated
selected space map, not from record signatures found in otherwise free
ranges. Work that was reserved but never selected remains invisible. Before
reusing its ranges after owner loss, the new owner must establish terminal
custody or a fence that prevents late writes. For the first implementation,
tie new births to the fenced owner incarnation and a checked monotonic
allocation sequence. The on-media selector must bind that incarnation and
the exact root and dependency closure; the format and counter widths are
implementation decisions, not assumed properties of a test fixture.

Add intent acknowledgement only after the checkpoint path is qualified.
Each admitted intent reserves its exact allocation claims in the same Pool
publication order. A checkpoint records the applied cut for every log it
advances. Recovery verifies cuts, reapplies only newer selected intents in
order, and keeps their ranges occupied until a later checkpoint and all
retained views release them. An intent does not create an independent
commit domain. If one operation cannot be replayed as a unit, acknowledge
it through the checkpoint instead. Cap log occupancy including the work
needed to recover after a cut during fold; when full, provide independent
drain progress while parking or refusing new work.

Use one active build group and one sealed group in the first implementation.
Bound both by edits, bytes, descriptors and age, and fund their tails before
admitting new work. Open a successor group while workers drain the sealed
group. Independent file/range work can finish physically in reverse order;
overlap, namespace dependencies, snapshots and shared metadata follow an
explicit dependency order. A newer physical completion does not determine
logical order. Combine ready independent edits in one selected commit; a
barrier covers only the exact dependency set submitted before it. Bound the
amount of intent left to fold by admitted credit rather than time alone.
If a power cut can recover only by scanning the entire device, the storage
layout has not met this design.

Read from a versioned logical range map. Its leaves bind extents to the
member, allocation birth, lengths, transforms and expected digest. Cache
verified mappings under the selected view and verify the fetched payload
against that authority. On the first plain-data path, authenticate the
payload once plus bounded envelope metadata, rather than recalculating
three payload transcripts. This depends on the new authenticated map and
post-barrier placement evidence; existing raw checks stay in force until
the replacement is authoritative. Scrub uses a separate, complete walk
of selected extents and their configured replicas or parity. A short read
must never stand in for scrub.

Use allocation summaries to find a suitable group without a full reference
walk. Price placement, replay, folding, retirement and relocation separately.
Keep a recovery reserve unavailable to foreground data, and stop granting
new dirty bytes before exhausting it. A sustained fill/free test must settle
into reuse with bounded debt, not merely complete while consuming fresh
space. Prefer copy-on-write maps to permanent relocation for ordinary
turnover. Measure copy amplification under snapshots and high occupancy;
reject a group policy that can only free useful space by repeatedly copying
unrelated live data. Design live repair and rebake as new placements under
the same selection and retirement rules.

Cluster mode uses the same visibility and reuse rules. The committed roster
and writer grant decide who may publish, which placements count, and how the
successor fences the predecessor. A renewal or membership change cannot turn
a stale completion into durable evidence. On a partition, fail writes that
cannot establish their configured durability floor. Recovered authority must
exclude old writes at the member or provider boundary before freeing or
reissuing any affected range; a timeout alone is not fence evidence. Keep
placement work distributed, but do not add a per-group publisher or a second
cluster commit chain to hide a Pool bottleneck. If the measured Pool publication
or recovery stream breaks the clustered scale target, reopen this design and
address the conflict with the one-authority requirement explicitly.

### Execution follows the storage contract

Ordinary request ingress resolves the handle and exact view, charges the
request, and submits eligible work to the corresponding host-wide READ or
WRITE pool. All mounts and Pool processes on a node share each named pool.
The Pool owner handles short admission and completion transitions, never a
blocking join on a worker or its credit. Saturation parks or rejects according
to the carrier contract; it does not run the same work in a hidden per-mount
executor. Admission reserves room to drain completions and hold custody after
cancellation. At delivery, recheck the selected read mapping, dirty overlay,
clipping and handle incarnation, or consume an exact current reply ticket.

Scrub/repair, trim and rebalance/rebake have separate queues and budgets.
Shared compute pools do codec and cryptographic work in both directions,
checksums and parity. Admit additional compute workers only when live lane
pressure justifies them under configured Pool and node budgets. Use ordinary
OS scheduling. Neither transport nor a worker chooses a root or a recovery
policy. Keep `tidefsd <poolname>` as the Linux owner/control surface. Prefer
bounded registered data slots and a completion notification over copying
records into sockets. Compare transport options only after the storage and
custody contracts pass; transport efficiency cannot rescue the wrong layout.

### Verify decoded bytes independently of the codec worker

A placement receipt and the current content reference authenticate the
stored frame. They do not authenticate the decoder's output. Do not use
an extent-map checksum for this purpose. Range lookup can clip an extent
without changing its checksum. Also, `finalize_data_extent` can put the
same caller-supplied checksum in several intersecting rows. For example,
the insert-range path hashes the entire replacement file but passes the
inserted range to the extent allocator. An exact extent boundary alone
cannot establish what the checksum covers.

For the proposed selected-grain layout, have the writer compute the
expected decoded digest from the original full-grain bytes before it
hands them off. Bind it to the same selected row as the grain identity,
logical length, immutable stored object, and receipt generation. Include
it in the ordered publication, and retain it only when the exact grain
survives unchanged. A partial overwrite must produce new evidence for
its complete replacement grain. Recovery, snapshot clones and receive
must preserve the binding or take their existing checked read path.
Do not add an auxiliary publication stream or read an unrelated extent
row to manufacture the evidence.

The READ lane lends no member access to the codec. The Pool first
verifies the frame and receipt under the current read lease. It then
lends bounded immutable input and result capacity to the shared codec
lane. Collect only a terminal result for the exact request, Pool owner,
view, and slot incarnation. Independently check the full decoded length
and digest before clipping a requested subrange. The worker's own digest
is not evidence. Never install a result after the view is withdrawn or
return a partly checked prefix. Retain the slot charge until terminal
custody ends, including after cancellation.

Keep the current checked decoder for rows without a decoded digest.
Run it as the timing control rather than decoding twice to validate an
offload. This proposal does not add a compatibility path or change any
format. A runtime trial must reject sealed wrong bytes, a prior slot's
result, and a late result after withdrawal. It must still let a second
Pool read while the first Pool waits for a codec completion. Compare
full-grain checking, copies and end-to-end tails to the existing LZ4 path
before enabling the runtime.

### Tradeoffs and cost limits

- **Keep the existing contiguous append as the allocator.** This is the
  simplest format to reason about and can remain efficient for ordered
  streaming. It couples reuse and recovery to the physical order, so it
  cannot provide independent allocation and bounded hole recovery for
  ordinary concurrent updates. Keep it as the control, not the target.
- **Use a log for every operation.** This can shorten one reply path, but must
  either duplicate data, retain unbounded replay, or block on fold once credit
  runs out. Use an intent only when it represents a bounded exact edit; charge
  any extra write, index and fold work before acknowledging it.
- **Use independently published allocation groups.** That might raise the
  cluster ceiling, but it introduces cross-group atomicity and recovery for
  operations like rename and snapshot. It also violates the current one-Pool
  authority requirement. Keep placement independent and test the ordered
  publisher ceiling, rather than assuming either outcome.

For steady work, if a publication selects `B` ready edits in `T` seconds,
that Pool can select at most `B/T` edits per second. Growing `B` can increase
queue delay, and moving acknowledgements to intent cannot remove the
checkpoint and retirement capacity needed in steady state. Use measured
service time and mixed-load queue delay to size the groups. On cheap hosts,
CPU and memory for frames, views and verification compete with ingress;
cap both retained slots and resident map bytes. At scale, look first at
publisher work per edit, hot namespace dependencies and the network bytes
for data, replica evidence, recovery and repair. Report the first observed
limit; do not make faster transport or accelerators a condition of the
software fast path.

### Cutover and rollback

Keep experimental media disposable. Before proposing the cutover, inventory
all readers and writers of the changed durable state: writable and read-only
import, native kernel and userspace carriers, replay, scrub, rebuild and
recovery tools. A single Pool incarnation uses one write authority and one
allocation interpretation. Do not mount the same media using old and new
allocation rules, infer compatibility from a successful read, or ship a flag
that leaves two production implementations. Preserve or explicitly migrate
named operator data only under the [unreleased authority policy](../UNRELEASED_AUTHORITY_POLICY.md).
Rollback from a trial means abandoning disposable media and keeping the old
product. A public cutover needs a separately qualified recovery or migration
plan; it cannot ask the old reader to open a newly selected format.

### Specify the complete overwrite and reuse cycle

The first implementation is a complete mounted overwrite transaction on a
raw singleton. It must return a superseded data range to the allocator and
spend that range on a later ordinary write. Finishing more writes by growing
a queue or using virgin space does not qualify. The selected reclaim-debt
trials remain evidence; the prefix layout, its proposed packed replacement,
and the trial mount flags are not implementation dependencies.

At source pin `9398f7003`, `SharedPoolDatasetOwner::write_open_handle` can
release the owner for a predecessor read, but accepts changes against live
filesystem state on return. `sync_open_handle` locks the same owner;
`prepare_mounted_commit` flushes buffers before staging the checkpoint.
`PoolRuntime::publish_funded_root` prices and writes the canonical root with
dependencies, and `finish_root_publication` installs it after the barrier.
This preserves one visibility decision but does not reserve the whole
physical lifecycle at dirty-byte admission. Raw store discovery still has
an index scan; moving the same calls to worker threads leaves that recovery
relationship in place. The private turnover path shows why fixing its
queue alone is insufficient: moving debt into the base returned no member
space, and widening the base would add verification work to `fsync`.

#### State that the selector owns

Use one allocation-group range map per member and the existing logical
filesystem mapping. Add one selected retirement index over extents that
were superseded but are still protected. Index retirement by eligibility
and birth, not by a flat list of obsolete object keys. Treat digests and
filesystem object keys as identifiers, not as the allocator's search order.
This allows retirement to proceed when pins and retained roots release a
range, without rebuilding a global queue. Allocate map pages from protected
metadata space whose own older versions obey the same reuse rules.

| State | Durable authority or held resource | Transition |
| --- | --- | --- |
| Free | Selected range map at a committed generation | Admission reserves a disjoint range, changes its birth, and charges the full closure. A reserved range is not free in the live owner. |
| Reserved or posted | Exact owner epoch, member, range, birth, and provider custody; not reachable from the selected root | Terminal completion returns custody. It does not expose a locator or prove a barrier. On restart these ranges remain invisible and cannot be reissued until the predecessor provider is fenced. |
| Sealed | Exact immutable bytes and matching durable placement evidence | The ordered publisher selects one predecessor-bound closure containing the new mappings, allocations, retirement entries and recovery cuts. Abandoning a seal cannot return its live custody twice. |
| Live or retired | Selected range state, plus any snapshot, retained selector, read pin or unfinished provider claim | Removing a live mapping moves the old birth to retirement. Only a selected free transition after all protections end makes the range available again. |

Use a bounded, authenticated selector roster that retains the predecessor
until the successor and its dependencies are durable. Reuse the current
Pool selector if it can bind an exact closure without rebuilding member
inventory; otherwise change that encoding under the same authority. Recovery
opens the selector roster then its authenticated maps. It discovers neither
live data nor free ranges by scanning body headers. The first path has no
separate intent acknowledgement or log replay. If later adding intent
acknowledgement, select its allocation and replay charge before replying; a
checkpoint consumes only the verified selected prefix and advances its cut
in the same closure. Never treat newer durable body bytes or a timeout as a
new writer epoch or as a replay prefix.

#### Bind recovery dependencies before acknowledging an overwrite

For the first disposable format, admit only whole-grain overwrites of
initialized regular files. Keep namespace, ownership and mode, retained
views, and dataset policy fixed after initialization. Refuse an overwrite
that must change ownership or mode, including clearing a set-ID bit. The
first format has no mutable quota table, orphan index, feature-flag side
record, or intent log. Reject a filesystem or request that needs any of
those facilities before taking a placement grant or accepting dirty bytes.
A dataset with configured quotas or reservations is outside this scope;
do not make it appear unlimited. Do not import legacy side records into
this format or use them to interpret a selected root.

The successor selects the changed inode, logical mapping, range and
retirement paths together with the new payload. Keep exact authenticated
references to unchanged state; checking policy does not add a tree walk
to the required path and retirement checks. A ready completion does not
prove that the successor was selected or that its full recovery state
survived. Reply only after the selecting barrier and exact readback, once
the owner has verified that the selected state covers the caller's dirty
range and all its required records. Recovery starts from that selection,
not from the live owner's plan. If a selected reference cannot be verified,
report an integrity failure even if a predecessor or legacy side record
is readable. Post-reply work may rebuild volatile indexes or release already
eligible resources; it may not make any required record durable for the
first time.

If a later format adds mutable policy, select its exact authority (for
example, a versioned catalog entry) in the same closure as changes that
depend on it. If it adds intent acknowledgement, select the exact replay
prefix and its credit under the rule above. Keep an inherited reference
when its value has not changed; never add a per-overwrite rewrite or a
second barrier for it. Quote the changed paths before granting admission;
the 46-page overwrite budget does not fund these extensions. This avoids
the second durability boundary observed in the [legacy quota cut](../../validation/performance/hosted-singleton/MIXED-FSYNC-EXPORT.md#recover-after-owner-exit-before-the-quota-tail).
On small members it avoids recurring policy writes. At high concurrency,
independent body preparation need not serialize on policy metadata; the
ordered publisher still checks the exact policy on which each grant relied.
Neither property establishes a throughput win against a matched filesystem.

[OverwriteArenaReuse.v](../../proofs/local-root/OverwriteArenaReuse.v)
models refusal of excluded obligations and acceptance only from an exact
selected set of required versions. It does not prove that the carrier
enumerates the complete set or that the media honors the barrier.

#### Reserve the full transaction before accepting dirty bytes

The Pool owner binds one grant to a predecessor view, inode incarnation,
logical range, member range and new birth. Use separate currencies for
encoded member bytes, allocation units, metadata and retirement slots,
worker/completion slots, and recovery work. A byte surplus cannot cover a
missing completion, replay, or metadata slot. Compute a conservative path
budget from the actual tree height, occupancy and split policy; include
framing, alignment, receipt generation refill, selector replacement and
old/new metadata coexistence. At selection, spend the actual work and
return only the unused portion. If another ready edit changed a path,
revalidate under the owner and build against the current predecessor within
the held bound, or defer it without restarting its physical write. A grant
may not silently acquire a larger dependency set after bytes are accepted.

Use fixed-size copy-on-write B+tree pages for the first range and
retirement maps. Put ordered interval bounds and child digests in parent
slots. Split a full page by occupancy, not by a fixed key prefix. Keep one
selected free-space summary per allocation group; a summary nominates a
candidate, but the selected range leaf and live grants authorize allocation.
Address maps by member offset. Index retirement by earliest potentially
eligible generation, then member, range and birth. A snapshot or a reader
can still block an eligible-generation candidate. Track protected births
separately so one pinned range cannot hide other candidates from drain.
Do not require an extent-moving cleaner to recycle an ordinary overwrite.

For a member and one budget currency, admit `request` only when
`outstanding + request + recovery_floor + drain_floor <= available`.
Here `available` excludes selected live and retired space and any unselected
range whose old provider has not relinquished custody. Count a reservation
in `outstanding` only if `available` still includes its bytes. Track both
actual occupied ranges and the remaining work claims, but charge each byte
once. Price one copy of each touched page plus at most one split sibling per
level; budget a new root if the split reaches the old root. If another edit
could increase the height while a grant is live, reserve against the admitted
height limit, or forbid that growth until existing grants settle. Use the same
worst-case rule for the free transition and its metadata. Price selector slots
and terminal provider resources separately from this tree budget. The
[singleton sizing contract](#size-the-first-supported-closure) sets the
first limits; validate that the real codecs and carrier fit them.

Remove the drain floor from available capacity before pricing foreground
requests. For each member, track outstanding data, checkpoint and retirement
claims separately from permanently retained allocations. Under the first
unshared singleton policy, charge each superseded allocation once. Pre-fund
a complete eligible retirement plus the free-selection metadata it requires;
leave recovery and selector replacement credit available during that turn.
Schedule drain before either the row or byte ceiling prevents the next
legal grant. Keep one protected issue and completion opportunity for drain
when the configured service can support it. If all reclaim candidates are
still protected, refuse new dirty bytes before exhausting the floor instead
of assuming that a snapshot or read pin will release on time. Folding that
does not make an allocation eligible earns no free-space credit.

#### Give the selector a direct route to the selected root

At source pin `877c4b94b`, the [raw selector wire](../../crates/tidefs-local-object-store/src/store/raw_receipt_wire.rs)
stores an 80-byte choice in three 4 KiB strides. The two normal copies are
at byte offsets 282624 and 286720, and the witness is at 290816. The choice
names a receipt by sequence and digest. [Raw Store open](../../crates/tidefs-local-object-store/src/store.rs)
first selects a choice, then builds an inventory from the span checkpoint
and append history to resolve that receipt. The choice does not carry a
physical address. A detached payload with a better locator does not remove
that recovery dependency for the rest of the selected root.

For the proposed singleton format, keep the current
[prepare and activation order](../../crates/tidefs-local-object-store/src/store/raw_receipt_selection.rs)
and its one-successor rule. Use a new format identity and give each choice
an exact physical root reference: arena slot, writer epoch, allocation
sequence, and digest. Bind it to the Pool and member identities, publication
generation, and the exact predecessor choice. Use one 4 KiB frame per copy.
Advance the writer epoch through a selected root before submitting any work
as the new owner. Use a checked sequence within the epoch and refuse overflow;
a restart cannot issue the same birth. The root fits in one arena page. It
names the catalog, logical mapping, range map, retained views, and retirement
index. Open those roots by direct
positioned reads; the new path never starts the old Store inventory scan.
Use slots at the existing strides only on newly initialized media that
select the new layout. No old reader may interpret the new copies.

Use the existing two-barrier pattern: seal candidate pages with the witness
before issuing either normal copy, then sync and reread the normal copies
and witness. Two matching normals select their choice. A surviving normal
or two adjacent normals follow the existing selection order; check that a
newer choice names the exact older one when both are present. The witness
cannot override a valid normal but can supply the candidate if neither
normal authenticates. Validate the selected closure after choosing it. This
covers the specified activation cuts, not arbitrary loss of all current
selector evidence. Refuse recovery if the winning choice names an
unreadable root or a mismatched dependency. Do not select an older view.
Read-only open never repairs. Writable recovery verifies the selected
closure, excludes old providers, and repairs and verifies the copies before
freeing anything that a surviving older choice could still name. If an
activation error leaves selection uncertain, preserve both closures and
fence the live owner; do not retry an allocation or publish around it.

At takeover, keep allocation disabled while any selector copy can name an
older or prepared closure. Read and classify all three fixed slots, verify
the winner, and bring all copies to that exact choice under exclusive
custody. This repair writes only the fixed slots; it does not allocate and
does not need to walk a losing closure. If repair cannot converge, refuse
writable admission. The first epoch handoff then spends its dedicated page
and selects a new root over the verified maps. An unselected handoff page is
not a provider grant. It may be restaged only after terminal custody has
been established. No provider gets a ticket in an epoch before it is
selected, so after a cut each admitted ticket epoch is strictly newer than
the previous owner's. Reserve sequence zero for the handoff page; checked
nonzero sequences distinguish pages and data grants in the live epoch.

| Authority | Read-only open | Writable open or takeover |
| --- | --- | --- |
| All copies converge and the closure verifies | Serve the exact selected view. | Acquire custody, select a new epoch, then issue grants. |
| Copies differ but the selection rule names one valid closure | Serve that view without repairing or claiming its space. | Disable allocation. Repair to the verified winner, then select the new epoch. |
| Selected closure cannot verify, or the choice is ambiguous | Refuse that view. | Refuse without attempting repair, allocation or older fallback. |
| A previous provider still holds member custody | Serve only if the existing shared-read policy grants a stable view. | Do not write repair copies or free any range until terminal custody or an effective fence. |

Reuse [import's retained member custody](../../crates/tidefs-pool-import/src/lib.rs)
for local providers. `retain_member_io` keeps the import lock held after the
owner exits while a provider still holds the descriptor. Give a submitted
request both that custody and an exact placement ticket. Release custody only
on terminal I/O completion, not on caller timeout, process cancellation
notification or failure to deliver the reply. A provider with an independent
unfenced write path is outside this scope.

#### Record occupied arena grains only

In the experimental arena at `aa0c8a559572085256aeebfd6f6e665850dcdb5c`,
`seed::create_fixture` emits a physical row for every grain. The graph
verifier walks the occupied and free rows. `Writer::start_with_window`
then iterates over member capacity again and inserts each free grain into
an ordered set. The test seeder only admits 32 grains because the complete
physical grid must fit one leaf. This is a capacity dependency, not an
observed timing regression on deployed Pools.

The trial uses a distinct root version. Inside its authenticated member
geometry, absence from the authenticated physical tree means free. On
import the owner verifies the tree and cross-checks the live, retirement,
and retained references before taking the complement. It keeps free
space in merged half-open intervals. Publication requires absence for a
new birth and deletes only an exact eligible retirement. The owner still
reserves for posted WRITE and TRIM operations. An unknown TRIM result
keeps the grain out of the free intervals until a fenced reopen. Neither
selector barrier changed, and there is no separate allocator on media.

| Disposable member | Physical tree at seed | After two synced overwrites |
| --- | ---: | ---: |
| Dense, 32 grains | 32 rows, 1 page | 32 rows, 1 page |
| Sparse, 32 grains | 2 rows, 1 page | 4 rows, 1 page |
| Sparse, 262,144 grains | 2 rows, 1 page | 4 rows, 1 page |

Each Linux 7.0.0-44 FUSE run read the exact two live files and retained
seed grains after owner termination. Both small members refused the
other format. All three refused damage to the selected physical tree
without changing the selectors. The third member was a fresh sparse
regular file, not a fully provisioned device.

The wide case also exposed a separate admission limit. The earlier
policy folds an eligible retirement when physical free credit is low.
With ample free space it can reach the 128-row retirement cap instead.
The candidate also folds when only one write window of retirement rows
remains. This uses the same birth and read-pin checks. After 146 synced
writes the wide case held 128 physical rows in eight pages, including
126 retired rows and two live rows. It crossed the first physical leaf
split and the old no-fold admission limit without reusing a grain before
its retirement was selected. It does not cover an arena where eligible
retirement is exhausted.

The four-grain controls passed exact cold recovery at the witness and
first selecting normal, including a cut that combined a replacement
with retirement. They also checked independent same-mount WRITE and
cross-Pool READ during held work. On nested Linux 7.3.8, the TRIM
controls checked exact hole punch and reuse, takeover refusal under
custody, and quarantine on a lost result. Two held TRIM workers blocked
a third Pool's trim with a two-worker host ceiling and let it through
with a ceiling of three. Foreground operations and six exact cold
reopens passed in the two sharing arms. These are process cuts and
regular-file checks, not power-loss or raw discard results.

The model checks exclusion from selected or held grains. The Rust suite
checked interval edits against set membership at every point of all
eight-grain configurations. The graph tests refused validly encoded
metadata with a missing live or retired row or an out-of-geometry row
before changing the selectors. On Linux, 23 arena tests passed and the
two explicitly ignored subprocess tests were not run by Cargo. The
mounted runs above separately checked shared lanes and import custody.
These checks do not prove Rust-to-model refinement.

Keep the runtime off `master`. At equal 32-grain geometry, four pairs
alternated dense and sparse builds. Two more pairs repeated a single build
on fresh members. Each run timed 256 sequential 128 KiB overwrites,
including open, write, `fsync()` and close, and reopened exact live and
retained bytes after killing the owner. Guest-wide steal stayed within
1.05 percentage points in each pair. The measured variation, rather than
the absolute steal level, limits the performance conclusion.

| Pair order | Throughput change | p95 latency change | Steal difference (percentage points) |
| --- | ---: | ---: | ---: |
| Dense then sparse | −0.2% | +21.0% | −0.19 |
| Sparse then dense | +95.7% | −60.2% | +0.40 |
| Dense twice | +18.6% | −1.1% | +0.27 |
| Sparse twice | −20.4% | −12.5% | +1.05 |
| Sparse then dense | +47.8% | −53.8% | −0.69 |
| Dense then sparse | −36.7% | +84.4% | +0.48 |

Cross-build changes are sparse relative to dense; same-build changes
are second relative to first. The sparse medians of the cross-build
runs were 3.25 MiB/s and 139.9 ms p95, versus 2.73 MiB/s and 195.7 ms
for dense. Both apparent gains came from the pairs with the sparse
build first. Both pairs with the sparse build second had worse p95.
The same-build throughput spread also exceeded the repository's 5% noise
allowance. This comparison establishes metadata shape and exact recovery,
not a repeatable speedup or OpenZFS parity. The dense binaries were
cross-built and the sparse binaries built natively, so the timings do
not isolate the cost of the allocator change.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Sparse runtime and bounded retirement credit | `f9c2526a4e1b58fad65c7e3a05384436c70da137` |
| Mounted shape fixture | `c2cd629711efafdc80a352ac198259292c55b65d` |
| Checked `SparseArenaGrains.v` model | `e7df6f07ee` |
| Arena test-only revision | `470e07d6eab60eef159e4ce18a3ad18253e60e6d` |
| Linux arena test log | `95088f30373035e13bcda6b726897ee90811360b222e4784c06d04889614a273` |
| Native mounted shape and damage results | `81f97505e60aae314a6eb1b44f12f96e6bb8d6466b10e7dcc84e597d488b1883` |
| Native mounted pressure and cut results | `b2b7a117304f50de6b024433b3f520c9bd7f591e4efc12e250e2f8b24f7d1ee6` |
| Rotated and same-build timing fixture | `f434fe5ee7799dbb4dd3d3b0bc610ae0e6e2ae37` |
| Twelve mounted timings and cold checks | `3078b3ddff25581e5368f66cf250c5a454dd74fea8f218c5723aa5640d4113ff` |
| Nested TRIM custody results | `1538616433ff1439fb723ff7b181dba7eed212eaa264237e85ddeafce87eb634` |
| Nested TRIM capacity results | `b4dead9489fbfa7cc1f9a25e098a1bb23d2998933e132679cc21417a06be6f3f` |

#### Price publication after bounding retirement

The packed reclaim-page trial changed how the append-based filesystem
stores its queue. It did not bound selected bytes or return member space.
The private overwrite arena already pairs a hard 128-row retirement
budget with an authenticated free transition. Its publisher checks up to
nine selected retirement pages and returns a grain to admission only
when the owner collects the selecting publication. Keep the two paths
separate. Another queue layout does not address the arena's measured
publication bottleneck.

The folded-retirement comparison eliminated standalone retirement
publications in the traced overwrite windows. With one client, the
arena still delivered 31.77 MiB/s at 4.92 ms p95, versus 42.21 MiB/s
at 3.38 ms for OpenZFS `sync=standard`. With two clients, it delivered
39.91 MiB/s at 7.31 ms p95, versus 64.89 MiB/s at 4.48 ms. These are
same-member-length comparisons, not matched usable occupancy. The
separate one-client trace measured 2.013 ms median for both arena
barriers and 0.941 ms for the host WRITE round trip. Changing a page
layout does not remove either interval. Measure the complete loop
again before scoring a different protocol.

**Keep the current two barriers.** The publisher seals the candidate
with a witness, verifies its immutable pages and body, then writes and
syncs both normal copies. The expanded Linux oracle materialized 216
combinations of predecessor, successor, or torn selector copies with
independent persistence of the successor root, logical page, and data
grain. In 96 states, a successor selector won but missing metadata
made import refuse. In 16 further states, successor metadata opened
but the selected body failed its digest check. Cold metadata open is
not a data scrub. These constructed images are not power-loss results.

Compare two paths before writing a replacement publisher:

| Path | Requirement and cost |
| --- | --- |
| Persist an ordered commit record | The record cannot be durable before its full closure. A plain positioned write, followed by one flush of both the closure and the record, does not impose that order. Keep the existing prepare barrier unless the actual member interface and backing chain can enforce and demonstrate the dependency. |
| Persist complete bounded redo | A surviving copy must supply the exact missing bytes, including data, together with the predecessor, destination, birth, and authenticated successor. Charge the worst case before admission. A folded overwrite holds up to 64 × 4 KiB arena pages and one 128 KiB grain: 384 KiB per complete image before headers and copy accounting. That is a bound, not a measured write size. The older block-carrier redo trial has a 16-frame limit and is not a drop-in arena protocol. |

A digest mismatch on its own cannot distinguish a partially persisted
pre-acknowledgment write from damage after acknowledgment. A redo design
must state which independently verified copies or durable floor make
that distinction possible, and under which corruption and ordering
assumptions. It must not discard an acknowledged winner to open an
older view. Keep the predecessor, retained views, and held destinations
protected until the single Pool authority selects and collects the new
state. Reserve replay and repair space apart from foreground placement.

First extend the persisted-subset oracle to a candidate contract. Vary
partial copies, dependency reordering, loss after acknowledgment, a
second owner taking over before collection, and a still-pinned retired
birth. Reject any candidate that cannot recover exact acknowledged
state or that exceeds its read, scratch, or placement bound. Run real
mounted cuts before benchmarking. Then compare the complete overwrite
and reuse loop against the two-barrier arena and OpenZFS with matched
usable occupancy and durability. Keep separate host-wide READ and
WRITE admission; a different commit protocol does not authorize another
publisher or per-mount workers.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Mounted folded-retirement comparison | `bc5455c80171f44cb3a8430721d2a7076141aa1c` |
| Phase measurements and expanded persistence matrix | `f8416cc80f1fffc35a7dd388eb0cb2e456627821` on `work/selected-overwrite-arena` |
| Expanded cold-oracle Linux transcript | `fd55980234c085aa538509c9295860d43133cf28b10997a85adbe30db6fcb777` |
| Earlier block-carrier redo experiment | `1e57702cb363d6a641ff00edb195e88d223abb36` |

#### Keep both barriers on the file-backed member

The file-backed arena has no qualified shortcut for ordered persistence.
Linux can submit a selector-range synchronous write without writing out
an earlier dirty range in the same file. On the tested ext4 member, a
single `RWF_DSYNC` on the selector did exactly that.

The fixture used a fresh regular file on the same disposable ext4 and
virtio-SCSI backing as the arena comparison. It traced guest block
requests for two prewritten, nonadjacent 4 KiB ranges representing the
body and selector. Each arm ran six times across two runs.

| Arm | Before writing the selector | Before the selector sync returned | After a final cleanup sync |
| --- | --- | --- | --- |
| Whole-file `fdatasync` at both boundaries | Body write and flush issued | Selector write and flush issued | Exact bytes |
| Selector `RWF_DSYNC` alone | No body write | Selector write and flush issued, still no body write | Body write and flush issued; exact bytes |
| `sync_file_range` with both waits, then selector `RWF_DSYNC` | Body write issued, no flush | Selector write and flush issued | Exact bytes |

The selector-only result rules out replacing the prepare barrier with
`RWF_DSYNC`. The range wait submits the body earlier but does not
flush the device cache before selector submission. The guest reported a
write-back cache and Force Unit Access (FUA) support. FUA makes its own
request durable; it does not order earlier writes ahead of it. Linux's
block-layer `REQ_PREFLUSH` can enforce that dependency for previously
completed requests, but the file-backed arena does not submit those
requests itself. `cache=none` in QEMU is not a substitute for the
missing request. The guest also advertised no atomic-write unit.
An untorn selector by itself would still not guarantee persistence of
its distant body and pages.

The trace observes request issue and syscall return, not persistence in
the hypervisor or on physical media. It did not mount TideFS, measure
performance, or cut power. Keep both arena barriers and their exact
verification. Evaluate improvements that retain both dependencies before
considering an interface that needs a different backing or format.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Fixture `validation/mounted-overwrite-arena/trace-order.py` on `work/selected-overwrite-arena` | `fee48539dc64ef2ede626d1d788803105c12356c` |
| Two identical trace summaries on Linux `7.0.0-44-generic` | `9b0c4988dc3aafde443aa02378562bb7fef1c42c186fd80e97dea02505707ce0` |
| Guest disk capabilities; Proxmox disk configuration | `2da2dabda588798d9a368373c859145ffd89c3d46919c537cd23331e9cb08609`; `fa69c1e310e71821900148b7a4e9ef89ab90add47494da7698ea8028c1951e95` |
| Linux v7.0 source | [`generic_write_sync`](https://github.com/torvalds/linux/blob/v7.0/include/linux/fs.h#L2472-L2477), [`ext4_sync_file`](https://github.com/torvalds/linux/blob/v7.0/fs/ext4/fsync.c#L133-L171), [write-back cache control](https://github.com/torvalds/linux/blob/v7.0/Documentation/block/writeback_cache_control.rst) |

**The file-member capability probe ruled out an atomic write here.**
On a disposable guest with the same ext4 and virtio-SCSI backing,
`statx` advertised zero atomic-write width and no atomic-write file
attribute. The block queue also reported zero atomic-write limits.
Aligned single-vector `O_DIRECT` writes of 4, 8, 128 and 256 KiB with
`RWF_ATOMIC | RWF_DSYNC` each returned `EOPNOTSUPP`. Direct readback
found the exact original bytes at every range. The device reported FUA
support, which did not change this result. This checks availability on
this backing. It does not test power loss or exclude a different carrier.
The [ext4 atomic-write contract](https://docs.kernel.org/filesystems/ext4/atomic_writes.html)
applies to the written range, so even an atomic selector would not make
separate body and metadata writes durable with it.

| Capability evidence | SHA-256 |
| --- | --- |
| Linux probe output | `e609e778530f3ae78f563013fee7e2912428f0e100cd9c3701ae5c817adc4905` |


#### Keep an acknowledged redo generation from rolling back

Do not replace the two-barrier arena publisher with a scan for the newest
complete redo copy. An incomplete image can come from an attempt that
never reached acknowledgment or from later damage to an acknowledged
write. If both copies are incomplete, those histories can leave the same
bytes. Choosing the predecessor keeps the first history available but
silently rolls back the second.

The `ArenaRedoFloor.v` model checks two independently verified copies
of the exact redo image. An acknowledgment after both are durable can
survive erasure of either copy, provided the inherited dependencies still
verify. One complete copy at reply time does not meet that fault model.
Neither does preserving only one copy while writing the next generation.
A same-generation fragment from an abandoned attempt cannot complete a
new copy: verification binds the exact attempt and bytes, not just the
generation or slot. The two-bank model keeps both copies of the previous
generation while writing its immediate successor. Skipping a generation
would reuse the protected bank.

The earlier block-carrier redo experiment filters incomplete copies and
then checks a minimum generation supplied by its caller. The test that
erases both copies after acknowledgment passes the acknowledged generation
as that floor. This establishes refusal when the floor is known. It does
not show where a cold singleton arena import would recover that floor.
Writing the floor in the same unordered batch is insufficient: it could
persist without a complete redo image and make an interrupted write
prevent access to the verified predecessor. A floor that survives both
copy erasures must be recoverable independently, and its advance must not
become durable before the closure it promises.

Under the existing contract, keep both barriers. Do not narrow the
corruption contract to one failed copy to claim a one-flush improvement.
Before attempting a redo publisher, identify where the durable floor
would live, how it would advance, and how recovery would read it without
any live process state. Include that work in the publish and replay cost.
Two full 384 KiB images would account for up to 768 KiB per folded
overwrite before headers or writes to final destinations. Two generations
with two copies each would reserve 1.5 MiB for images alone. Those are
worst-case sizes, not measurements. An ordered-member alternative must
instead establish dependency ordering on the actual backing chain. Reject
a proposal that cannot explain how it preserves exact recovery or how its
extra I/O could beat the existing publisher at matched durability.

Use the [ordinary FUSE choice-loss control](../../validation/power-cut/README.md#ordinary-fuse-lose-authenticated-receipt-choices)
as a baseline. With the current publisher, the cold owner recovers the
acknowledged bytes from any one surviving choice. Losing all three
refuses import rather than selecting stale data. This does not show that
a different format can derive the same durable floor.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Redo copy, floor and bank model on `work/selected-overwrite-arena` | `288e09299e54714fe075b4a4edd8b150d6feaf50` |
| Rocq compile and kernel check; 11 closed results | `003974cb4fe114d51c7d2eed462e080514b2036c2028e95effd020fa8e9fb5fb` |
| Earlier block-carrier scan and fault test, `root_redo.rs` | `1e57702cb363d6a641ff00edb195e88d223abb36` |

#### Allocate control pages without using the data allocator

Give control metadata its own bounded arena. Its free set is the complement
of pages reachable from the verified selected roots and retained views,
minus live reservations, read pins and provider custody. Do not write a
second free tree for the arena. On open, reconstruct the free set and
reference counts by walking reachable arena pages. Check their digest,
identity, expected level and child bounds; deduplicate visits by exact
slot and birth. A slot reached at incompatible births, a cycle, an out-of-
arena child or an over-limit traversal refuses recovery. Do not scan unused
arena slots or file bodies to determine availability. Validate selected
data locators against the range map; authenticate their payloads on read
and during scrub. A cold read cannot substitute for the mount-time checks
required by the existing product integrity contract.

During normal operation, maintain those counts from exact root and changed
page edges. A page retired by a selection stays unavailable until no
selectable older choice, retained root, reader or provider can reach it.
Dropping a root can release many pages. Walk its descendants in bounded
maintenance turns, without charging them as free before their exact edges
clear. Charge the frontier of unfinished walks; when it fills, stop
admitting new root drops rather than silently losing release obligations.
After a crash there are no live reader pins in the new owner; exclude old
providers before reissuing any abandoned slot. Reconstruct release state
from the selected and retained roots, not from stale page contents. This
trades a bounded reachable-metadata walk on cold open for no recursive
allocator, no hot full-arena bitmap rewrite, and no permanent alternating
metadata banks. Reject the design if the measured arena cost or reopen
bound negates that tradeoff.

#### Size the first supported closure

Use a fixed 128 KiB grain grid for the first data arena. Each allocation
changes one range entry from free to live; retiring a predecessor changes
one other entry. Do not split or coalesce data extents in this scope. The
range map records each live or retired birth's introduction generation
and, once superseded, its death generation. A retained read-only snapshot
protects the old birth when its generation lies in that half-open interval.
This test is valid only for the first unshared, linear filesystem history:
no clone, deduplication, or aliased data placement. A live read pin protects
its exact birth separately. Compare the retirement entry against the range
map and the current protection set under the publication owner immediately
before selecting free. On restart derive the same eligibility from the
selected roots, after resolving selector copies and fencing providers.

The following are proposed hard limits for the first disposable singleton.
They are not limits inferred from the current append path. Keep the existing
[4 KiB canonical metadata frame](../../crates/tidefs-canonical-frame/src/wire.rs)
and its 64-byte header where its key and verification rules fit. Its 4032
payload bytes cover a 64-byte page header plus 32 slots of at most 120 bytes,
leaving 128 bytes. Count alignment padding in the physical block. Constrain
the range, mapping and retirement trees to a maximum of four levels and
32 slots per page. Split or redistribute by occupancy. A tree at its height
limit can accept a non-growing edit, not an unbudgeted new root. These are
encoding limits; the codecs must still prove slot layouts and overflow
checks before accepting media. Root and selector frames have separate field
sets from the tree pages.

Use one aligned 128 KiB uncompressed data grain for the first write scope.
Allocate that exact contiguous range and store its authenticated birth,
length and payload digest in the selected mapping. Do not put an embedded
header in each 4 KiB of payload or use an append receipt as another lookup.
The only mutable ranges in this scope are whole already-allocated grains.
Supply file catalog, namespace and retained snapshot roots at initialization;
unsupported mutation kinds refuse before admission. Do not place a legacy
Store inside the new geometry to make those cases appear supported.

| Maximum charge for this scope | Bound |
| --- | ---: |
| One point edit, including a split sibling or a merge/redistribution sibling per level and a possible new root | `2 × 4 + 1 = 9` arena pages |
| One overwrite: one file-range edge, one inode record, two physical range entries and one retirement entry, plus one selected root page | `5 × 9 + 1 = 46` arena pages; one 128 KiB data grain |
| Two outstanding overwrites, without relying on shared-path savings | `2 × 46 = 92` arena pages; two data grains |
| One free transition: one retirement deletion and one range update, plus one selected root | `2 × 9 + 1 = 19` arena pages |
| One epoch handoff root; rebuild the arena's volatile free set without allocating pages | 1 arena page; three fixed selector slots reserved separately |
| Two overwrite grants from a fresh checkpoint, including the control floor | `92 + 19 + 1 = 112` free arena pages, or 448 KiB, in addition to the preallocated selector slots |

Charge each of the two requests separately when it arrives. The 112-page
figure is the conservative cost of granting both at once, not a second
threshold on top of admitted grants. Snapshot creation/drop, data transforms,
variable-framed receipts, additional mapping edits and data relocation do
not fit this bound. A path that needs any of them needs a separate quote and
must leave the 20-page drain and epoch floor intact. That floor funds one
attempt at each control operation; it is not evidence that every free
transition replenishes its own pages. Keep the epoch page out of drain.
Do not issue a second drain or admit another foreground grant after a drain
until exact edge releases restore enough control credit. Track net control
page recovery as well as data-grain recovery in the reuse gate. If clean,
unpinned steady churn exhausts this floor, reject the arena sizing or drain
rule rather than borrowing recovery pages. Include provider completion
slots, held root references and replay/verification work as
separate limits; none is paid by spare page credit. Give initial disposable
media a 64 MiB arena. Its 16384 page slots bound the number of unique arena
page reads on recovery; count selector and all other reads separately. Measure
actual used bytes, arena utilization and latency before choosing a product
size. Exclude the whole arena and its selector area from allocatable data.
Do not set the format or capacity on an existing Pool.

#### Encode exact references and packed slots

Use little-endian fields and zero reserved bytes. A metadata reference is
56 bytes: an eight-byte arena slot, eight-byte epoch, eight-byte allocation
sequence, and a 32-byte frame digest. The expected tree kind, level, Pool
and dataset are inherited from the verified parent and checked at that slot.
Use the canonical frame's 64-byte header and frame digest. Derive the frame
key from the parent: dataset, tree identity, the birth epoch in the version
field, and slot in the ordinal field. Bind the birth sequence in the page
payload header and verify it against the reference. Never use a digest or
identity supplied by the page as the expected value. Root choices authenticate the same reference under
the selected Pool and member identities.

| First-scope record | Fixed fields | Bytes |
| --- | --- | ---: |
| Internal slot | Lower and exclusive upper fences, 32 bytes each; child reference | 120 |
| Logical grain | Inode, incarnation and logical grain, eight bytes each; physical grain, epoch and sequence, eight bytes each; four-byte length and four reserved bytes; 32-byte payload digest | 88 |
| Physical grain | Eight-byte grain number; eight-byte state field; birth epoch and sequence; introduction and death generations, eight bytes each | 48 |
| Retirement | Earliest candidate generation, grain, epoch and sequence, eight bytes each. The physical grain row supplies the matching lifetime. | 32 |
| Regular inode | Inode and incarnation; mode, uid, gid and link count; size, data version and metadata version; four signed nanosecond times; subtree revision; an eight-byte flags field | 104 |
| Retained view | Eight-byte view ID, eight-byte selected generation, reference to an immutable view root | 72 |

The 64-byte page payload header holds four two-byte fields for version, tree
kind, level and slot count; the eight-byte birth sequence; an eight-byte
flags field; a 32-byte min key; and eight zero bytes. A common 32-slot cap
applies even when rows are narrower than internal slots. The narrow inode
record is a projection for initialized regular files and does not encode
arbitrary `InodeRecord` facets, xattrs or device numbers. Keep the initialized
namespace immutable. A retained view root binds its namespace, inode and
logical mapping references, not an independently writable range map. Its
locator can be read only while the live range map protects that exact birth.
Keep unvisited siblings in the same authenticated key ranges. Refuse empty,
inverted, mixed-kind or overlapping child slots. Reject leaves that violate
their parent bounds even if their digests match. Use a page-header flag to
mark an unbounded upper fence on its last slot. All other slots have finite
exclusive upper fences; never reserve a real maximum key as infinity. Root and selector codecs each fit one frame and must
check identity, version, reserved fields, arithmetic and canonical encoding.

#### Release detached page edges in bounded owner turns

Track one incoming reference per live root, pin or page edge. On dropping
the last incoming reference, enqueue the exact page birth with a cursor into
its outgoing edges; do not mark its slot free. One maintenance turn advances
a bounded number of edge decrements under the owner. Decrement each edge
once, and free a page only after all of its outgoing edges are discharged.
A child shared by the successor or a retained view keeps its other reference.
Deferred pages remain allocated and retain unread outgoing edges. A detached
page at zero incoming references cannot gain a new reference; prepared
plans hold pins before detaching anything they intend to reuse. Store
per-slot release state in the bounded in-memory arena table. In this scope
start with at most 32 edge discharges per turn and leave more work pending
when credit runs out. Reserve a runnable maintenance turn instead of
assuming foreground idle time. If an edge cannot authenticate, keep its possible
children unavailable and fence reuse. After a cut, rebuild from the converged
selected closure and retained views under the new fenced epoch. Never replay
volatile decrements against a rebuilt count. A previous reader/provider can
keep a volatile claim from becoming free until that provider is fenced.

#### Bound fresh retirement verification at file sync

Keep the current check against corruption of older selected reclaim state.
For this first format, require a fresh read of the entire selected retirement
index at selecting sync, including leaves unrelated to that write, and check
its page intervals, counts and digests. Do not equate this with reading every
file body or every unrelated logical mapping. Bound selected retirement rows
plus held grants to 128. With 32 slots per page and a 16-slot minimum for
non-root pages, a nonempty two-level retirement tree fits at most eight
leaves and one root. Require the exact shape and row budget at admission and
recovery. One overwrite can consume one retirement row; selecting it moves
the reservation to the selected count. A selected free transition returns
one row only after the birth becomes reusable. Include the nine verification
reads and their 36 KiB of framed data in the sync quote. Read those frames
outside the owner, and use the evidence only if the exact physical retirement
reference is still current at selection. Do not reuse the fresh-read result
across selecting syncs. If a peer selects a different index, discard the
observation and reverify within the held work budget before acknowledging. Refusal from
corruption does not select or acknowledge the edit. Measure this cost with
both control page and data reuse; raising the bound is not a performance fix.

[OverwriteArenaReuse.v](../../proofs/local-root/OverwriteArenaReuse.v) checks
that issue needs convergence, verified selection, old-provider fencing, and
a strictly newer epoch. It also checks retained-slot exclusion, the effect
of discarding volatile release state, birth non-aliasing, refusal of an
unverified winner, and the retirement admission inequality. It does not
model the disk chooser, tree decoder, graph traversal or actual fence.

#### Reject the design at the relevant cut

| Cut or conflict | Required outcome |
| --- | --- |
| Before a grant or with one fewer metadata page, completion slot, or data grain than quoted | Refuse or park before accepting dirty bytes. Selected state and held peer grants do not change. |
| An overwrite needs excluded policy or recovery work | Refuse before accepting bytes or placing a body. Leave the selected root, append or allocation frontier, and held grants unchanged. |
| A provider holds A's range; independent B is ready | B can seal and publish; A and its dependent sync cannot acknowledge. Neither completion can spend the other grant. Repeat with a retained snapshot and with an unrelated read. |
| Body written, or successor pages staged before the witness barrier | Normal selectors recover the predecessor. No recovery scan adopts the staged bytes. Old provider custody prevents reuse until terminal or fenced. |
| Prepare sealed; one normal write torn or both normal writes incomplete | Apply the selector rule to the exact surviving choices. Verify the one selected closure. If neither normal survives, a valid witness may select the already sealed closure. No mixed generation is accepted. |
| Acknowledged sync, then cold loss or corrupt selected dependency | Recover acknowledged bytes and births when intact. With selected damage, refuse that view at the applicable integrity boundary; do not return older acknowledged data. |
| Cut after verified selection but before maintenance | Recover the exact selected file and required metadata without running a completion tail. A separately stored predecessor policy cannot stand in for a selected dependency. |
| Cut while retiring; same address still pinned by a snapshot, selector or reader | A new grant cannot reuse the exact birth. After the last pin and a selected free transition, use the range under a new birth; stale completion cannot validate or release it. |
| Owner exits while a worker still has member custody | No new owner can reissue the worker's range on timeout alone. A fenced takeover repeats the cold selection and rebuilds control space before admitting writes. |

Keep these cuts in the same ordinary mounted carrier and two-Pool execution
route described below. An isolated selector test cannot qualify data reuse.
Incremental implementation must deliver the whole mounted overwrite,
selection, recovery and reuse loop on disposable media before expanding
coverage or making any runtime change to the production format.

#### Bind execution and integrity to the transaction

The WRITE pool gets immutable input and an exact placement ticket. It may
prepare independent writes out of order, but cannot select or allocate. The
READ pool gets an exact view and a read pin, and validates the reply against
that view and live dirty-overlay authority. Withhold conflicting edits in
logical order and use the exact dirty dependencies of the caller's `fsync`.
Release the owner while waiting on preparation, I/O or completion credit.
Continue to use the separate trim, scrub/repair and rebalance/rebake lanes
and the shared primitive pools described above. Keep one Pool publisher and
the existing Linux `tidefsd <poolname>` lifecycle surface. Do not retain the
old ordinary mutation path as a per-mount fallback in the new format.

Keep the current strict `fsync` checks on the existing format. On the new
path, verify every dependency that authorizes the affected edit or retirement,
including inherited nodes on its authenticated path; verify returned data
and fence reuse against its exact birth. Verify the complete bounded
retirement index at selecting sync. Cold recovery rejects damaged selected
metadata; scrub inspects the whole reachable graph.

A cached receipt proves what was sealed. It cannot detect later decay of an
unread sector. Keep any stronger existing check until a reviewed integrity
design satisfies it. Test selected-path, unrelated inherited, and
retirement-map corruption separately. Do not substitute older acknowledged
bytes on selected-state verification failure.

#### Decision and rejection criteria

Keep the published product path until the full transaction qualifies. Packing
reclaim pages would address the measured prefix fragmentation but does not hand
space back, and enlarging the page cap worsens verification scaling. A
faster intent acknowledgement leaves the same checkpoint and retirement
obligation; defer it. Independent allocation-group publishers would change
cross-group recovery and violate the single-authority requirement. Use a
single selected closure and independent placement.

The first milestone is an ordinary mounted overwrite, drain and reuse loop
with the real allocator, provider holds and snapshot retention. On a fixed
member and at matching usable occupancy, drive enough unretained writes to
consume at least twice the free placement window. Require measured reuse of
retired addresses at new births while all retained data stays intact. Require
bounded live/retirement/replay occupancy and continued application progress
without extending the member. Measure the comparable full steady-state loop
against the installed TideFS path and matched OpenZFS. Include stalls,
refusals and maintenance in wall time; do not score only successful calls.
Apply the repository performance limits below. If reuse depends on copying
unrelated live data, the owner serializes independent placements, or the
complete loop misses the comparator, diagnose the architecture before changing
queue shapes or worker counts. No code change from this decision is qualified
by the earlier private results.

### What to build and what would rule it out

1. **One complete storage transaction on disposable mounted media.** Start
   with an ordinary FUSE filesystem on a singleton. Use disjoint allocator
   grants, not fixture-supplied offsets, for two files. Hold A's real WRITE
   worker before durability. B reaches its own stable placement while A is
   held; a dependent operation on A cannot acknowledge. The first implementation
   must roll grants through [the overwrite and reuse cycle](#specify-the-complete-overwrite-and-reuse-cycle)
   while preserving a snapshot or retained predecessor. Separately hold the
   publisher after prepare; independent body work must still advance.
2. **Prove recovery and ownership before widening.** Cut before durability,
   after a body is durable but before it is selected, at each selection
   boundary, after acknowledgement, during fold, and during reuse. Include
   a provider still holding the member after owner death, a delayed stale
   completion, insufficient credit, and corruption of a selected dependency.
   Reopen from fresh processes and compare the acknowledged state, allocation
   births, accounting and guard data. Distinguish process cuts from guest
   power cuts and state the storage assumptions. Extend existing Rocq models
   at changed seams; their pure states cannot certify the media or dispatcher.
3. **Prove complete cross-carrier work, then cluster it.** Use two mounted
   Pools in separate owners to demonstrate shared capacity in each lane,
   same-mount parallel progress, opposite-lane isolation, and bounded memory
   and media work under saturation. Compare one and multiple workers without
   affinity. Route actual ordinary reads through the READ pool and actual
   writes through the WRITE pool. Extend to the local block carrier and then
   clustered carriers with their existing supported authority. For cluster
   acceptance also cut leader/holder, minority and a full data failure domain
   during normal and degraded I/O, repair, and rebalance. Test a new owner
   against in-flight old-epoch work and repeat with a topology change.

Use the existing [performance policy](../TEST_SIGNAL_POLICY.md#performance-acceptance)
for local comparisons. Predeclare equivalent interfaces, durability, usable
capacity, redundancy, fault domains, dataset sizes, clients and load. Include
one and many clients, a small memory/core budget without offload, sustained
high-occupancy overwrite and refill, mixed metadata and data, sync latency,
first and repeated reads, and live scrub or rebuild. Report p95 latency and
throughput together with CPU, bytes copied, written, hashed and replicated,
barriers, bounded replay and time to resume service. For cluster comparisons,
report both a fixed-size Pool under rising load and matched node-scale
curves, plus degraded availability and recovery. Start with standard
released reference profiles and disclose version and configuration. Do not
turn a favorable workload into a full successor claim; publish parity or
advantage only for the equivalent validated scope. Stop or revise the
architecture when independent jobs still wait on unrelated work, recovery
requires an unbounded scan, steady-state credit fails, or scaling plateaus
at the Pool publisher. Do not run another microbenchmark instead.

### Source and evidence at intake

Source pin: `d04fbf1b1`. This design follows the real paths below. It does
not supersede their proven failure behavior or another contributor's active
carrier, allocator, repair or membership claim.

| Boundary | Source or observed behavior |
| --- | --- |
| Normal mounted ingress and durability | [`fuse_vfs_adapter.rs`](../../apps/tidefs-posix-filesystem-adapter-daemon/src/fuse_vfs_adapter.rs) dispatches writes and syncs; [`PoolDatasetOwner::sync_open_handle` and `sync_inode`](../../crates/tidefs-local-filesystem/src/lib.rs) call the current commit and sync path. [`PoolRuntime::finish_root_publication`](../../crates/tidefs-pool-runtime/src/lib.rs) owns live root installation. |
| Allocation and recovery coupling | [`scan_block_device_for_index`](../../crates/tidefs-local-object-store/src/store.rs) and [raw receipt selection](../../crates/tidefs-local-object-store/src/store/raw_receipt_selection.rs) provide distinct raw discovery and root authority. [Current body readmission](../../validation/performance/hosted-singleton/CURRENT-BODY-READMISSION.md) tests exact reuse rules but not steady-state mounted allocation. |
| What a pool alone achieved | [Two mounted body writes](../../validation/performance/hosted-singleton/CURRENT-TWO-BODY-WRITES.md) proved disjoint progress with two one-use slots. [The ordinary append port](../../validation/performance/hosted-singleton/CURRENT-HOSTED-ORDINARY-WRITE.md) did not establish a durable-write speedup. [Selector and dependency holds](../../validation/performance/hosted-singleton/DEPENDENCY-DRAIN.md) witness overlap, not a production persistence or allocation design. |
| What cache and barrier tuning achieved | [Ordinary reads](../../validation/performance/hosted-singleton/BUFFERED-SEQUENTIAL-READ.md) still trail OpenZFS after the manifest fix. [Quiet file sync](../../validation/performance/hosted-singleton/NATIVE-SCOPED-FILE-SYNC.md#shipped-retest) removed one trailing barrier, but the paired write result still trails OpenZFS by 78–85%. Neither fix proves the target path. |
| Cluster authority | The [transport authority split](../TRANSPORT_CLUSTER_AUTHORITY.md) separates flow control from roster/epoch authority. [Pool placement](../POOL_WIDE_REDUNDANCY_PLACEMENT_CONTRACT.md) names the protection obligations. The proposed commit and space contracts must compose with both. |

## Why a thread-pool retrofit is not enough

- **The foreground waits for too much under one owner.** The FUSE file
  sync operation first materializes the write buffer and then calls the
  engine durability path. The ordinary Pool path reserves and stages
  dependencies, syncs and verifies them, and selects the successor root.
  The serialization of the selected root is necessary. A guard over
  selection, encoding, positioning, media waits, and readback is not.
- **A physical append frontier doubles as a discovery rule.** On the
  bound raw Store, `scan_block_device_for_index` follows the selected span
  and stops at the first missing, invalid, or unexpected birth. The
  receipt selector, not an ordinary record discovered by that scan, selects
  the canonical root. Merely writing an independent later part of the tail
  can leave media that a subsequent writer links into replay by filling the
  gap. This is not a safe independent allocation interface. Splitting one
  buffer into parallel positioned writes also leaves the next file waiting
  for the same owner. Do not ship either as the fix.
- **The read path repeats work at the wrong granularity.** The installed
  sequential comparison was 53.42 MiB/s versus 1,109.05 MiB/s OpenZFS on
  the first pass after reopen, and 71.35 versus 2,241.26 MiB/s on the
  repeat pass. Host cache was not dropped. The follow-up at `96c0374f4`
  traced 512 FUSE requests per pass; every request read and validated the
  same 20,532-byte manifest. Payload fetch and verification consumed
  423–493 ms summed per pass, the two surrounding receipt checks 21–24 ms,
  and acquiring the Pool owner less than one millisecond. These times are
  nested and instrumented. The follow-up at `6134ace5c` measured 13–16 ms
  in positioned backing reads and 395–510 ms in three integrity scopes per
  pass, without dropping caches. The extra-copy candidate at `1e06f66db`
  did not improve reads consistently. Remove repeated work only under an
  exact live view; moving the same work to a host executor would not address
  the largest measured cost.
- **Space can be logically free yet unallocatable.** Foreground reclaim
  on an earlier mixed source-tree run spent 152.24 of 153.58 measured
  seconds in protection walks. That is not a current-head profile. It is
  evidence that doing full reachability work on a foreground watermark
  is the wrong scaling rule. The current [raw refill claim](../PRODUCT_BACKLOG.md)
  separately records exhaustion with little reusable append credit. A
  bigger reservation or more reclaim workers does not fix a Pool that
  repeatedly has to rediscover protection or cannot reserve disjoint space.

The `befd232ded1c` socket-worker candidate proved an overlap but made a
paired 32-file workload slower: median file writes through per-file sync
were 24.63 vs. 13.93 s; exact reads after reopen were 1.01 vs. 0.58 s. Later
fault tests (`b63136912114`, test commit `ec5bcdff84a1`) demonstrated real
same-mount read overlap, cross-Pool worker sharing and write fencing after
owner loss. Those are tests to keep, not a reason to ship a copy-and-wakeup
for each frame or to call mirrored member fanout independent file writes.
See the [backlog](../PRODUCT_BACKLOG.md) for the installed read benchmark,
close batching and source-tree results; see the
[locking audit](locking-audit-checkpoint-and-recovery.md) for existing
publication and recovery semantics. This is not a verdict on clustered
leadership, every carrier, or every cache or format in TideFS.

## Design

Use the [transaction writeback handoff](transaction-writeback.md) for
the next foreground slice: buffer whole transactions, reserve per-dataset
intent space, and bound writeback and shared memory. Direct I/O joins
the same live view and durability order.

Keep one Pool publisher. Order **logical changes and the durable commit that
makes them visible**, not the physical positions, preparation, or completion
order of their writes. A later file's bytes may be installed while an earlier
file's worker is held. A later sync must not acknowledge through an unresolved
required predecessor. Unrelated requests may continue to prepare and read.

1. **Reserve a birth, not a position in a shared replay tail.** The Pool
   allocator gives one operation exact disjoint ranges on exact open member
   identities, with a unique birth, owner and topology incarnation, maximum
   bytes, and completion capacity. Use a small sharded reservation path
   against the Pool's free-space map. The ordered publisher owns durable
   allocation and retirement changes. Workers cannot allocate, choose an
   alternate target or update a selector. A finished write outside the
   selected allocation state is not a live birth. A withheld frame
   header does not reserve a range inside the scanned tail: a later refill
   can shift the scanner into staged payload bytes. See the
   [cold replay control](../../validation/performance/hosted-singleton/RAW-HEADER-LAST.md).
   Start with one direct raw member. Keep existing mirror and parity
   guarantees until each equivalent durable roster path passes its tests.
2. **Prepare the next work while the previous work commits.** Admit an
   immutable write image with file-version and conflict evidence, then
   release the owner. Independent writes can reserve, encode, checksum,
   install, and complete before an earlier physical operation. The publisher
   sorts only the dependencies that really require ordering. Revalidate
   handles, overlapping writes, append position, truncation, snapshot/view
   changes and multi-object namespace updates before joining a commit.
   A stale image is discarded or reprepared, never published through the
   changed view. Use operation tickets so an explicit barrier waits for
   its required durable set, not unrelated later work. Before publication,
   a failed operation may be excluded only when no included operation
   depends on it. Do not treat an uncertain selector or barrier as such a
   clean refusal.
3. **Make one durable commit chain the source of visibility.** A selected
   commit names the predecessor, incarnation, authenticated data and
   metadata roots or their bounded deltas, and allocation/protection changes.
   New immutable extents are discovered from those references, not by
   scanning past a hole in a member tail. Persist and verify the referenced
   set before issuing publication according to the device and roster
   contract; acknowledge durability only after successful durable
   publication. A compact synchronous commit can be an authenticated delta
   of the *same* chain, later folded into a checkpoint. Do not build a second
   journal that independently decides what was acknowledged. A commit record with
   external extents cannot skip the dependency persistence boundary; a
   single-flush inline representation needs its own complete-record and
   power-cut evidence before adoption. The number of barriers is a measured
   result, not a number promised by the design.
4. **Read exact immutable references in batches.** A versioned live view
   names authenticated roots and pins only the births that a job may touch.
   Take it at short owner admission, then batch relevant metadata and data
   I/O across the host read lane; verify stored frames, decoded data and
   the selected view before replying. Preserve the authoritative dirty
   overlay and read-your-writes. A range invalidation changes whether the
   bytes may be returned; it does not transfer custody of the physical
   address. Cheap authoritative cache hits can avoid media jobs; normal
   I/O does not compete with a per-mount executor. A match against the
   [authenticated extent reference](#authenticate-an-exact-extent-with-one-payload-hash)
   must precede any reply from newly read media.
5. **Account reachability at commit; audit it in scrub.** Persist protection
   changes with the roots they describe, including retained predecessors
   and snapshots. Queue bounded retirement and reclaim deltas; compute wide
   protection walks as background verification or repair, not on normal
   allocation. An address becomes reusable only after durable retirement
   removes every recoverable reference, live leases and unfinished
   providers release it, and any outstanding trim or relocation no longer
   owns it. Do not let a lost owner's late write or trim touch a reused
   address. Reserve progress and real bytes for publication and retirement;
   if true capacity is exhausted, pace or refuse writes without borrowing
   those reserves. Track unresolved retirement as debt, not free space.

OpenZFS separates accumulating writes, ordered durable transaction groups,
and a synchronous acknowledgment path; see its [transaction-group
implementation][zfs-txg] and [intent-log implementation][zfs-zil]. TideFS
should adopt that separation, not copy its on-disk format or add a second
recovery authority to imitate its intent log. The current TideFS
contract remains the test oracle for ordinary close vs. explicit sync,
atomic namespace operations, snapshots, redundancy and recovery.

### Keep reclaim debt in the selected commit

Do not make an overwrite revalidate a growing reclaim queue merely to
record new debt. The mounted format currently reads every selected page
and re-encodes the queue to prepare a successor. The [packed-range trial](../../validation/mounted-successor-ingress/README.md#pack-reclaim-rows-into-fewer-pages)
reduced that read cost in long histories, but rewrote far more page bytes
and regressed the short dense workload. The [joined read trial](../../validation/mounted-successor-ingress/README.md#read-a-reclaim-page-with-its-adjacent-receipt)
saved one request per eligible page. Neither bounds the total verification
work or separates new debt from old rows.

Design the next format around **additions on the selected commit chain**,
not a separate reclaim log or a cache that certifies unread media. A
commit inherits the selected base queue and its exact delta head and adds
one bounded, authenticated batch of debt. The Pool checks the captured
parent and verifies the new batch before selecting the commit. It never
credits those rows as free space. A prepared but unselected batch does
not add debt. A stale parent requires re-preparation; an uncertain
selection requires recovery, not retry. The write acknowledgement keeps
its existing data, metadata, protection and selection requirements.

Freeze a bounded batch for folding in a selected commit and start an
empty active batch. Keep both in the selected root. A worker captures
the exact base and frozen batch, pins only the births in its grant, and
uses the existing host lanes. The first fold adds all frozen rows to the
base and retires no debt. At selection, match the captured base and
frozen batch, then carry forward the *current* active batch unchanged.
Active additions alone do not invalidate the fold. A changed base or
frozen batch does. Keep active delta links inside the active batch so
installing the fold does not rewrite or strand that suffix. A separate
retirement commit may omit a row only after current reachability and
retirement checks prove that lifetime retired or absent.

Preserve the current queue's replacement rules for repeated keys. Replay
rows in commit order, not as a set; fold an older value only underneath
any later value in the active batch. Never apply evidence for an old
lifetime to a replacement. Start with an exclusive retirement commit
that matches the exact effective row before removing it. If either batch
mentions the key, fold it first. Otherwise dropping a newer row could
expose an older one. The final retirement check and removal run under
the same authority.

Bound fold work as well as replay work. An immutable ordered base can
replace just the affected leaves and their authentication paths. Split
the frozen batch before installation if it exceeds the grant; persist
the remaining frozen rows until their own fold succeeds. A full base
rewrite on each fold would eventually spend background I/O faster than
foreground commits can create debt. Do not rely on it for sustained
progress.

Use the typed, content-addressed node pattern from the Pool's volume
map, not its chunk-index geometry. Key base leaves by ordered reclaim
keys. Bind node digests to the dataset and node kind. Authenticate each
child reference with its key range and level; reject overlapping child
ranges and rows outside their leaf range.
Bound the encoded node size and tree height before admitting a fold;
authenticate only the changed paths for publication. Keep the old paths
protected while any recoverable root or worker still uses them. The flat
queue index remains authoritative until an explicit migration proves
that the new tree decodes to the same effective queue.

Cold reopen validates the selected base and both batches, including
unchanged base nodes. Bound additional replay work from the batches
separately from the cost of the base queue. In ordinary read-only and
writable reopen, missing, corrupt or reordered selected debt refuses
open; never roll back to a readable predecessor to hide the failure.
Scrub and retirement still read actual media.

[ReclaimDebtFold.v](../../proofs/local-root/ReclaimDebtFold.v) checks
ordered replacement, bounded admission, exact fold installation after
concurrent additions, retirement without resurrection, and recovery
from an exact selected state. It assumes authenticated, non-reused
references, exact media verification, and the Pool's selection result.
It does not check the tree codec, device persistence or fold progress.

#### Trial selected base and debt recovery

The existing Pool root selects one immutable reclaim index. In the
experiment, that index can name a flat base and two ordered batches
instead of listing pages directly. The reader caps the base at 64
pages and each batch at 64 rows. It verifies the base and applies the
frozen batch before the active batch. Later rows replace earlier rows
for the same key. This first carrier uses the existing flat pages as
its base. It does not implement a changed-path tree or a fold.

On disposable Linux, staging batches without selecting the envelope
left the flat queue intact. The ordinary CLI mounted that member in
both modes. With the envelope selected, the recovery fixture checked
exact effective rows, including repeated keys, and an ordinary
read-only mount returned the unrelated guard file. Healthy writable
import refused because the experiment does not yet support mutation.
Both import modes refused five separate byte flips: the envelope, base
index, one base page, frozen batch and active batch. Restoring each byte
allowed read-only import of the same selected state. The earlier flat
index remained readable, but no failed import fell back to it.

The fixture selects the envelope explicitly. Normal writers still
produce the old layout, and this trial does not qualify writable replay,
folding, retirement, power loss, or foreground performance. Before
activating a writer, test an atomic transition from a verified flat
queue, exact replay and a supported retirement path across that
transition. Keep the experiment off `master`.

| Input | Revision or SHA-256 |
| --- | --- |
| Reader source | `28a17bcf72769b010c33cfaaf91c41ba9c56cac2` |
| Fixture and runner on `experiment/selected-reclaim-debt` | `dd723fe75f6d9160079c8bf11d53bacc66a50438` |
| Release CLI | `d21d2d71fbe36bed18cc3373b99414477a9713b2fe42d7ef64235713ab8eaf7e` |
| Linux fixture binary | `56c7bdfe2c06c01c71f515ca48b350ad3d7b198b91724902fc2789d5cd18172b` |
| Mounted and focused reclaim checks | `448c430e281b4d0d3a870aef970ffa13a6a7162551bf43cf98cb691011c1a67b` |
| `ReclaimDebtFold.v` check | `59c23790f64fd4e8dbbd1c6a8801a48f582933679e259fd935894ed47cdd8a60` |

#### Trial the flat-to-debt format transition

The transition reuses the authenticated flat index as the base and
selects an empty frozen batch and an empty active batch. Before issuing
the transition, the fixture reads every predecessor page and checks the
exact entries against the live queue. Under the same Pool owner, the
publication checks the generation and base digest again. It selects the
new envelope and Pool-root version together. No base page is rewritten.

On disposable Linux, recovery loaded the same exact rows on both sides
of that selection. Both CLI builds mounted the flat predecessor
read-only and writable. The earlier CLI refused both import modes after
the version change. The trial CLI refused writable import at Pool open,
before deferred selector and volume recovery, and mounted read-only
with the unrelated guard intact. A stale generation and a one-byte
change to a selected base page left the predecessor selection and
record frontier unchanged. The fixture closes without destructor writes
after each test. This is not a power-loss test.

The prototype has no public migration command. The new version remains
read-only, and the native decoder still excludes it. Before enabling
writable import, make write and retirement paths preserve the selected
format and test those paths through the normal mount. The
[model](../../proofs/local-root/ReclaimDebtFold.v) checks queue equality
across selection and refusal on a damaged base or incompatible reader.
It does not prove that the underlying device persists the selector.

| Input | Revision or SHA-256 |
| --- | --- |
| Prototype and mounted fixture | `1028eb0cbe6d5048c5a14621d1f0cdaee8514a7d` |
| Trial CLI | `e5075ca1349cd8ce2f0f8e9640bf3d25a83bb6d7e425cf4860c94110ea03dd6a` |
| Earlier CLI | `d21d2d71fbe36bed18cc3373b99414477a9713b2fe42d7ef64235713ab8eaf7e` |
| Mounted and focused reclaim checks | `566075a0a43a204386f04f1c8681d921ae32edeb0034b9e4fbf9342381124413` |
| Rocq transition check | `50a42f93a901ca30c1167e2e22f36739f962dc64ac817384ead7c2ae5cc11f2f` |

#### Trial bounded active debt append

The fixture reused the migrating Pool owner to append to the active
batch under the existing selector. It verified the selected queue
before publication. The owner matched the exact index digest and Pool
generation, and funded the batch and envelope with the existing coupled
publication path. The filesystem semantic root did not change.

The fixture appended 63 rows, then tried to add two. That attempt and
a stale-generation attempt left the selected root and member record
frontier unchanged. Adding one row succeeded. The recovered queue
matched the expected rows, including repeated keys. The protection
walk returned the selected envelope, base index, base pages and active
batch. A read-only FUSE mount refused a byte change in the selected
batch and reopened with the guard file intact after byte restoration.
The ordinary file mutation and writable import probes still refused.

This path rewrites the bounded active batch. It did not freeze or fold
that batch, retire storage, or carry an ordinary file write. Keep the
prototype off `master`. The next test must make room by freezing and
folding debt without losing newer rows or releasing selected objects.

| Input | Revision or SHA-256 |
| --- | --- |
| Prototype and mounted fixture | `a1bdbf0a7e6e2eab9f4e9d6d1f64fe42d772dc0e` |
| Trial CLI | `31b9184af234493f7e92019fc39a24572f3a0764488fed8880336703086b412d` |
| Mounted and focused reclaim checks | `651af671f100e186808ce5ff59b7bcf5630c7e7bb28f8fd9aa13e2b3dc185707` |
| `ReclaimDebtFold.v` and `ReclaimFoldAdmission.v` | `fc446b26fbe56184e9f3f8d249de2aba2eae41ba67740f9025bd8d85b83c85b9` |

#### Trial frozen debt and a fresh active batch

The migrating owner moved the selected reference from active to frozen
when active was nonempty and frozen was empty. It verified the selected
batch and published the new envelope and Pool root together. The
batch kept the same content key, placement receipt and record history.
The fixture then published three new active rows, including two updates
to the same key. Cold reopen returned the exact effective queue. The
protection walk covered the envelope, base index, base pages and both
batches, and the filesystem semantic root stayed unchanged.

The stale and occupied freeze attempts left the selected root and member
record frontier unchanged. A byte change to the active batch before
freeze refused selection at that same frontier. After a successful
freeze and fresh append, read-only FUSE import refused a byte change to
the frozen batch. Restoring the byte let the mount return the guard file.

The private owner can now freeze and reuse one active slot. It cannot
yet fold a frozen batch into a successor base or reclaim its storage.
Ordinary writable import remains fenced. The next trial must install
only the captured base and frozen coverage, preserve the current active
suffix, and read back the inherited base on cold reopen.

| Input | Revision or SHA-256 |
| --- | --- |
| Prototype and mounted fixture | `c9ca0e570111fd130ee6e5e5e89120846eb5f8bb` |
| Trial CLI | `d4c5e5f1a6670e257e00e698c6a284197a898c45719eff119efff1a3e4179bbb` |
| Mounted and focused reclaim checks | `95c4a880166e21fc263dd585736de934d5944493499eca475ad451bdb8801eff` |
| `ReclaimDebtFold.v` freeze check | `50a42f93a901ca30c1167e2e22f36739f962dc64ac817384ead7c2ae5cc11f2f` |

#### Trial folding frozen debt with a newer active batch

The migrating owner prepared a fold from the verified base and frozen
batch. It captured the owner and the generation at which the batch
was frozen, so reusing the same content would not revive an old plan.
The fixture then appended newer active rows. Installation checked the
base and frozen identities again, replaced the base and cleared the
frozen slot in one Pool selection. It kept the newer active reference.
A second installation of the same plan left the selector and member
record frontier unchanged.

Cold reopen returned the same effective rows when the fold was only
prepared and when it was selected. In the selected case, the inherited
page kept its record history. Read-only FUSE import refused damage to
that page and returned the guard after byte restoration. The trial
left the old frozen payload on the member and did not retire it.

The prototype rewrites changed prefixes but reads every base page to
identify and verify routing. It does not have bounded changed-path
reads, off-owner fold preparation, or a mounted foreground writer.
Keep it off `master`. Replace the flat routing scan with authenticated
path selection and price that path before qualifying performance.

| Input | Revision or SHA-256 |
| --- | --- |
| Prototype and mounted fixture | `d56a873b3b244bfc0f3d81ab2c9f1939be015883` |
| Trial CLI | `d5efef5c863b3415e63281ef9685f98d6b12e4e72fcfdcaebb99ecd8b206c4fe` |
| Mounted and focused reclaim checks | `dfcce44436d511a6dbe125838cd89a0275c5b9d39b08e37bea182e3eb0eeed2b` |
| `ReclaimDebtFold.v` and `ReclaimFoldRouting.v` | `9142003af0ddfc667b3be918398301beda2b58ef86b659f73c468d6f1ff51d73` |

#### Trial routing the fold to touched base pages

The routed base index authenticates each page's key prefix, row count,
and digest. The migration reads the flat base once and checks its order
and prefixes before selecting the routed index. It does not rewrite base
pages. Fold preparation charges the affected prefixes before reading any
base-page payload. The cold reader still checks all pages, including
that each decoded key belongs to its authenticated prefix.

The private singleton trial read four of 53 base pages, including two
under one prefix. The exact grant covered four reads and 43,134 payload
bytes. A grant short by one page or one payload byte refused without
reading a base page or advancing the member frontier. The Store counted
21 reads for the successful preparation and nine for the one-byte-short
case. Those counts include metadata and receipts. The grant itself does
not cover that overhead or place a limit on physical I/O.

The previous experimental reader mounted a flat-base successor but
refused the routed base. The new reader accepted both. After installing
the routed fold with a newer active batch, read-only FUSE import
refused a byte change in an inherited page. Restoring that byte recovered
the guard file. Writable import remains fenced. The current route reads
all pages in an affected prefix and does not qualify performance under
sustained or skewed load. Keep the prototype off `master`.

| Input | Revision or SHA-256 |
| --- | --- |
| Prototype and mounted fixture | `73594271b8f493d49179886965311ebee371443c` |
| Trial CLI | `fec86003da1a01ee7589977511ec663057be857ea386353bdb3415ab88fc3e68` |
| Mounted and focused reclaim checks | `5cdf53371dca08033f11a9ddc70b709f1bcc0b7fc71e3c73e8a4f455fd5d9dc1` |
| Rocq fold, route and quote checks | `ce2cd03e43cfa2a303cc35200b76da55fc24c690f86534806f3ec92b0bdf3608` |

#### Trial coupled filesystem metadata and debt

The trial quotes room in the active batch before staging a filesystem
candidate. The quote belongs to one Pool owner and the selected generation
and queue digest. One coupled publication selects the typed filesystem
root and active debt. The row quote does not reserve physical bytes or
admit a file write. The existing Pool publisher still prices the final
member append.

On disposable Linux, the fixture staged a permission change using the
normal signed filesystem transaction encoder. It verified that a
one-row-short quote left the selector and member frontier unchanged.
Damage to a selected base page also refused the fixture's strict
prepublication check at the same frontier. That check was not an
ordinary file sync. The first member sealed only the candidate metadata;
read-only FUSE reopened it at mode `0600`. The second member selected
the root and debt together; it reopened at mode `0640`. The recovery
fixture checked the exact effective queue on both sides. The guard's
file content did not change.

The runtime stays on the experiment branch. Before connecting this
mechanism to the normal write path, reserve a conservative metadata
and extent row ceiling before accepting dirty bytes. Hold the grant
through file sync and reject unsafe operations before they mutate the
trial Pool. Test process cuts, live damage refusal and writable reopen.

| Input | Revision or SHA-256 |
| --- | --- |
| Prototype and mounted fixture | `1f35d45772891dc4b78b355e73c0f12c3dd2dc48` |
| Read-only recovery CLI | `fec86003da1a01ee7589977511ec663057be857ea386353bdb3415ab88fc3e68` |
| Linux fixture executable | `7884fe82b8faec842fcf8a61d996f13292d2f98ad454dedcb1cc4cf1ecbb5e95` |
| Mounted and focused reclaim checks | `18e41427d0cd8a504e154ab5956f7436fce3cb9f452e8daf94eae5a5b0941a8b` |
| Rocq fold and admission checks | `fc446b26fbe56184e9f3f8d249de2aba2eae41ba67740f9025bd8d85b83c85b9` |

#### Trial one mounted overwrite with selected debt

On a disposable raw singleton, an ordinary Linux FUSE `pwrite` replaced
an existing 8 KiB file. The trial reserved room in the active batch before
accepting dirty bytes. It counted objects in the authenticated predecessor
manifest, its bootstrap objects, and the typed filesystem root. The
writer held that row quote until `fsync`. The existing buffered write path
still managed data capacity, and the Pool priced the selecting checkpoint.

| Test | Result |
| --- | --- |
| Kill the owner after `pwrite` and before `fsync` | Original bytes and zero active rows on cold reopen |
| Kill the owner after `fsync` | Replacement bytes and seven active rows from one Pool selection |
| Write with 64 active rows | `ENOSPC`, unchanged live bytes and member image |
| Damage a selected base page after accepting the write | `fsync` returned `EIO` without changing the member image; restoring the page let `fsync` select the replacement and seven rows |

Read-only FUSE served the exact bytes after each cut. The fixture compared
recovered debt keys, families, and deltas against the authenticated
predecessor and successor, and checked the selected Pool generation.
A second uncommitted write and unlink also refused. Ordinary writable
import without the trial opt-in stayed fenced.

The trial restricts admission to one outstanding whole-file overwrite of
one allocated chunk. It skips derivative commit work and maintenance, and
it does not establish a physical-space guarantee for the whole operation.
It checks the selected reclaim graph on the foreground path. Before
promoting the design, bound that validation work, fund the physical
checkpoint and maintenance turns, and prove repeated overwrites can make
progress without spending another writer's grant. The owner cuts are not
power-loss tests. No matched performance result is claimed.

| Input | Revision or SHA-256 |
| --- | --- |
| Experiment and runner | `93a9c346f510bb1fb11af1c242f9d61334b773f2` |
| Linux CLI | `1a836de8afb1e6eafb699f03bc0af843cf01eba05a05a46ce522f1864fefa1de` |
| Linux fixture | `4bf2130d06077b46b5cff372d1289b8bc92570931e51bb1f08b803b320e42aee` |
| Mounted and focused reclaim checks | `49bcc798fff99fbf564ca88ed7b476519c6b7312cec0d9e0371733226815753b` |
| Rocq row and selection model | `f0532d0e8a885018e887fe9f2fc1415078fabe8f12825919a931ee3c625a3996` |

#### Trial idle debt turnover on a mounted singleton

An idle maintenance service used the same mounted Pool owner to freeze
or fold one batch per turn. It could not change the selector while an
admitted overwrite was awaiting sync. A fresh owner folded a batch that
was already frozen on disk, then completed five overwrites. Neither path
retired member objects or relaxed the foreground damage check.

Two trials on fresh disposable Linux members each selected 24 ordinary
8 KiB FUSE overwrites, versus eight with the same binary and maintenance
turned off. Each selected two freezes and one fold. Both recovered the
last file bytes, exact selection count, and 169 queue entries. The
successful write-plus-sync p95 was 13.86 and 13.09 ms; the paired controls
ranged from 11.81 to 12.84 ms. Those samples exclude refused writes and
retry waits. Each turnover run made 121 refused attempts and took 3.47 s,
including the final retry window. This is diagnostic, not an OpenZFS or
sustained-throughput comparison. The strict live-damage and owner-cut
checks from the single-overwrite trial also passed.

The first fold produced 51 pages, including the seed page. The next
fold needed 91 and 92 pages in the two runs, despite merging only 113
rows. The routing format assigns a page to each populated prefix even
when it holds one row. Raising the cap would delay this failure and
increase the number of foreground verification reads. A packed range index
could reduce fragmentation, but folding preserves effective debt and returns
no member space. The [complete overwrite design](#specify-the-complete-overwrite-and-reuse-cycle)
accounts for allocation, retirement and checkpoint costs before choosing a
new index encoding.

| Input | Revision or SHA-256 |
| --- | --- |
| Experiment and runner | `04d7ed0b0608c6cd02adb449c38d4066ef134411` |
| Linux CLI | `95ae61d840c64a14d0f8f01d56e762566b5bb801a69faa8f3e8b5f784733a221` |
| Linux fixture | `63420a8cb90e8aa9b765e5b05bcb982065705a7caeac16c29934ebcc8c24f657` |
| Mounted and focused checks, first repeat | `1d5679237b55762b15834eaf70b7698cd4da67eb32d9e8c65e77e194718a4c64` |
| Mounted and focused checks, second repeat | `2cd34c34717ed399767de926f6aa55d468b8b0059789394a56f1ed76d493cc7b` |
| Rocq overwrite and turnover model | `68842fc80f589bb583cf4916a7401c359d1e235988e35f686ccf4605c8211ae0` |

#### Preserve file-sync damage refusal

Keep the current foreground check. In the [mounted damage trial](../PRODUCT_BACKLOG.md#reclaim-page-damage-trial),
changing only an older selected page after mount made the shipped `fsync`
return `EIO`. The page-carry trial acknowledged the overwrite, then both
ordinary reopen modes refused the Pool. Moving detection to scrub, drain,
or the next open is not an equivalent acknowledgment. The freeze/fold
design above specifies how to keep debt ordered and bounded; it does not
authorize dropping this check from the mounted path.

With the same selected references and receipt identities, one unread
page can differ between a healthy state and a damaged state. The owner
cannot distinguish them from the other pages or from its cached digest.
[MountedReclaimQueuePartition.v](../../proofs/local-root/MountedReclaimQueuePartition.v)
checks that, under these assumptions, accepting healthy media and
refusing damage to any selected page requires observing every selected
page. This bounds page coverage, not syscall count: one bounded read
can cover several exact frames. The model assumes a fixed observation
set on the healthy path and damage present during that check. It does
not promise detection of damage that occurs after readback.

For an equivalent mounted trial, bound **selected base and delta bytes
and pages**, not just the delta replay count. Reserve a funded retirement
turn before admitting a write that can grow that set. Block further growth
at the hard limit; folding rows into the base does not lower the total.
If the current root is already over budget, do not treat it as empty or
weaken its recovery. The bounded trial must decline that root until an
ordinary verified drain makes it eligible. A snapshot or a pin can keep
the bound full, so expose pressure rather than reclaim referenceable space.

Idle scheduling cannot stand in for that admission guarantee. In the
[mounted overwrite comparison](../../validation/performance/hosted-singleton/MIXED-FSYNC-EXPORT.md#measure-retirement-turns-under-overwrite-load),
600 ms between overwrites let the existing idle drain retire rows, but
selected history still exceeded the 32-page trial allowance. Give the
next trial an explicit, funded retirement turn at a quiescent boundary
before admitting another debt-producing write. Refuse further growth
when neither a bounded turn nor the write fits. Keep the existing fresh
page check for each selecting sync; do not widen the budget on refusal.

The [first explicit-turn trial](../../validation/performance/hosted-singleton/MIXED-FSYNC-EXPORT.md#try-one-retirement-turn-before-admitting-an-overwrite)
reused the idle drain. It refused without changing file bytes, but made
no sustained progress: filesystem metadata filled the allowance before
raw append pressure made its retirement path eligible. A reserved turn
needs a way to retire that class before the grow gate closes. Price the
legal placements and report debt removed after selection. Do not equate
an available worker, an extent-only drain, or a wider read allowance
with progress on metadata debt.

The [early exact retirement trial](../../validation/performance/hosted-singleton/MIXED-FSYNC-EXPORT.md#retire-metadata-before-append-pressure)
used the existing deletion and queue-selection path before the inventory
checkpoint was due. It removed rows, but each handoff reread the selected
queue and spent another append prefix. One probe refused that prefix
with ample aggregate credit. Use legal placement for the entire
retirement and successor plan, rather than a byte balance alone. Move
forward with the bounded base and debt representation. The existing
retirement batch is a correctness reference, not the foreground design.


Count the retirement turn's **net change in verification work**. A turn
can remove some rows and still add debt for the metadata it replaces.
For each hard limit (selected pages, verification bytes, and replay
budget), derive the charge from the complete selected successor, then
add the next write's worst-case increase and outstanding grants. Do not
infer fewer pages from fewer rows. At the limit, the turn must remove
at least as much work as it creates plus what the next write can add.
For example, removing eight selected pages and adding seven leaves room
for one more, not two. A prepared but unselected turn buys no headroom;
an uncertain publication requires recovery before admission resumes.
This headroom is a work budget, not evidence that the Pool can reuse
the underlying addresses.

[ReclaimFoldAdmission.v](../../proofs/local-root/ReclaimFoldAdmission.v)
checks this rule per charge dimension. It assumes exact charges for the
selected successor, not a row-to-page estimate. In the mounted trial,
record the peak and net change in those charges as well as append-window
use. At the hard limit, run the exact-fit and one-short cases with and
without a retained root. If one turn cannot make enough room, require a
bounded, funded sequence or refuse the overwrite. Reprice after each
selection; never credit unselected future turns. This avoids speculative
I/O on a cheap singleton. At scale, make the same check per Pool and
reserve legal placements on each required member. Compare accepted work,
refusals, and drain cost with matched OpenZFS and Ceph workloads before
changing the default.

First trial one sync: check its captured pages and receipts on an
existing host lane without holding the mounted owner. Before selection,
match the predecessor, member and receipt lifetimes, and admitted
operation again under the owner. Discard stale work. Preserve first-error
order, both selector barriers, and strict cold open. Share the check only
if already ready operations can use **one** selecting publication and its
exact predecessor. Close the group before the first read; never carry its
result to a different publication or wait to make the group larger.

Price the selected index before reading it. Once its digest verifies,
price all selected page frames and both receipt observations per page
before issuing any page reads. The Linux raw-singleton fixture checks
this boundary at exact fit and with one request or byte missing. A scoped
worker reads the prepaid pages against the quoted record identities;
the owner keeps the Pool open through collection. The owner discards a
completed check after a new canonical generation, even when the reclaim
index and pages are unchanged. This tests the handoff, not mounted
dispatch. A mounted trial must still retain the import claim through
terminal collection and match the exact sync attempt before selection.

A Linux raw-member fault test flipped bytes in selected pages and their
receipts. The owner and worker stopped at the same first damaged record.
The worker reported a page checksum mismatch where the owner reported an
unreadable placement target. Preserve the mounted failure class and
diagnostic context at collection rather than treating a failed wave as
stale, unfunded, or permission to retry. Check the actual `fsync` reply,
selector, and cold reopen on the mounted path before replacing the
shipped check. The fault fixture did not test that reply.

Keep the import-record descriptor and worker slot with the pending job,
not the `fsync` waiter. A cancelled waiter gets no evidence, even if the
reads succeed. Refuse export while the job is running or its result is
ready but uncollected. The Linux singleton fixture uses the ordinary
import lock to test both refusals and export after collection.
[ImportProviderCustody.v](../../proofs/local-root/ImportProviderCustody.v)
models custody and exact-attempt acceptance. The fixture does not yet
wire FUSE cancellation, so it does not qualify mounted shutdown.

#### Park file sync at the sealed reclaim check

The current FUSE adapter holds the inode's write-cache reconciliation
guard through the engine barrier, then retires the captured dirty ranges
only on success. The callback also waits for the engine before replying.
Releasing just the Pool owner would leave both constraints in place.
Do not put the reclaim worker behind `sync_open_handle` and join it there.
Reserve a slot on a shared host completion path before returning the
pending reply to it. Do not retain the adapter guard, engine mutex, Pool
owner, or queue mutex. The current callback does not have this handoff;
if the trial cannot return to dispatch, keep the current path.

Start with one ordinary local raw-singleton `fsync` using the combined
filesystem checkpoint. Keep the clean-file shortcut, `fdatasync`, snapshot
installation or rewrite, and other ineligible cases on their ordinary
paths. A retained read-only snapshot still protects its original births.
Capture the continuation inside checkpoint preparation, after the
successor manifest and tentative queue are known. Park where
`pending_checkpoint` would verify the predecessor, before
`try_publish_combined_filesystem_checkpoint`.
Keep the tentative queue off the live owner. Do not park an attempt that
already changed the selector, left an uncertain append, or cannot release
its temporary state without undoing unrelated work. Admit no second
publication for the same attempt. An optional check started before
`do_commit` is not a substitute: write-buffer drain and intent replay may
change the inputs or fail before the current reclaim check would run.

The continuation owns the pending reply, exact live open-handle incarnation,
inode and explicit sync boundary, and the versions of the adapter dirty
ranges it will complete. It also owns the sealed transaction's dependency
set, selected Pool root, index and quoted physical births, and admission
for scratch and completion. Use a logical conflict for overlapping inode
changes, not a held lock. Let disjoint work enter; if it changes a dependency
or selects another root, the sealed result is stale. If the caller is still
waiting, recapture through ordinary admission, not a retry loop or a second
check on the same captured publication. Bound collision retries; leave the
ordinary path available after a clean refusal to park before publication.

In the owner turn that consumes a ready result, revalidate the captured
identities and use the exact readback in place of that call's strict page
walk. Do not save it in the runtime as reusable read authority. Reject a
current failed check with the existing error class; stale work cannot report
damage on behalf of a different root. Neither case cleans adapter dirty
state. Keep the original selectors, final scoped sync, and uncertain-write
fence. Only after that same explicit barrier succeeds, finish the exact
captured dirty ranges under the adapter guard; never clear a later version
or an unrelated dirty range. Cancellation before selection discards the
result but retains import custody until collection. Cancellation after
publication starts cannot make a posted selector or final barrier unissued;
settle it or require reopen. Suppress only the cancelled reply.

The worker's `FsyncBoundaryToken` does not cover the adapter's other
dirty mirrors. In the Linux adapter test, a later write to the same
four bytes left the range snapshot unchanged. The worker's boundary
preserved the later write, but the old range subtraction and whole-inode
page-cache cleanup removed its dirty markers. Keep the synchronous
reconciliation guard until the parked path has a replacement.

For the first trial, use one conservative dirty incarnation for the
inode across its adapter mirrors. Advance it for every change that can
make an old cleanup unsafe, including a same-range overwrite, resize,
or a replacement mirror. Capture it under the reconciliation guard and
match it again under that guard before cleaning any mirror. If an
eligible writer or background path cannot participate in this check,
do not park that inode. Do not equate identical intervals with identical
dirty state, or reuse a version after eviction or counter exhaustion.
If the incarnation changes before selection, discard the attempt. If it
changes after the barrier covered the captured request, leave the current
mirrors dirty; the old barrier cannot clean the later write. This first
trial may retain some already-durable dirty bytes rather than tracking a
version per region and page. Measure the extra work before making that
coarser guard permanent.

Keep that incarnation in the pending sync slot, not a map that grows
with the number of inodes. The first adapter fixture admits one ticket.
A same-inode mutation invalidates it even if the dirty ranges do not
change. A mutation with no exact inode invalidates the slot; a proven
disjoint mutation does not. A terminal result releases only its own
slot. Retain the identity until collection so a late completion cannot
clear mirrors or consume a newly admitted slot for the same inode.

The fixture reports mutations explicitly; it is not a completeness
check for the daemon. The regular write handler uses the inode guard,
but `dispatch_setattr`, hole/zero in `dispatch_fallocate_file`, and
`O_TRUNC` in `dispatch_open_entry` can change the file or its mirrors
without that guard. Live snapshot rollback can clear mirrors for the
whole mount. Before mounting the trial, route those changes through
admission that invalidates the ticket before they can race collection,
or refuse to park when such a route can run. Check copy, background
writeback, handle release, and shutdown at that same boundary. A
worker's version check alone does not close these races.

For the first mounted progress trial, admit only a clean, already open
read-only `O_DIRECT` handle on a different inode of the same `noatime`
mount. Use the existing exact open-file view. If the view, handle, or pin
no longer matches, the read must leave this trial path rather than fall
back to the owner while the check is held. Exclude buffered cache fills,
write-only fallback handles, and the optional block-volume route. Direct
I/O alone is not enough: on a Linux raw singleton, a 256 KiB read through
the normal VFS engine returned exact bytes while the Pool owner was held
under `noatime`, without changing the root, append frontier, or the other
inode's buffered data. With `strictatime`, the same handle dirtied inode
metadata. This was an engine test, not a FUSE dispatch test.

Start the private carrier with a conservative mutation gate. Close it
before sealing the checkpoint and wait outside the owner for previously
admitted mutators to finish. While it is closed, let only the verified read
route pass and permit terminal collection, interruption and shutdown
control. A conflicting request can wait for admission without holding a
dispatch slot; do not silently drop release, forget or a pending flush.
Treat unknown opcodes and live admin, background drain and checkpoint work
as conflicting until covered. An opcode check for writable mounts or
pressure classification, by itself, is not that gate. Reopen admission
only after the check is collected and selection or refusal is settled.
This verifies read progress, not independent write progress. Retain the
ordinary route when the trial cannot drain or hold these boundaries.

The [native FUSE control](../../validation/performance/hosted-singleton/MIXED-FSYNC-EXPORT.md#native-fuse-control-at-a-held-reclaim-page)
held the first actual selected-page `pread` on the same mount. The
independent read could not return until the hold was lifted, even with an
already open direct handle. In the native host session, one receive loop
calls `Request::dispatch` before receiving the next request, and the
adapter normally takes the engine mutex even for an open-view read.
Release both boundaries before the held I/O: return from dispatch with an
owned reply, and let the admitted read use the exact view without waiting
on the engine or Pool mutex. A worker spawned and joined inside `fsync`
will still fail this control.

The host must wake the owner when a result becomes ready, including for
a lone `fsync` when no further FUSE request arrives. Keep the reply and
interrupt registration with the pending attempt; the worker posts only
its terminal result. Drive revalidation and the reply from collection
on the owner, not from a worker racing the next request. Test the lone
sync as well as read progress so another request cannot hide a missing
completion wakeup.

A bounded open-view read is not a bounded receiver turn. In the
[private two-hold trial](../../validation/performance/hosted-singleton/MIXED-FSYNC-EXPORT.md#inline-read-delays-collection),
an inline read of a disjoint file blocked in member I/O after the reclaim
worker's result was ready. The owner could not collect the sync until the
read returned. While a sync is parked, dispatch may serve an already
verified, charged reply, or make a nonblocking reservation and hand the
read and its reply to a worker. If that path is full or unavailable,
return `EAGAIN` in the private trial. Do not start member I/O, fall back
to the Pool owner, or wait for read credit on the receiver. A read may
not borrow the sync's completion slot or its drain reserve.

Separating dispatch lets the owner observe and collect the sync result;
it does not guarantee selection while a read holds a member pin. Where
publication requires an exclusive pin, preserve that check and use a
clean pressure refusal before selection rather than waiting on the
receiver. Test this case with the read still held. Count refusals and
drain in the matched comparison. On a cheap host with no spare execution
credit, refusal is cheaper than an extra dedicated thread. At scale, a
slow member must not stall receipt of completions for unrelated queues.

The [private live-pin trial](../../validation/performance/hosted-singleton/MIXED-FSYNC-EXPORT.md#select-with-a-disjoint-read-pin)
completed the ordinary singleton checkpoint before releasing the
disjoint read. The append frontier advanced and the read's exact
manifest and chunk births stayed unchanged. Use this as a positive
control for append-only publication, not evidence that a pin can be
ignored. A production handoff must establish before publication that
the whole operation fits the current append span and that neither the
publisher nor its fallback can relocate or replace a pinned dependency.
Otherwise keep the clean refusal. `MountedFinalSync.v` models this
condition; it does not prove that the ordinary publisher establishes it.

The [shared-only trial](../../validation/performance/hosted-singleton/MIXED-FSYNC-EXPORT.md#decline-the-shared-publisher-without-serial-fallback)
removes the serial fallback from this decision. Its low-watermark case
refuses without writing and then succeeds at the same watermark after
the read drains. This is a useful distinction on a small member: do not
spend write bandwidth on a fallback that cannot preserve a live pin.
It does not close the whole `fsync` boundary. The shared path can still
enter a broader barrier, and ordinary post-selection maintenance can
still issue writes. Qualify those paths or defer them before using
shared-only selection as production admission. Keep uncertainty fenced;
an attempted write is not a clean decline.

The [legacy tail trace](../../validation/performance/hosted-singleton/MIXED-FSYNC-EXPORT.md#trace-post-selection-writes-with-a-live-read-pin)
separates the quiet case from one changed quota table. Only the quiet
case reused the selector barrier without further member writes or
sync calls. The quota table is read separately on recovery: do not
classify its update as deferred maintenance merely because it runs
after selection. Before admitting publication with a live pin, either
include required updates in the funded selection or prove them already
durable. Defer only work that cannot change what recovery owes the caller.
The trace does not qualify reclamation or selector repair with a live pin.

The [owner-exit cut](../../validation/performance/hosted-singleton/MIXED-FSYNC-EXPORT.md#recover-after-owner-exit-before-the-quota-tail)
recovered the new file and its alias with the predecessor's legacy quota
table. No `fsync` reply had been sent. This rules out using root selection
alone as proof that the legacy tail is done. Leave the legacy path
synchronous unless the owner can prove that every recovery-required
record is already durable or is part of the funded successor. The cut
does not concern the canonical catalog's `space.quota` property.

A file-backed singleton test compared the worker result with the strict
queue encoder on a candidate that retained, removed, and added pages.
The two produced identical index bytes and page writes. Revalidating
and consuming the worker result did not repeat the member reads. A new
selection still invalidated it when the index bytes were identical.
Keep the checked index and quoted births with the pending attempt; do
not publish or cache them as authority for another sync.

[MountedFinalSync.v](../../proofs/local-root/MountedFinalSync.v) checks
the distinct stale, failed and cancelled outcomes and protects later dirty
versions under these assumptions. It does not model dispatch or durable media.
In a private mounted trial, hold one actual page read: an unrelated direct
read must reach the same mount and return exact bytes before release. Check
an overlapping write, replacement of the selected root, damage `EIO`, and
cancel/export while the read and then its completed result are held. Check
dirty-state cleanup and both cold reopen modes at cuts around selection.
On a serial client, this change only removes owner occupancy, not the page
reads or selector barriers. Compare untraced mixed and serial runs including
retries, pinned bytes and drain time. Reject it if the worker adds a second
scan or if a cheap singleton gains no independent progress or loses tail
latency. Do not infer wide-Pool or HPC progress from this one mount.

**Is this good enough?** It provides a way to bound work under pressure,
not an OpenZFS or Ceph advantage. A serial client still pays for every
selected page on each sync, and earlier joined and parallel reads did
not reliably improve elapsed time. On cheap hardware the first trial
must pay for strict reads, the foreground append and a valid retirement
turn on the same small member; if these cannot coexist, reduce the debt
limit rather than adding workers or requiring another device. At scale,
use independently owned placement queues where available. Grouping
inside one owner cannot by itself establish independent checkpoint or
recovery progress across a supercomputer. Reject a trial that needs a
growing base scan, fills its cap on a stable overwrite, or loses to the
matched reference after including refused work and drain time.

#### Fund replay and fold separately

Before issuing a debt-producing write, charge the exact worst-case
addition in rows and encoded bytes. Include selected frozen and active
rows and unselected grants in both the dataset and Pool replay limits.
On selection, move the grant to the selected charge; do not count it
twice. Begin scheduling freeze or fold when less than one maximum
admitted addition remains under any applicable limit: active batch,
dataset, or Pool. Recheck all hard limits at admission. Freeze changes
which batch owns the charge, not its total. Only a selected fold drops
the charge for its exact prefix.

At a freeze, close that batch to new grants. Collect the grants already
bound to it before selecting the freeze; do not silently reparent a
posted addition. This waits off the owner and need not stop admissions
on other routes. If the freeze cannot complete, its replay and placement
obligations still hold.

Replay credit is not reusable space. Before granting a new addition,
the Pool must cover the foreground append and existing holds, and still
fund the freeze and **every admitted fold row** at a conservative
one-row turn cost. Reserve actual legal placements on each required
member in the initial singleton design, not just a Pool-wide sum. For
an insertion-only immutable tree with a maximum admitted input height
`H` (levels on a root-to-leaf path), budget up to two output nodes per
old level and one new root. Price pending rows at that ceiling even if
the tree is currently shorter. Prove the height ceiling from the key
space or from node occupancy and the maximum admitted base cardinality;
do not discover at fold time that admitted rows can no longer fit the
tree. Also charge frames, receipts, commit and selector work, and any
span transition. Charge each occupied or admitted batch separately,
including a future freeze for the active batch. The Pool withholds
append credit in a legal window; it does not leave holes for raw replay
to cross. Keep that credit tied to the current layout until a successor
can cover the same obligations and any retained predecessor. Bound
authenticated reads and scratch separately. Use an authenticated batch
directory and cursor so the fold can open its oldest chunk without
rereading the others. A multi-row turn may share work but cannot spend
the suffix's reserve. If the quote does not fit, admit a smaller batch
or decline before issue. Check arithmetic and revalidate the plan at
selection.

One funded step cannot guarantee a second. A fold spends bytes; it does
not mint reusable space. After a successful turn, release the folded
prefix's replay charge. Count old nodes or delta frames as reusable only
after the Pool verifies retirement, retained-root and pin release, and
the placement allocator exposes that space. A clean pre-issue refusal
returns unused grants. A posted failure keeps its charge and custody
until collected. Collection returns only credit the allocator can prove
unspent; an uncertain selection keeps replay charged and requires
recovery. Reconstruct the charge and legal placements before resuming
admission; do not recreate claims on a new roster by scaling a byte sum.
If preparation spent part of a turn without selecting, reprice the
remaining batch against the new window. Do not retry on the original
quote. An active append does not invalidate a prepared fold. It cannot
race the final Pool selection: capture the current active head there and
publish both changes in the Pool's established order.

Use the existing host lanes, with at most one fold in flight per Pool.
An eligible Pool gets a maintenance turn before more debt is admitted
past its soft limit; rotate among eligible datasets so a hot dataset
cannot claim every turn. Issue only with a completion slot and a grant
that covers a nonempty prefix. On a stalled member stop new debt on
that route once the grant no longer fits. Do not retry in a busy loop or
release posted I/O's pins before terminal collection. Leave an issue
and completion slot for an unrelated ready Pool when the host budget
permits; one stalled member must not own every slot. On a host with
only one eligible slot, do not claim independent media progress while
that slot is held. Writes sharing a blocked member or a depleted Pool
limit may also wait. Keep pending foreground admissions bounded, and
report resource pressure rather than acknowledge unadmitted work.

If repeated same-key updates stop an otherwise eligible retirement,
defer only new debt additions naming that exact key before they issue.
Drain already admitted same-key additions, fold the remaining rows for
that key in order, and run the live retirement check. Release the key
after success, a clean refusal, or timeout before issue. After issue,
timeout cancels the waiter, not the exclusion needed by the posted
operation; keep it through terminal collection or recovery. A snapshot
or live reader may make the key ineligible even after the fold. A key
fence proves no absence and grants no right to retire; it is not a
Pool-wide pause.

[ReclaimFoldAdmission.v](../../proofs/local-root/ReclaimFoldAdmission.v)
checks aggregate replay charges, protection of held append credit,
funding for the frozen suffix, decreasing rank on successful turns and
the scope of a hot-key refusal. It assumes a valid placement price and
does not prove scheduling fairness, device completion, or steady-state
physical reuse.

#### Price the exact changed paths

For a frozen prefix, load the affected paths from its captured base.
Apply the rows in commit order, retaining the last value for each key.
Encode the final changed nodes once, from leaves to root. Keep untouched
siblings as exact immutable references. Price the new split nodes as
well as rewritten ancestors. Count a shared node once only when the
plan names the same typed object and exact bytes; a common key prefix
does not prove sharing or authorize dropping an intermediate dependency.
Check that every new reference resolves in the plan or the verified
base. The Pool still selects only the final root. The generic B+tree
flush walks all children; do not use it as the changed-path writer.

Check both the turn and the remaining work. The current bounded
singleton publisher caps a prepare at 128 objects (including the root)
and 256 KiB of framed bodies and receipts. Its separate append quote
also charges root sync, cleanup and held Data credit. The bounded path
requires an existing receipt-generation reservation; a generation
extension or span transition needs its own price and authority check.
The two fixed-slot receipt selector writes do not spend append-window
bytes; neither write nor barrier is optional. Validate this quote in
the actual legal window and reprice after reopen or a layout change.
Until the planner can preserve a tighter quote across recoverable
states, treat exact path sharing as savings when a fold runs, not
credit to admit more debt earlier. Start with smaller independently
funded batches if the worst-case reserve is too large.

**Is this good enough?** In a 16 MiB Linux raw file Pool, the existing
publisher took a six-node test plan with 96 KiB of usable Data credit
and refused an 81-node plan without an append at the same credit. The
larger plan fit at 320 KiB. With 2 KiB node bodies, a 2 KiB directory and
a 4 KiB root, the publisher quoted 24,936 and 232,311 append bytes in
the clean selected window. It appended 24,168 and 231,543 bytes for the
fitting plans. This uses the real publisher and sized test objects, not
the proposed tree codec. Funding the three-level split bound one row at
a time would reserve about 1.70 MiB for 64 rows and one freeze even in
that clean geometry. It cannot fit the 508 KiB staging window observed
in the earlier mixed 16 MiB pressure run, even before other holds. That
staging window is not usable Data credit. Start with a batch limit that
fits the legal window and measure the resulting selection rate, held
bytes and recovery work. On wide Pools, the same
quote needs exact placement per member and independent worker lanes.
Neither a local capacity pass nor fewer node writes establishes an
OpenZFS or Ceph win or proves supercomputer-scale checkpoint progress.

[ReclaimFoldPathQuote.v](../../proofs/local-root/ReclaimFoldPathQuote.v)
checks that exact-node deduplication retains the needed nodes, and
that neither the prepare cap nor the window check substitutes for the
other. It assumes the exact node list and its charge; it does not prove
tree editing, placement, or sustainable reuse.

#### Check inherited paths at cold reopen

Bind a node's identity to the dataset, kind, expected level and route,
as well as its bytes. The parent determines a child's interval; the
child cannot claim another interval. Verify every inherited reference
on ordinary cold reopen, even though foreground preparation need not
visit an untouched sibling. A digest match does not replace the check
that each row lies in its leaf and each slot is unique and ordered.

A private three-level radix fixture on a raw singleton updated two
leaves by reading and rewriting four of nine nodes. The existing Pool
publisher kept the old tree selected after the new objects were durable.
Only selecting the root exposed the new tree. Cold validation then
read all nine nodes and refused a damaged inherited leaf without falling
back. The fixture also refused a three-read grant for the four-read
update and a leaf that exceeded its row limit, with no frontier advance.
[ReclaimFoldRouting.v](../../proofs/local-root/ReclaimFoldRouting.v)
checks non-overlapping child intervals, unchanged sibling references,
and read-credit subtraction. It assumes authenticated parent slots and
correct prices; it does not prove a disk decoder or the Pool selector.

#### Bound split growth with occupancy

Prefer an immutable ordered B+ path for the first full-key trial.
Compressed radix paths remove runs without branches, but not a chain
that branches at successive bits of a 256-bit key. A tight radix
depth based on evenly distributed keys is not an admission bound.
Occupancy gives the B+ path a bound that does not depend on key
distribution. It also lets a worker keep exact references to untouched
siblings instead of serializing them again.

Try at most 32 rows per leaf and 24 children per branch, with non-root
minima of 16 rows and 12 children. Split an overflowing leaf into 16
and 17 rows, or an overflowing branch into 12 and 13 children. Insert
the two resulting references in place of the old one; if the root
splits, publish a new root above the pair. For a path of `H` old
levels, one insertion can emit at most `2H + 1` nodes. This bounds
insertion and replacement, not deletion or rebalancing for retirement.

Bind each child reference to its expected level, lower key, encoded
length and content digest. Use the next child's lower key (or the
parent's upper bound) as the exclusive upper bound. An insert below
the current minimum follows the leftmost path and updates the minima
on that path. The cold reader checks occupancy, order, and bounds.
Keep encoded reads, decoded scratch, and framed member reads as
separate charges. The fixture charged just the exact selected node
body length before its strict read; a production grant must also
charge framing, receipts and the cost of the selected carrier.

A root with `H >= 2` levels must own at least `32 × 12^(H-2)` distinct
keys. Charge the base key count plus a conservative upper bound on
all frozen, active and granted additions before admission; duplicates
can overcharge but must not undercharge. For example, an admitted
population capped at 262,144 keys cannot reach six levels, whose
minimum is 663,552. Do not use the example as a default. Match the cap
to the Pool's legal window and charge a split at the maximum admitted
height; a previously admitted row must not fail just because its leaf
is full. [ReclaimFoldSplit.v](../../proofs/local-root/ReclaimFoldSplit.v)
checks that split slices retain the ordered input, derives the height
bound from occupancy, and checks the output-node count. It assumes
valid ranges, exact row counts and a path-only editor.

**Is this good enough?** A 16 MiB Linux raw-member fixture updated a
768-row tree whose keys shared the first 30 bytes. One insertion split
the leaf and root, reading two node bodies (2,934 bytes) and staging
five nodes. The nodes and selecting record cost 7,552 framed bytes,
including their receipts but not sync or allocator holds. Cold reopen
checked both root choices and the unchanged sibling birth. This makes
the split bound concrete for a cheap member, independent of hash
dispersion. It does not show that repeated turns leave enough physical
space to reuse, or that many pools share device queues well. Keep the
bounded trial local before claiming wide checkpoint or Ceph progress.

For a mounted trial, hold a fold after it authenticates a frozen
prefix. Append a newer value for the same key and debt for a different
key. Cut before and after the fold selects; both ordinary reopen modes
must recover the same effective rows, and retirement evidence for the
old value must not remove the replacement. Corrupt an untouched base
page on a disposable image and check that ordinary reopen refuses
without picking a predecessor. Use a healthy control to show that this
refusal was not caused by the fixture. Withhold a member completion
until one Pool reaches its hard limit; check no new unfunded append,
no fold credit returned early, and progress on a distinct live Pool.
Replenish physical credit through verified reuse, then show that debt
returns below the soft limit. Measure foreground p95, held bytes, fold
and retirement progress, and cold reopen as old debt grows. Re-run the
matched OpenZFS gate; fewer calls alone are not acceptance. Coordinate
the mounted trial with the overwrite receipt owner rather than creating
another selecting path.

### Wait on the dependency, not in the owner

An operation may have to wait. The thread that admits it, the Pool owner,
and an executor needed by unrelated operations must not wait with it. This
is a requirement for foreground, maintenance, and recovery, not an
optimization to apply only where a benchmark stalls. The owner checks
identity and conflicts, grants bounded credit, and applies a ready result.
It does not pin a mutex, a dispatch slot, or a pipeline worker across member
or network I/O, a device barrier, a compute job, or another lane's credit.
Bound the work of each owner turn by records and bytes, not just by elapsed
time. Controllers may wait outside those turns for a requested observable
result. Do not equate lock-free algorithms, more threads, or parallel parts
of the same batch with independent request progress.

Use a continuation that owns the request, its exact dependency identities,
and its reserved completion slot:

1. **Admit.** Resolve just enough live state to identify the operation and
   its conflicts. Reserve up front the work, pinned bytes, physical ranges,
   and completion and control credit needed to finish or fail. If a lookup
   requires I/O or credit is temporarily unavailable, register a bounded
   waiter and return to dispatch. Resume and revalidate; do not retry in a
   loop under the owner or spill to a private pool. A waiter must not hold
   a worker or monopolize credit it cannot use.
2. **Run.** Submit ready, disjoint work to the appropriate shared lane.
   Carry exact admitted handles and immutable inputs, not a way back into
   the live allocator. A task waiting for a different lane returns its
   execution slot; its allocations and custody stay charged until terminal
   release. Clean up after EOF, cancellation, timeout, and owner loss using
   the original completion, not a replacement request or an error reply.
3. **Apply.** On completion, consume the ticket once, recheck the relevant
   identity and conflicts, and wake its dependents. A ready operation may
   advance unless one of *its* dependencies is unresolved. A commit chooses
   only ready, dependency-closed changes at the current root; exactly one
   selector transition for a Pool can be in flight. Its barrier and readback
   run outside the owner. Requests can still admit, prepare, install and
   verify other ranges while the selector is in flight. Do not acknowledge
   a sync ticket until its exact commit and dependency floor are durable.

For the ordinary EC data prepare, detach at the caller as well as at the
member syscall. The existing inline FUSE callback did not read an
unrelated `READ` or `WRITE` from `/dev/fuse` while a real prepare sync
was held. Sending that sync to a worker and joining it in the callback
cannot fix this. The continuation must keep the staged member ranges,
exact expected receipts, owner generation and completion credit, without
retaining live Pool access during the barrier and readback. On return,
verify the exact ranges and authority used by that batch before letting
its sync depend on a root selection. A short read, failed barrier, stale
owner, or lost provider cannot certify prepared data or acknowledge the
sync. An independent request must reach the same mount during either
hold; verify media progress separately from a buffered write reply.

For standalone named volume lookups, detach the map read before considering
map caching. Holding the exact map delayed a sibling even when the primary
request was for a hole. Both warm populated and sparse reads refused the
damaged map. A decoded-node cache keyed by root, receipt and birth still
cannot see damage at the same address unless the read checks the bytes.
Do not use cached absence to turn an unreadable map into zeros.

Start with a clean standalone export and one small level-zero node. Under
the owner, bind the exact export view and select a shared pin for the node
and receipt locations. Verify those frames and the node's digest and
geometry outside the owner. Re-enter only for admission of the next
exact dependency, or to confirm that the verified absence still answers
the admitted view. Refusal drops the pin before taking the guarded path.
Do not give a task a live allocator, wait for a pin while holding the
owner, or trust an index identity as evidence of readable bytes. Leave
multi-level walks on the existing path until the same per-step rules and
an end-to-end wait budget are verified.

A held span leaf still stops a sibling, including for a hole inside that
leaf. A verified absent child needs no leaf read. By contrast, a hole
inside an existing leaf needs that leaf to verify, even if the request
needs no allocation bytes. Keep this distinction after warming and
under damage; never ask an unrelated leaf to prove absence.

For the next handoff, prefer one shared pin for the level-zero map and
at most the leaf selected by that freshly verified map. Capture a
read-only member source and the expected map under the owner. Look up
the leaf's payload and receipt locations together under the index's read
lock, release that lock before I/O, and check both frames, the parent
digest, and the leaf shape. Preserve the current integrity checks. The
pin prevents reuse, not an index change or publication. Before using
spans or returning zeros, drop the pin, re-enter the owner, and check the
same import, export view, exact map and leaf identities, and current
visibility. If any check fails, use the guarded reader; do not convert it
to absence. Reuse the read-only source boundary, not the signed
replacement reader's publication contract. Never hold the pin while
waiting for work or credit on another lane.

Cap metadata bytes and positioned reads before I/O. Compare the one-pin
walk against the shipped map-only path under mixed reads, writes, and
reclaim. It removes the guarded leaf I/O without adding an admission
between nodes, but can keep an append generation pinned through two
media waits instead of one. A successful sibling hold alone shows
neither lower device work on cheap hardware nor sustained scale or
OpenZFS/Ceph parity.

A two-reader cap bounds live pins, not the wait for the last release.
In the Linux raw Pool fixture, each of 16 reads completed exactly but
left a successor pin active. A checkpoint that was due before the first
pin remained unable to retire history until both slots were empty. Lowering
the cap alone would trade away overlap and still leave a race to acquire
the next pin. Polling faster cannot help while the generation stays pinned.

For sustained reuse, distinguish pressure calculable without the pin count
from permission to install a checkpoint. At a payable reclaim boundary,
close admission to new pins on that member generation and let admitted I/O
finish without holding the Pool owner. Give the checkpoint the next
admission before reopening reads. Do not revoke a live pin or route new
reads into an equivalent guarded wait. Limit admission and the burst of
checkpoint work; release the fence on refusal without treating a failed
fit as a pin wait. Do not reserve a checkpoint turn just because one read
was slow. Require an alternating-read and overwrite test on the carrier
that verifies exact bytes, reuse, and bounded tail latency on both lanes.
This orders reuse after terminal read completion; it cannot bound recovery
from media that never completes I/O.

The named ublk carrier reproduced the capacity cost. A reader held a
leaf while a sibling rewrote a fixed range until the 16 MiB member
returned `ENOSPC`. The idle checkpoint installed after the reader
released, before the writer retried. A serial seal advanced the raw
selector during the hold, but did not install a reusable inventory.
Measure actual inventory installation, not selector generation alone.

Put the turn at the standalone read admission boundary, including
re-entry from a detached stage. Refusing a raw pin alone is insufficient:
the current adapter can then issue a guarded read. Let terminal replies
through, but park requests that would start another media read; use the
existing queue depth to bound parked requests. During a drain, leave
flushes of already accepted writes runnable. A fresh writer without
credit can wait outside the owner for the reserved attempt and retry
admission once. Preserve `ENOSPC` if that attempt cannot fund the write.
Keep this independent of mounted and clustered admission.

The standalone singleton now reserves this turn only after a physical
append-credit refusal on a clean owner with a due checkpoint. Its one-second
budget bounds the pin drain, not checkpoint I/O or time to reacquire the
owner. On expiry it withdraws admission without revoking any live pin.
The existing idle and write-boundary paths still handle unpinned work.
No format, flush acknowledgment, or allocation rule changes.

[LeasedRawRead.v](../../proofs/local-root/LeasedRawRead.v) checks that a
reserved turn cannot refill a pin slot or install before the active pins
drain. Expiry preserves the generation and active pins. The model
requires media admission to honor the gate; it does not prove that the
scheduler wakes the checkpoint or that a viable window exists.

**Is this good enough?** This can preserve sibling progress without a
memory cache or extra worker on a small host. It still pays for each map
frame and can add an owner handoff on a populated read. Measure both the
uncontended path and sibling progress under mixed I/O before extending it.
At scale, bound work by path depth and charge live read pins to reclaim;
do not expand the budget just to detach deeper walks. The measured zvol
gap rules out calling a lock handoff a parity result.

Order overlapping writes, EOF/append, namespace mutations, snapshot cuts,
allocation reuse, and root succession where those dependencies actually
exist. Keep same-directory operations under bounded conflict admission;
never use a Pool-wide FIFO for unrelated file bodies. Conversely, do not
bypass an unresolved conflict, uncertain publication, or missing quorum.
Device-level flush ordering and management operations such as export may
require deliberate fences; stop the relevant admission, then drain without
holding an owner guard. Reserve space, slot and scheduling progress for
completion, publication and reclamation even when all foreground data
credits are spent. Exhausting one Pool's credits must not block a different
Pool's ready work. There is no guarantee of progress from a lost member or
quorum, or while every eligible device lane is physically blocked.

| Stage | What may be ordered | What must run without holding the owner or dispatcher |
| --- | --- | --- |
| Read and lookup | admitted view, dirty overlay, reply revalidation | metadata and payload fetch, checksum, decode, decrypt, copy |
| Write and allocation | conflict admission, exact credit and birth, retire/reuse authorization | preparation, encode/encrypt, body install, durability and exact readback |
| Namespace, snapshots, sync | conflict sets, selected root, exact acknowledgement floor | changed-page construction and verification, dependency and selector I/O; no wide protection walk under the owner |
| Scrub/repair, trim, rebalance/rebake | pin, authorize, apply exact change through the same publisher | scan/verify, parity, relocation, discard and their joins, in separate lanes |
| Replay, takeover, export | choose authority; fence or drain before the next owner serves | independent member and referenced-page verification, bounded replay slices, terminal drain; selected dependencies must verify before admission opens |

Before implementation, trace each affected transition from the real caller
through enqueue, provider, completion and reply. Record the wait it could
introduce, who holds each resource, what is still runnable, and how the
resource is released on every outcome. Reject cycles in the wait graph
before writing the carrier. Then exercise the predicted cuts: hold A at
admission, body I/O, readback or selector I/O; observe the next independent
request reach **its actual next phase**, not just return a buffered write
or show a worker name. Fill one lane and one Pool, stall a completion
consumer, and prove that the other lane, another Pool, and control/drain
still advance within their reserved limits. Count full queue time, held
bytes and deferments, including the final drain, in the matched benchmark.

[PoolExecutionOrder.v](../../proofs/local-root/PoolExecutionOrder.v) checks
that an unrelated ready body can be dispatched despite a parked body or a
busy publisher, while root selection still requires a vacant publication
slot and an exact ready predecessor. It assumes the caller supplies the
complete dependency set, backed credits and exact identities; it does not
prove worker progress, storage barriers, or correct Rust integration.

### Match the reply to its acknowledgement floor

Keep ordinary buffered write, dirty close, explicit sync, and final-layout
completion separate. The first direct-placement slice preserves the
installed callbacks and failure boundaries:

| Request | What must complete before success |
| --- | --- |
| Buffered write | Admit the exact returned prefix under ordered live visibility. Reserve enough to carry the accepted bytes and their metadata to a commit or surface a failure. |
| Dirty close (`FLUSH`) | Complete the required materialization and report its write or barrier failure on that close. The mounted path can also publish under its commit policy; close alone does not promise that every dirty dependency is recoverable. `RELEASE` is not a substitute for reporting the error. |
| Explicit sync or synchronous write | Establish recoverability of the exact effects covered by the operation, including the metadata needed to find the bytes, under the requested and supported failure policy. The existing path verifies selection through the Pool commit. Qualify [durable dataset intent coverage](transaction-writeback.md#reserve-a-persistent-intent-log-per-dataset) before using it as an earlier reply point. |
| Explicit final-layout requirement | Also verify that the required protection and placement are selected. Recoverability via replay alone does not qualify. |

Capture the exact accepted bytes or namespace effects at admission, including
the count on a short write. Bind the evidence to that operation, cut, owner
epoch, and policy revision. File sync must cover its file dependencies;
directory sync must cover the required namespace changes. Do not assume the
ordinary FUSE mount forwards Linux `syncfs` or that a local result proves a
remote copy. Test each exposed barrier through its own carrier. A later
commit can answer an earlier waiter only with evidence for that waiter's
exact covered effects. Missing or uncertain evidence cannot turn into a
weaker success. A preselection refusal leaves the prior live state intact;
uncertain selection requires fencing and recovery, not a clean retry.

The [mounted mirror synchronous-write check](../../validation/performance/hosted-singleton/MIRROR-DSYNC-FLOOR.md)
exercises this distinction on an existing file. With both members online,
the direct `O_DSYNC` overwrite survived owner loss without a later sync or
close. With one member explicitly offlined, it returned `EIO` and reopen
recovered the old bytes. A faster ingest path must preserve both results;
this check does not qualify a replay-only acknowledgment.

[ForegroundAcknowledgement.v](../../proofs/local-root/ForegroundAcknowledgement.v)
checks the reply against exact evidence and the requested floor. It keeps
close error checks separate from recovery, and requires both recovery and
selection for a final-layout reply.
[MountedAcknowledgedPrefix.v](../../proofs/local-root/MountedAcknowledgedPrefix.v)
separately models preservation of earlier accepted live work on refusal.
Neither model supplies the evidence or proves a carrier's failure policy.

Rebake can change the layout of an already committed representation only
through the same publisher, after verifying the replacement against the
protected input and its policy. It cannot retroactively earn an earlier
sync reply or free a still-pinned source. A future replayable ingest path
must commit the replayable effects under that same authority; do not make
it the ordinary close fast path by dropping close's error checks or
switching durability policies during saturation.

Start with short, bounded admission and direct placement on software-only
hosts. For wide checkpoint bursts, group independently ready operations
without waiting for a full group or serializing their preparation; still
measure how many commits and barriers the publisher can sustain. Compare
matched OpenZFS or Ceph workloads through explicit sync and the same
recoverable cut. For a replayable candidate, also charge drain, deferred
writes, and retirement until both arms reach the same final protection.
A faster close or an unbounded deferred backlog is not a win.

#### Accept ordinary arena writes before selecting them

The disposable arena currently holds every successful FUSE WRITE reply
until its selector converges. Test an earlier reply for an ordinary
write, while keeping both publication barriers. This changes when an
ordinary `pwrite` returns. It must not move failure from a dirty close to
an explicit `fsync`, as the separate
[retained-close trial](transaction-writeback.md#preserve-the-close-failure-boundary-before-moving-the-seal)
did. Keep the synchronous arena as a control and leave ordinary shipped
mounts unchanged until the candidate qualifies.

The mounted request trace on Linux `7.0.0-44-generic` confirms that
`FOPEN_DIRECT_IO` does not identify a synchronous write. `O_DSYNC`,
`O_SYNC`, `RWF_DSYNC`, and `RWF_SYNC` arrive as sync flags on the WRITE
itself. None of those calls sent a later FUSE FSYNC in the fixture. The
ordinary descriptor sent separate data-only and full FSYNC requests.
Closing a duplicated descriptor produced two FLUSH requests on its file
handle, followed by one RELEASE. Use the strongest request or open-handle
sync flags. Do not infer the requested durability from the use of direct
I/O or from the flags saved at open alone.

| Request | Proposed arena reply boundary |
| --- | --- |
| Ordinary WRITE | Collect the exact successful host placement and install its locator, digest and inode time in the Pool owner's live view before replying. This does not select a successor. Refuse before accepting if the full placement and eventual publication are not funded. |
| Synchronous WRITE | Hold the reply until both barriers and fresh verification complete and the owner collects the exact publication. Use the same closure for data-only and full sync in this fixed-length scope. |
| `fsync`, `fdatasync`, or dirty FLUSH | Capture the exact outstanding write for that inode in the owner. Complete that write through both barriers before replying to the captured requests. Report the same publication error to each waiter. A clean explicit sync still checks the selected state. |
| RELEASE | Remove the handle without dropping accepted state, claiming another publication, or hiding a FLUSH error. Clean export must drain accepted work or fail without claiming a clean export. |

Use the existing two reservation slots and one outstanding overwrite per
inode. In the first candidate, keep one frozen publication per Pool and
no waiting period to attract a group. Reply to and read a completed ordinary
placement even while unrelated publication is blocked. The host READ lane
must verify the full digest against the exact placed or selected locator.
Recheck that locator on collection. Never return predecessor bytes to a
read that must observe an accepted replacement. Do not extend the live
view to retained snapshots. Keep each destination charged from issue
through exact collection. Pinned old births still prevent retirement.
The current allocator does not authorize freeing a live placement just
because a handle closed or a caller canceled its reply.

When pressure cannot admit another write, drive bounded publication or
return the existing retry or space error before accepting new bytes.
Do not treat a failed or uncertain publication as a free transition.
Fence the owner and resolve the selected state on reopen. A read or
retirement may not borrow the other lane's capacity or bypass custody.
Any broader rollout needs a configured host-wide bound on parked placements
in addition to the per-Pool bound. Do not add a per-mount executor or change
the media format to test the reply boundary.

For mounted acceptance, hold the publisher before any selector write.
Check that an ordinary WRITE returns, its new bytes are visible on another
handle, and a synchronous WRITE or barrier that depends on publication
does not return. Cut the owner before selection and after acknowledged
sync and compare exact live and retained bytes. Repeat across pressure,
old read pins, duplicate-handle close, a clean unrelated sync, member
failure that must surface through close, stale completion and cross-Pool
capacity. A barrier that returns an error must not permit older bytes to
escape via the live view. Pair the full mounted workload through both
close and explicit sync against the existing runtime and OpenZFS. Report
ordinary WRITE latency separately from the durable workload, with equal
usable occupancy and durability. Syncing after every single WRITE may
shift the wait without reducing work; count actual publications, barriers,
and deferred work before claiming a throughput improvement.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Mounted Linux request trace on `work/selected-overwrite-arena` | `f53a4d63366bbd06fcc863ef8a9e37a42da8a7ba` |
| Request trace; existing mounted recovery and progress regression | `37333767059b0aac3225e48a879f92b7e9b24aba250fe5d401135ef4f01c6dac`; `7934e4cbfc9a78108fcf01632852ab5a08c365c31e5c3de7e395a68b5435684f` |
| Single-grain visibility and exact reply model, `ArenaWriteCut.v` | `ece22542afd55d384e9298933351747033b0cd53` |
| Rocq compile and kernel check; seven closed results | `2cbb95c3e952fcc971a96d85434f711f4b8ebb4d7ba890d136cd2c7be37262f3` |

The opt-in arena now exercises this boundary on disposable Linux. With
publication held before the witness write, an ordinary WRITE returned
and a second open handle read the exact replacement. An owner kill at
that point recovered the predecessor. An owner kill after sync and dirty
close recovered the replacement and its timestamp. An injected witness
write failure returned `EIO` through both `fsync` and duplicate-handle
close. The owner refused further live access until recovery. Synchronous
WRITE stayed blocked while the publisher was held.

**An earlier WRITE did not remove publication work.** All 60 measured
arms reopened with exact live and retained bytes. With two clients in
the dirty-close loop, the early reply reduced WRITE p95 from 5.98 to
1.51 ms and raised close p95 from 0.13 to 4.59 ms. Throughput through
close changed from 46.64 to 47.13 MiB/s. Both arena arms averaged one
publication and two guest flushes per overwrite, including warmup.
The two-client explicit-sync loop improved from 37.78 to 42.85 MiB/s
but still trailed OpenZFS `sync=standard` at 57.76 MiB/s.

The 69.25 MiB member files used the same backing disk, but usable
occupancy did not match. Both arena arms ended with 2 live, 28 retired
and 2 free grains out of 32; OpenZFS reported about 31 MiB available
after its drain. The dirty-close comparator used `sync=always`, which
promises durability before WRITE returns. This diagnoses the existing
path; it does not qualify equal-capacity performance or power-loss
recovery. Host-wide bounds for parked placements and opt-in progress
under cross-Pool saturation remain unqualified.

Keep the candidate off `master`. Changing the reply point is useful for
live visibility, but do not widen it as a publication fix. A new
candidate must reduce durable work or overlap work that the application
would otherwise wait for. Compare the full loop with matched usable
capacity and effective free headroom, and report retired but reusable
space separately. Do not equate occupied arena slots with permanently
used space, or insert a wait just to collect more writes.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Candidate and evidence on `experiment/arena-live-write` | `d4635d64dc2853525400559004c38656b7c857c7` |
| Complete sync and close comparison on `experiment/arena-live-write` | `9192ddb9d410977dd504a5b2f6a76524546a130a` |
| 60-arm Linux benchmark transcript | `a11f4888ba37e6257f81c9d16dfae76a100eb14c9d519f8f3773ac498235dabd` |
| Five opt-in mounted cases on Linux `7.0.0-44-generic` | `e72507d8146fcf6008a6394fd451959558a43f7a480ada6ed8ecf1df7ff3d5c9` |
| Default mounted regression; focused library suite | `7934e4cbfc9a78108fcf01632852ab5a08c365c31e5c3de7e395a68b5435684f`; `2932f8e4e716eba0edf0d902dcf492d00579164ae30c44a2c8a9a8f0c1568f2d` |

#### Separate usable headroom from physical occupancy

A pressure control matched the arena's effective data headroom and
OpenZFS dataset `available` to a 3.5 MiB target within two 128 KiB
records. It kept the equal-length files and the same backed guest disk.
After warmup, each arena had two free grains. With two clients, another
26 retired grains could be reclaimed, while two were snapshot-pinned.
That makes 3.5 MiB of effective headroom, but only 256 KiB immediately
available for placement. The arena reused addresses at new births.
Both arena modes still issued two guest flushes per timed overwrite.

All 24 arms reopened with exact live and retained bytes. The OpenZFS
arms also verified their filler, which occupied about 27.3 MiB. In the
two-client write-plus-`fsync` loop, the default arena reached 39.42 MiB/s
at 7.00 ms p95, and the early-reply arena reached 47.45 MiB/s at 5.82 ms.
Filled OpenZFS `sync=standard` reached 20.18 MiB/s at 18.07 ms. The two
arena arms had the same publication and flush counts, so the early
reply did not remove durable work.

A separate 12-arm control isolated the fill on OpenZFS. With two
clients, the same standard-sync workload dropped from 58.26 MiB/s
without filler to 17.63 MiB/s with filler. Timed flushes rose from
192 to 762–793. The control drained setup work before starting the
clock. It measures the cost of the fill on this small file-backed
fixture; it does not identify which OpenZFS path issued those flushes.

Keep both the roomy and filled results. Equal headroom does not make
this an equal-content comparison: only OpenZFS held the filler. The
next capacity series should keep the same live and retained payload in
both filesystems, then vary usable size and report the resulting free
headroom. Count live, retained, reclaimable and immediately free space
separately where the allocator exposes them. Disclose metadata and
recovery reserves, and keep repaying retirement work in the timing
window. Use the same write and `fsync` boundaries at each capacity.
Do not promote the early-reply runtime based on this pressure control.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Pressure and fill controls on `experiment/arena-live-write` | `c2151b5eca880184a550238b3e08ec2587f2fcbe` |
| 24 pressure arms on Linux `7.0.0-44-generic` | `154817445503517baa38baa13daf2ae23db317164a2c4ab51bc7f962e5560197` |
| 12 filled and roomy OpenZFS arms | `4aeb234457c54ad30c18d870f6b95ed7c3a4c3f5945ba22b624f0488527c052b` |

#### Drain retirement rows before they block placement

The equal-content sweep used two 128 KiB live files and their retained
predecessors, with no filler. The first run completed the 32- and 64-grain
arms. All 12 arena arms at 256 grains returned `EAGAIN` after 128 writes,
including warmup. The selected graph still had 126 free grains. The
writer had exhausted its retirement-row budget and only attempted
folded retirement when the number of free grains was low.

The candidate folds an eligible retirement at 126 selected rows as well
as under free-grain pressure. This leaves two row credits for pending
placements. The selected-free destination and the retired birth remain
separate. The fold uses the existing page charge and both barriers. The
eligible-retirement check still excludes retained and read-pinned births.
If no retirement is eligible, the existing hard limit still applies.

The rerun completed all 54 mounted arms and verified exact live and
retained bytes after reimport. At 256 grains both arena modes ended with
126 retired rows and 128 free grains. The fold keeps the work
progressing on this fixture; it does not reduce publication work.
At 256 grains and two clients, early-reply arena reached 36.12 MiB/s at
9.30 ms p95 against OpenZFS `sync=standard` at 46.04 MiB/s and 6.53 ms.
The two reported headroom measures were about 31.5 and 39 MiB. Keep the
runtime on its experimental branch; this does not establish parity.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Equal-content comparison and row-pressure candidate on `experiment/arena-live-write` | `cbc3f83b9efba0757a59ed4c36016aeac4ddd430` |
| Baseline, 42 completed and 12 refused | `c77aef631ae2ef1964d46ad99f52363fdc66579294d6980706170884c431b812` |
| Rerun, all 54 completed | `2dd579165945a8b41f06bea4ced33d4f1b9dd81b8c192b23e9347364490f59a3` |
| Focused Linux tests, 211 passed and two ignored | `b0d2168745e027845424f279f8d21e772b74f9e8ffcbab585e46759dbab8d3da` |
| Rocq compile and kernel check, 14 closed results | `59c23790f64fd4e8dbbd1c6a8801a48f582933679e259fd935894ed47cdd8a60` |

#### Drain an already full retirement index on reopen

The prior row-fold candidate still returned `EAGAIN` after opening an
arena with 128 retired rows and 126 free grains. The mounted owner now
uses the writer's admission result to distinguish retirement pressure
from page pressure. It keeps the original request in the same bounded
queue and uses the existing publisher to select an eligible retirement.
The request can use that space only after the owner collects the
publication. Metadata pressure alone cannot trigger a retirement.

Four mounted cases populated the full index with the earlier build. A
held retirement did not acknowledge the waiting WRITE. A disjoint read
on the same mount and a read and write on a second Pool completed. An
injected witness error returned `EIO` and recovery kept all 128 rows.
At a witness-only process cut, the old row survived. At the first normal
selector cut, recovery selected the retirement but not the waiting
write. Every reopen returned the exact live and retained bytes.

All 54 equal-content benchmark arms still completed. On the largest
two-client row the early-reply arena reached 39.33 MiB/s at 8.51 ms p95,
against OpenZFS standard at 57.93 MiB/s and 5.13 ms. This qualifies the
bounded drain in the experimental mounted carrier, not parity, power
loss, or a wider workload.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Mounted candidate and tests on `experiment/arena-live-write` | `c9615d1abb1945362b51f0631687ad143c4e5b2a` |
| Four full-row mounted cases on Linux `7.0.0-44-generic` | `b49e5d01fd1af43d5c85ef6ad08728f787bfe18f64760acdc17bf3f7f5d87f88` |
| Equal-content 54-arm rerun | `9944ac8109d97c1e0fee69221736adbe980f7435159560590b4b0db43b7361e1` |

#### Keep both barriers and commit a complete submitted write

A mounted trace covered 10,368 overwrites on 32-, 64-, and 256-grain
members. Both `fdatasync` calls dominated the measured publisher interval
at each capacity. With two clients on the 256-grain default arena, the
publisher median was 2.602 ms. The two barriers took 1.832 ms. Preparing
pages through the first barrier entry took 0.397 ms. Verification and
normal selector writes between barriers took 0.209 ms. The trace runs
from the first positioned read to the last selector read. It excludes
host handoff and completed with exact live and retained bytes on reimport.
The interposer adds overhead; these timings diagnose a phase, not parity.

A previous ready-pair experiment saved only two publications per 384
writes with two clients. Moving ordinary WRITE replies earlier did not
reduce publication work either. Preserve the [two file-backed barriers](#keep-both-barriers-on-the-file-backed-member).
Test whether one application submission can carry two funded grains
through both barriers under one root. This is separate from sharing an
append prepare barrier for [fresh file content](#share-a-prepare-barrier-only-when-the-whole-file-commit-fits).

On Linux `7.0.0-44-generic`, the private probe advertised 256 KiB and
64 pages in its FUSE INIT reply. Aligned `pwrite` and two-vector
`pwritev` each arrived as one 256 KiB FUSE WRITE. With the default
128 KiB limit, each call arrived as two 128 KiB requests at offsets
0 and 131072. The probe still refused the wide request before placement.
Exact live and retained bytes survived reimport. This verifies request
sizing for the tested alignment and kernel, not two-grain durability.

Compare the next candidate against the two 128 KiB fragments of the
same application submission, followed by the same `fsync`. Precharge both
host WRITE grants, two data births and the full page and retirement
budget. Reuse the host WRITE service. Do not select either grain or
reply successfully until both exact placements and the combined inode,
range and retirement edits pass the single publisher. Apply the inode
edit once. Hold the full request through verification and collection;
never claim a partial suffix completed. Do not wait for another request.

The opt-in carrier now selects both grains in one publication. The two
placements consume the existing two WRITE slots for the Pool. The owner
updates the inode once, checks both payload digests, and waits for both
selector barriers. A short second host write prevented selection and
left both credits reusable after terminal collection. A witness-only
process cut recovered both old grains. A first-normal-copy cut recovered
both new grains. Disjoint reads and a second Pool's read and write still
completed while the pair was held. A focused test also kept a retired
birth pinned while the owner reclaimed only a different birth.

In the one-client 256 KiB write-plus-`fsync` loop, the wide arm halved
publications and guest flushes relative to fragmentation in the same
mount binary. At 64 grains it reached 44.23 MiB/s and 6.51 ms p95, versus
28.95 MiB/s and 10.35 ms for the fragmented arm. OpenZFS reached
65.83 MiB/s and 4.55 ms. The 256-grain row also trailed OpenZFS, and the
runs varied more. All 18 runs verified exact bytes on reimport. The
member lengths and contents matched, but usable headroom did not.

A wide request still takes both active placement slots in its Pool. In
both arrival orders, the shared waiting-and-active budget rejected a
second write to a different inode. A separate 256 KiB waiting budget
lets the owner hold that write without funding media placement. The
owner funds the oldest waiting request first and keeps two active
slots, one publisher, and the same host services. In the mounted test,
only the first body reached the member before the held witness. Another
Pool completed a read and write before release. Both writes in the
original Pool then completed and recovered exact bytes.

The baseline returned `EAGAIN` in all six mixed-workload warmups. The
candidate completed all six timed runs without retry. One client wrote
256 KiB to one inode while another wrote 128 KiB to a different inode.
Both called `fsync` after each write. At 256 grains, the candidate
reached 39.03 MiB/s and 11.18 ms overall p95, versus 77.17 MiB/s and
5.64 ms for OpenZFS standard. Member lengths and contents matched;
usable headroom did not. The candidate still consumed two flushes per
write. It removed local admission refusals for this workload, but its
placements did not overlap while one request owned both slots.

Keep the runtime changes off `master`. The waiting budget bounds
retained bytes at the Pool owner. It does not govern host admission.
In mounted tests, a genuine Busy reply on the second post came from
both the per-Pool and the host-wide caps. A separate fault prevented
the second send. In each case the first job drained before the owner
replied with the error. Neither grain became visible. The selected
view and retained bytes survived reimport.

When both jobs reached their workers and the second result was lost,
the owner returned `EIO` and fenced itself. After owner death, import
refused takeover while either worker held the predecessor claim.
Both bodies reached the member. After both workers drained, reimport
found the old view and both destinations free. These are host-service
and process-failure tests, not power-loss tests. The fault harness
uses a libc-routed mount client; the host service is unchanged.

#### Admit one complete request at the host

The split transport can spend device bandwidth on a request that
cannot succeed. Start with one bounded host WRITE packet for an
eligible wide submission. Fund both destination births at the Pool
owner, then send both exact placement descriptions and one sealed
payload under the exact import claim. Validate the entire packet,
payload, and claim before issuing any body I/O. If admission refuses,
no member bytes should change. Once admitted, the worker may write
the bodies in sequence. A failed second transfer can leave the first
on media, but neither can be selected. A lost result still fences the
Pool and retains worker custody until the entire job drains.

Charge two grains of work and buffer space even when one worker runs
the packet. Preserve separate READ and WRITE services, the per-node
and per-Pool limits, and one ordered publisher with both barriers.
A two-worker group grant would retain body-level overlap but could
needlessly wait for two free workers. Compare it only if the one-job
version loses measurable work to serial body placement.

At saturation, require an accepted pair to make progress when one
eligible worker is free and a refused pair to leave both destinations
untouched. Check disjoint READs and an independent Pool WRITE on the
same host services. Cover clean refusal, short second placement, lost
result, owner death with custody held, and exact reimport at both
selector cuts. Compare both the mixed and single-client workload
against the split baseline and OpenZFS; measure handoff, bytes copied,
per-client latency and refusals. Do not equate packet admission order
with fairness under sustained host contention.

The opt-in prototype admits one job with two grain credits. In the
mounted fixture, one eligible worker sufficed while another Pool held
the other worker. With no worker free, both destinations stayed
untouched. Disjoint READs still completed. When the mount owner died
between placements, takeover refused until the job released custody.
Reimport then recovered the old view although both unselected bodies
had reached the member. The selector cuts and failed second placement
also recovered exact bytes.

All 36 comparison runs checked exact live and retained bytes on
reimport. At 256 grains and two clients, the whole job reached
43.60 MiB/s and 10.23 ms p95. Split posts reached 44.21 MiB/s and
10.06 ms. OpenZFS standard reached 81.23 MiB/s and 5.94 ms. The two
TideFS arms both issued two guest flushes per timed write. The
experiment improves saturation behavior without a throughput gain.
Keep it off `master`. A lost whole-job terminal result with the owner
still alive, host fairness, and power loss remain unqualified.

The host trace covered 24 runs and 4,608 wide publications. The split
body writes overlapped in 49 of 2,304 wide publications. At 256 grains
and two clients, the median wide body span was 0.294 ms for split posts
and 0.058 ms for a whole job. The whole job's median from first send to
terminal collection was 0.880 ms. The publisher took 3.092 ms for wide
requests. Across both request sizes, the median of the three run means
for both barriers together was 2.098 ms per publication. Trace overhead
limits these figures to phase attribution. All runs checked exact live
and retained bytes after reimport.

Do not make an accepted wide request depend on a second free worker in
this fixture. The whole job's write calls consumed little of the
measured interval. Retain the one-worker saturation advantage.

#### Count complete writes at an idle publisher

The two-grant owner cannot hold a complete wide and narrow write at
once. An opt-in probe funded a third data birth only for their
combination. It kept the host limits, waiting-byte budget, and both
barriers. The probe counted a pair only after both terminal receipts
were collected and before the idle publisher selected either request.
It neither gathered nor grouped requests. Each write still published
separately. The three-grant budget also raised the threshold for
folding retirement so that placement did not exhaust its row credit.

With separate clients writing 256 KiB and 128 KiB to distinct inodes
and syncing each write, the probe found 22 opportunities out of 2,304
overwrite publications across the 64- and 256-grain capacities. The
control found none. All 12 final arms recovered exact live and retained
bytes on reimport. Combining every observed pair would have removed
0.95% of the recorded overwrite publications before pricing the group
edits. This is a count for these schedules, not a bound for other loads
or a grouped scheduler. Any throughput change in this probe reflects
placement and scheduling, not batching.

Do not add this grouping path for the measured workload. Keep the
current two-barrier carrier as the control for a change in the durable
representation.

#### Compact selected edits into a bounded checkpoint

Test whether compact metadata can reduce work without changing the
acknowledgment floor. Keep the two barriers on the same file-backed
member, one Pool publisher, and separate host READ and WRITE services.
The publisher selects a checkpoint or a delta tip instead of replacing
several search trees for each overwrite. The in-memory maps are a cache
of that one selected history. A checkpoint is a materialization of it,
not a second source of commit authority.

Start with a separate disposable format for at most 256 data grains,
the existing fixed namespace, two inodes, three live mappings, and one
retained view. Support one submitted whole-grain write or an adjacent
two-grain write to one inode. Do not migrate a member or let an old
carrier interpret the new format. Reserve two fixed metadata banks.
Each holds four checkpoint pages and seven one-page deltas. A normal
write prepares the next slot in the selected bank. When that prefix is
full, include the next write in a complete checkpoint in the other
bank. Do not select a separate maintenance commit for that fold.

Each delta binds the format, Pool, member, dataset, generation, epoch,
slot, and exact previous frame reference and digest. Encode the expected
old inode and mapping state, the replacement locators and their digests,
and any already-eligible retirements. The checkpoint binds all four
pages and the exact immutable namespace and retained view. Its dense
physical map carries the exact birth and lifetime of every grain.
Derive the retirement set from this map; do not keep a second durable
retirement index. The old bank remains protected until both normal
selector copies converge and the owner collects the transition. A free
slot, a valid digest on an unselected slot, or a stale same-generation
attempt does not by itself authorize use or replay.

Write the complete delta or checkpoint and the new data destinations.
Write the witness and run the prepare barrier. Verify the prepared
frames and exact submitted payloads against the predecessor and the
reserved destinations, then write both normal copies and run the
selecting barrier. Acknowledge only after exact convergence. Preserve
old selected data, retained births, read pins, and delegated custody
until the appropriate hold clears. In particular, do not fund a new
placement from a retirement staged in the same commit, and do not
reuse an old bank while a prior owner can still issue I/O.

Cold import chooses the authenticated selector before checking the
closure. Replay exactly the named prefix in order. A bad selected
checkpoint page, missing delta, mismatched predecessor, or failed
required data verification refuses access instead of opening the old
checkpoint. With both old normal copies intact, a prepared witness
alone does not select the new view. After acknowledgment, converged
selector copies carry the [cold redo floor](#keep-an-acknowledged-redo-generation-from-rolling-back).
This assumes known exact copies or detected damage, not arbitrary
replay of authentic old media. Retirements can allow a historical
mapping to name an already reused grain. Check that transition against
the authenticated metadata history; verify payloads for the final live
and retained views, not obsolete intermediate payloads. Complete
writable takeover under exclusive custody and advance the epoch with a
checkpoint. Count that extra turn in recovery results.

| Cost | First fixture bound |
| --- | ---: |
| Packed checkpoint content, including 512 bytes for additional fields | 13,272 of 15,872 usable bytes |
| Reserved slots in both banks | 22 pages, 88 KiB |
| Selected mutable metadata on cold reopen | At most 11 pages, 44 KiB |
| Mutable metadata writes per eight-write cycle | 11 pages, 44 KiB |
| Selector writes per eight-write cycle | 24 pages, 96 KiB |
| Barrier calls per eight-write cycle | 16 |

These are format budgets, not observed I/O. The cold bound excludes the
three selector reads, the separately bounded immutable namespace and
retained view, and payload verification. For this fixture the final
live and retained views reference at most six distinct 128 KiB grains.
The write budget excludes payloads, verification reads, takeover, and
selector repair. Measure those costs separately. Keep the baseline's
read-side digest checks; do not use elapsed reopen time if either arm
skips a check required of the other.

The Rocq model checks slot separation, exact predecessor tokens, the
acknowledged generation floor under its copy assumptions, retirement
holds, and page arithmetic. The model does not check the wire format,
actual recovery, or backing-device ordering.

The branch-only encoder and cold reader use the existing selector and
a separate key domain. The test image has no Pool label or mount path.
Nine Linux file-image tests exercised exact live and retained bytes,
all 16 present-or-missing subsets of the next checkpoint's four pages,
wrong predecessor digests, and reuse of a historical data birth. A
bad staged payload fenced the publisher before it wrote either normal
copy. A corrupted selected delta caused refusal; the same damage in an
unselected tail did not prevent access. Removing digest verification
made the wrong-attempt test fail.

A separate Linux process test exercised the real import-record lock
and host WRITE queue with the private format. After accepting one
two-grain job, the worker held custody while the old owner closed its
reply socket and was killed. A new claim returned `MemberIoInFlight`.
The old import record, both checkpoint banks, and the selector copies
remained unchanged. After the worker drained, the new owner selected
an epoch in the other bank. Both bodies had reached their physical
slots, but neither was in the recovered allocation map; the live and
retained bytes were unchanged. Removing the stale-record exclusion in
an isolated control made the takeover test fail.

The ordinary import paths and the ordinary host WRITE worker refused
this stamp. The separate `compact-arena-qa` binaries mount it read-only
through the native Linux FUSE adapter. Both test mounts used one
shared READ service. With one Pool's selected-delta read held inside
a worker, a second read on that mount completed at a cap of two and
returned `EAGAIN` at a cap of one. Another Pool's read completed at
both caps. Removing the host's per-Pool check made the cap-one test
fail. There is no per-mount data executor.

The Linux saturation test held all three READ worker slots across two
separately mounted Pools, each capped at two. A fourth `pread` on the
Pool below its own limit returned `EAGAIN` before entering a worker.
Releasing a read on the other Pool let the retry complete. The test
then reversed the roles. Both member images stayed byte-identical.
Adding a fourth host worker admitted the fourth read and failed the
three-slot test. This checks shared capacity, not scheduling fairness
or throughput. The ordinary service's admission code did not change.

The mounted test recovered exact bytes from a selected delta and
verified that neither image changed during clean reads. Corrupting a
live grain caused `EIO` on read. Cold import refused damaged live data,
retained data, or selected delta metadata. Losing the READ service
after admission fenced the live mount; the next claim recovered exact
bytes. The test launcher supplied `tidefsd <poolname>`; it did not
qualify process supervision or installed binaries.

The private writable mount admits one aligned 128 KiB overwrite per
Pool at a time through the shared WRITE lane. The Pool publisher
replays the bounded prepared metadata and verifies the new body before
writing either selecting copy. It does not reread older payloads on
each overwrite. The mount acknowledges the write only after selection
and collection. In the Linux test, 24 writes with `fsync` crossed three
checkpoint folds and retained the exact seed bytes. With one WRITE held
inside a worker, a disjoint READ on the same mount and a WRITE on a
second Pool completed.

A witness-only process cut reopened the predecessor. A cut after one
normal selector write reopened the successor. Corrupting the staged
body after the worker's success receipt caused `EIO` without changing
either normal copy. Removing the prepared-body check made that case
fail. A missing terminal WRITE reply fenced the live owner; a new
claim recovered the predecessor. These cases do not simulate power
loss.

The writable fixture also sends one aligned 256 KiB FUSE request as
one host WRITE job and one selected edit. It reserves both data births
before submission and verifies both prepared bodies. The Linux runner
checked 24 pair writes across three folds. A pair completed with one
worker free while a narrow write held the other. With a pair held, the
second Pool could write one grain, but a second pair returned `EAGAIN`:
four grains exceeded the host's three-grain budget in that run.

Process cuts at the witness and at one normal copy reopened the exact
old and new pairs, respectively. This held for deltas and for the
checkpoint that includes the eighth write. A short second write and
corruption after the worker's receipt both left the old pair selected.
The corruption test failed when the publisher skipped verification of
the second grain. Losing the pair's terminal reply fenced the live
mount. One Pool still admits only one write at a time; the experiment
does not qualify mixed concurrent writers on the same Pool.

#### Matched single-client write results

Compact increased throughput by 13–33% over immediate-tree TideFS. It
still trailed same-size OpenZFS by 10–22%. Keep the compact runtime on
the experiment branch.

Each cell is the median of three rotated release-build runs. Each run
used 32 warmups and 192 timed `pwrite` and `fsync` pairs, including 24
compact folds. Each arm started with the same files and retained view on
an equal-length, preallocated file member on the same disposable ext4
disk. Both TideFS arms used direct FUSE writes and the same host worker
limits. OpenZFS used `sync=standard`, 128 KiB records, BLAKE3, and no
compression or deduplication. Reopen checked byte-for-byte live and
retained contents in every arm.

| Data capacity (grains) | Request (KiB) | Immediate tree | Compact | OpenZFS, same-size member | OpenZFS, filled to match headroom |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 64 | 128 | 30.86 / 5.04 | 35.50 / 3.92 | 39.60 / 3.60 | 14.20 / 10.55 |
| 64 | 256 | 49.39 / 5.60 | 55.63 / 4.99 | 71.41 / 4.01 | 28.74 / 9.92 |
| 256 | 128 | 27.78 / 5.44 | 36.85 / 3.72 | 40.94 / 3.77 | 43.18 / 3.41 |
| 256 | 256 | 44.98 / 6.53 | 57.23 / 5.00 | 71.87 / 4.10 | 73.80 / 3.96 |

Performance cells show MiB/s and p95 write-plus-sync latency in ms.
The filled OpenZFS control added verified incompressible data outside
the retained snapshot. At 64 grains it sustained 574 device flushes
per run, compared with 192 for its same-size control. At 256 grains
both OpenZFS controls sustained 192. These are different operating
points, not interchangeable baselines. Both TideFS controls sustained
384 device flushes per run. Fresh import and live reads took 17–18 ms
for both TideFS paths and 96–105 ms for OpenZFS. These times include
mount or import overhead and do not measure uncached media latency.

Separate publisher traces recorded 264 staged metadata pages for
compact and 1,344–1,359 for immediate tree, excluding the selector
copies. Compact used 1,632 metadata reads in the publisher per run,
including replay, versus 3,264–4,195 for immediate tree. These are
publisher calls, not physical device reads. Both paths verified one
new body per grain submitted. Compact's measured fold-turn p95 was
3.68–5.13 ms, compared with 3.71–4.94 ms on its delta turns.

#### Ordered same-Pool overlap

The private `--write-overlap` mode admits two disjoint write flights,
with at most three grains in flight for this fixture. It reserves each
publication's sequence after its body sequences and before admitting
the next flight. The second body can complete while the first worker
or the publisher is held. Only the ready head can select. The Linux
process cuts recovered neither write, just the first, or both,
according to which normal selector had moved. Losing the first
terminal reply fenced the mount without selecting the staged second
body. A one-flight control failed to stage that second body.

Each mixed arm ran three times. One writer overwrote 256 KiB in
`alpha`; the other overwrote 128 KiB in `beta`. Each performed 192
timed writes with explicit `fsync`. Both TideFS arms selected 384
updates and recorded 768 device flushes per timed run.

| Data capacity (grains) | Immediate tree | Compact with overlap | OpenZFS, same-size member | OpenZFS, filled to match headroom |
| ---: | ---: | ---: | ---: | ---: |
| 64 | 29.40 / 15.56 | 48.89 / 10.46 | 54.53 / 17.00 | 23.00 / 27.24 |
| 256 | 28.36 / 16.18 | 50.16 / 9.58 | 54.36 / 9.84 | 58.90 / 16.50 |

Cells show MiB/s and p95 write-plus-sync latency in ms. The mixed
comparison includes both the format change and the scheduling change.
It does not isolate a speedup from overlap alone. Single-client
comparisons with the same compact binary varied across repeats. One
repeat at 64 grains lost 9% throughput on 128 KiB writes with overlap
enabled. Leave `--write` at one flight. Keep both modes experimental.

#### Mixed write phase timing

The existing two barriers accounted for 39% of summed request time
from FUSE submission to owner collection. Summed request time counts
overlap between jobs; it is not host wall time. The shared WRITE
interval includes local preparation and receipt collection as well as
worker execution. It does not isolate a worker syscall.

| Interval | 64 grains | 256 grains |
| --- | ---: | ---: |
| Submit to body receipt | 1.17 / 1.54 | 1.14 / 1.54 |
| Ready to publication turn | 1.50 / 2.34 | 1.48 / 2.36 |
| Build and dispatch publication | 0.07 / 0.11 | 0.07 / 0.11 |
| Stage metadata | 0.07 / 0.11 | 0.07 / 0.11 |
| Witness barrier | 0.74 / 1.58 | 0.76 / 1.67 |
| Verify closure and write normal copies | 0.38 / 0.59 | 0.38 / 0.58 |
| Normal barrier | 0.93 / 1.30 | 0.93 / 1.30 |
| Converge selectors and collect | 0.11 / 0.14 | 0.11 / 0.14 |
| Submit to collection | 4.79 / 5.63 | 4.85 / 5.60 |

Cells show median and p95 in ms, each taken across three per-run
statistics. Each traced run matched 384 owner and publisher records by
generation, including 48 folds. Both traced and untraced arms retained
768 device flushes and passed the exact reopen check. Tracing changed
median throughput by less than 3% in this comparison. Do not compare
its absolute rates with the earlier OpenZFS runs.

At the point where the owner issued each ready head, the next
consecutive job was ready just once across six traced runs. Grouping
that requires both jobs to be ready at this decision would have saved
at most two flushes in those runs. That observation does not predict
the queue under a different protocol. Do not add a gathering delay to
this path on the strength of the barrier timing. Keep the two barriers
and the singleton control. Any new publication contract needs an
explicit replay rule, exact failure tests, and an equal-contract
comparison. Withholding a raw frame header does not supply that rule;
the [raw append replay control](../../validation/performance/hosted-singleton/RAW-HEADER-LAST.md)
showed that a refill can move discovery into staged bytes. These runs
do not qualify power-loss behavior or a product runtime.

#### Gate an inline intent window on exact cold authority

Keep the two-barrier compact path as the control. The mounted fault
oracle injects `EIO` at each `fdatasync`. At the witness wait, both
normal copies still name the predecessor. At the normal wait, both
copies name the successor in the kernel's view. In both cases the live
owner fences and the write reports `EIO`. The normal-error case does
not promise that the successor reached stable media. When one normal
copy names a damaged successor, read-only and writable import both
refuse instead of opening the intact predecessor. A saved authenticated
witness two generations behind the winner also causes refusal; a
witness for the exact immediate predecessor leaves the winner intact.

The next candidate is an experiment under the existing
[dataset intent contract](transaction-writeback.md#reserve-a-persistent-intent-log-per-dataset),
not a shorter checkpoint. Start with one dataset and one allocated
128 KiB overwrite at a time on a disposable singleton. Give a private,
incompatible format two banks outside the body allocator. Each bank
holds two positions with two complete images per position. Limit each
image to one 4 KiB header and one 128 KiB body; this reserves 1,056 KiB
across both banks. Admit no namespace, topology, or policy edits while
the window owns outstanding work.

1. Under exact import custody, a selected checkpoint binds the open
   bank to the Pool, member, Dataset incarnation, predecessor root,
   epoch and initial operation sequence. It points to fixed positions.
   Initialize both copies of each position with authenticated empty
   records for that binding before selecting the checkpoint. Do not
   infer a position from the bytes found at a replay frontier.
2. The same Pool owner issues each operation in sequence through the
   shared WRITE service. Each image includes the payload, range, exact
   operand and inode versions, predecessor record digest and operation
   birth. The prepared copies are not references to pending body writes.
   Acknowledge only after the wait succeeds and exact readback verifies
   both complete images. Fence on any uncertain terminal result.
3. Import checks only the positions authorized by the selected
   checkpoint, in order. Only two exact empty records can end an
   optional tail. One complete image can supply the candidate after
   a localized erasure; invalid bytes alone cannot authorize an older
   view. Refuse conflicts, wrong incarnations, gaps and unresolved read
   errors. Verify the complete chain and live and retained dependencies
   before exposing a view. Read-only import makes no repairs.
4. Stop admission before the window fills past two operations. The
   existing publisher folds the whole verified prefix, records exact
   coverage, and selects the next bank with both current barriers.
   Fund fold and recovery space before admitting the first intent.
   Reuse old positions only after selection converges and the owner
   collects it, all repair work has resolved, and providers have drained.
   Test a second interruption during fold before testing slot reuse.

The branch model distinguishes corrupt bytes from a valid old empty
record. Under exact-or-erased copies, two corrupt copies must refuse
instead of ending replay. If an admitted fault can restore both exact
empty records for the current binding, recovery sees the same state
as an unused position. Such a failure policy needs independent durable
evidence that the position was required. Two offsets on one member do
not provide it. Do not weaken the production failure policy to fit the
experiment.

A full two-operation window spends two intent waits and two fold
waits. It saves no waits over the two-barrier control through drain,
even if initialization adds none. It also writes duplicate payloads and
later writes canonical data. Use this geometry to qualify recovery,
not to claim a sustained speedup. Test each acknowledged prefix after
body tears, stale authentic images, failure of either fold wait,
process loss before delivery, and two successive cuts during fold.
Require exact live and retained bytes or refusal, and prove that the
predecessor cannot reappear after an acknowledgement. Only after that
compare a larger bounded window against equal-contract OpenZFS. Count
arming, duplicate body traffic, all fold waits, close and reopen.

**The first cold recovery slice passed on disposable Linux.** The
private fixture gives the inline window its own member stamp and
selector key. Its selected descriptor binds the exact compact base
and fixed bank positions before any slot is read. In the file-image
tests, two overwrites of one grain replayed in order and preserved the
retained view. A single exact record supplied a candidate; a gap,
conflicting copies, stale authenticated empties, and a damaged selected
descriptor all refused without returning bytes. An unselected bank
conferred no authority. Treating damaged copies as empty made the
half-armed-window test fail.

The private CLI reopened an empty armed window from disposable ext4
media and returned exact live and retained bytes without changing the
image. Both existing compact mount modes refused its stamp. These
checks do not qualify a mounted inline writer, stable receipt, fold,
reuse, or power loss. Keep the prototype off `master` and both waits
in the existing publisher.

**The offline submitter passed the receipt fault matrix.** It accepts
only the next position after an exact pair for every preceding record.
It writes both complete images, waits for `fdatasync`, then compares
both readbacks byte for byte before reporting success. It refuses to
reuse an occupied position or append behind a partial pair. Concurrent
submit and cold open both refused while the interrupted writer still
held the import claim.

On disposable ext4, none of eleven injected failures or process cuts
returned a success receipt. Reopen kept the predecessor if the first
copy was untouched. A torn first copy beside an authenticated empty
mate forced refusal. Once an exact copy was visible, reopen returned
the exact successor and preserved retained data, even if the caller
received no receipt. Recovery did not repair the copies or move the
selectors. Ignoring the second readback mismatch made the test fail.
These are kernel-visible process-cut and injected-error results; they
do not establish what survives a power cut or permit a mounted reply.

**The offline fold kept the same view across selection.** The fixture
requires both intent pairs before folding. It reserves three canonical
grains and the alternate checkpoint bank before staging. The selected
fold descriptor binds the old authority tag, the two-operation prefix
and its terminal digest to the new checkpoint. The old bank remains
untouched. Cold open replays the inline records while the old selector
wins, and opens the canonical checkpoint with zero inline replays once
the fold wins. It refuses a damaged canonical successor even if the old
prefix is intact.

On disposable ext4, six cases cut or failed fold publication. The
repeat-cut case reopened from the old prefix after the witness wait,
then reopened from the canonical checkpoint after one normal copy
moved on retry. Every readable view preserved exact live and retained
bytes. After a normal wait failed, the converged copies did not prove
stability: retry owed a fresh sync and readback. Removing that sync made
the fault test report a false success. The fixture still has no mounted
inline writer, bank retirement, reuse, or power-loss qualification.

**Keep the two-position inline window offline.** Three runs on
pinned ext4 produced the same member I/O counts. Each run overwrote
the same 128 KiB grain twice. The recorder counted complete positioned
reads and writes and successful sync calls on the member, excluding
lock files and process overhead. These are member API counts, not
physical device traffic or latency.

| Stage | Read (KiB) | Write (KiB) | Sync calls |
| --- | ---: | ---: | ---: |
| Seed the base | 0 | 424 | 2 |
| Arm the empty window | 1,432 | 544 | 2 |
| Submit the first overwrite | 1,612 | 264 | 1 |
| Submit the second overwrite | 1,612 | 264 | 1 |
| Fold to the canonical checkpoint | 2,216 | 416 | 2 |
| Retry the converged fold | 1,660 | 0 | 1 |
| Reopen the selected checkpoint | 820 | 0 | 0 |

From an armed window through a successful fold, the two overwrites
issued 5,440 KiB of reads, 944 KiB of writes, and four sync calls. This
excludes retry and reopen. Starting from the base adds the arming work
for 1,488 KiB of writes and six calls. Both intent receipts read the
whole four-copy window before storing and reading back their pair.
The fold writes three canonical grains, although this workload changes
one grain. A warm owner might avoid some base and window reads; it
would not remove the two intent copies or the canonical fold.

A larger window only has a call-count advantage if arming can share
the fold waits and additional verification stays bounded. With
separate two-call arming, more than four intents per window are needed
just to reduce calls. No rollover contract or matched result supports
that change yet. Keep the offline path as a recovery control.

#### Compare exact page readback with repeated metadata replay

The mounted experiment keeps the exact pages from the selected
checkpoint and each checked edit. The publisher reads the same closure
from the member after the witness wait and compares every page against
those bytes. It still verifies newly placed bodies before either normal
copy advances. Cold import uses the original authenticated replay.

Five mounted cases damaged a new delta, prior delta, checkpoint page,
retained page, or new fold leaf after staging. Each returned `EIO`
without moving either normal copy. Omitting the retained-page check
made that case report success with damaged metadata. Readback keeps
both sync barriers and does not change host READ or WRITE admission.

| Mixed workload | 64 grains | 256 grains |
| --- | ---: | ---: |
| Median verify-and-select, replay / readback (ms) | 0.384 / 0.305 | 0.374 / 0.308 |
| Untraced throughput, replay / readback (MiB/s) | 70.59 / 73.77 | 73.52 / 75.13 |
| Separate matched batch, compact / same-size OpenZFS (MiB/s) | 74.95 / 84.47 | 75.89 / 81.10 |

Each comparison used three repetitions per arm. The verification
comparison used the same binary and kept 384 publications and 768
counted flushes per timed arm. Most of the local verification saving
came from delta turns. The 256-grain fold median went the other way
(0.261 to 0.313 ms). The matched batch still missed same-size OpenZFS
throughput. The filled OpenZFS control varied by capacity, so do not
substitute it for the same-size comparison. Keep this runtime on the
experiment branch. These process cuts and injected faults do not qualify
power-loss durability.

**A single bank read retained exact verification but did not earn promotion.**
The experiment replaces the per-page reads with one exact read of the
selected checkpoint and delta prefix. The publisher compares each 4 KiB
frame with the same prepared bytes as the control. It still reads the
retained view separately and verifies each newly placed body after the
witness wait. Neither barrier nor cold recovery changes. The bank read
needs up to 44 KiB of scratch instead of a single page.

[CompactBankReadback.v](../../proofs/local-root/CompactBankReadback.v)
checks the equivalence of complete page coverage, including refusal of
short data, changed pages and a different retained view. It assumes the
read addresses the authorized member and range. The mounted fault tests
checked new and prior deltas, checkpoint pages, retained metadata and
fold leaves, as well as both sync errors and process cuts. All 21 cases
passed on disposable Linux.

Two rotated batches supplied 36 complete samples. Each arm ran 384
writes with a sync after each write. Both compact arms used application
`O_DIRECT`; OpenZFS used `sync=standard` and ordinary opens. Both
compact arms kept 384 publications and counted about 768 guest flushes.
The test matched backing and member length, not usable occupancy.

| Batch | Grains | Compact per-page MiB/s | Compact bank MiB/s | OpenZFS MiB/s |
| ---: | ---: | ---: | ---: | ---: |
| 1 | 64 | 23.06 | 21.47 | 19.07 |
| 1 | 256 | 15.20 | 18.94 | 16.45 |
| 2 | 64 | 15.89 | 23.18 | 16.95 |
| 2 | 256 | 19.12 | 21.44 | 21.81 |

Against the per-page control, individual paired throughput differences
ranged from −35% to +57% at 64 grains and from −9% to +99% at 256.
The bank path did not remove a wait or reduce member writes. The timing
spread does not justify spending more scratch or promoting the runtime.
Do not infer parity from the OpenZFS positions in individual batches.

| Bank readback evidence | Revision or SHA-256 |
| --- | --- |
| Runtime and matched fixture on `experiment/compact-bank-readback` | `db7ced294794739931f5e7f4e14762006b9de657` |
| Rocq compile and kernel check | `007d093a78180af79ac7a49436df1576b2c1b9e1f16d2e35125342b866b9be79` |
| Mounted fault and recovery cases | `0c196f599481f074e5027d61d535b6f3d93978f169263b0ed8c65d19edd9acc9` |
| First complete comparison | `27b27df06a288fc4ee83a6126522429eca21bdfb19570e9b0c007a402951145e` |
| Repeat complete comparison | `f23e0ec02ed781589291b58d204c37967bcdcd6ea6eedc72a86ab5511c4bb25b` |

**One fold validation did not show a repeatable saving.** The combined
edit and encoder produced byte-identical checkpoints. It still checks
the predecessor and the edited state. Skipping the predecessor check
made the oracle accept an invalid future death that the edit then
covered. The mounted fault tests still refused damaged prepared pages
and bodies before selection.

| Fold build and dispatch median | 64 grains | 256 grains |
| --- | ---: | ---: |
| Recheck edited state before encoding | 119.7 µs | 115.2 µs |
| Encode the checked edit result | 115.9 µs | 117.2 µs |

Each arm ran three times in the mixed workload with 48 folds, 384
publications and 768 counted flushes per timed arm. Non-fold intervals
also varied. The fold result does not justify a throughput claim or
another matched OpenZFS run. Keep both-barrier exact readback as the
control, and measure worker-to-owner body turnaround next.

#### Separate the shared WRITE handoff from worker execution

Three runs per capacity on disposable Linux joined owner and host
records by Pool, member, authenticated peer, serial, birth, and grain.
Each measured run joined 384 writes, half single-grain and half
pairs. A held pair spanned the worker gate while another Pool's narrow
write completed. A pair rejected for lack of credit had no worker
interval. Fresh readback, publication counts and both barriers stayed
unchanged.

| WRITE interval, median (µs) | 64 grains | 256 grains |
| --- | ---: | ---: |
| Reserve and hash on the owner | 181 | 184 |
| Take custody and prepare the sealed buffer | 211 | 205 |
| Start socket submission to broker receive | 134 | 129 |
| Broker receive and admission | 216 | 223 |
| Worker queue | 67 | 68 |
| Worker execution | 346 | 344 |
| Worker finish to broker response | 120 | 120 |
| Broker response to owner receipt | 62 | 61 |
| Owner submission to receipt | 1,348 | 1,340 |

Worker execution includes reopening and checking the member, copying
and hashing the sealed input, and placing the body. The socket and
response intervals include scheduling. The table shows medians of
individual intervals, which need not add to the total median.

At 64 and 256 grains the full trace recorded 64.60 and 65.73 MiB/s.
Untraced arms in the same batch recorded 64.62 and 63.42 MiB/s. Use
these controls to bound observation effects, not as evidence of a
speedup. This batch did not include OpenZFS. The small queue interval
does not justify adding workers for this workload. Measure the exact
ownership and buffer costs within admission and preparation before
changing transport, or test a change that preserves the existing
identity, custody and failure rules.

**One scratch read per pair did not establish a throughput gain.**
The opt-in worker reserved one extra 128 KiB scratch grain per WRITE
worker. A pair could then read its sealed input in one call instead of
allocating a second buffer and reading it separately. The worker
still checked both destinations and digests before its first member
write. Removing the second digest check made the oracle fail. The
mounted suite also recovered exact old bytes after a short second
placement and subsequent `EIO`.

| Pair worker median, two reads / one read (µs) | 64 grains | 256 grains |
| --- | ---: | ---: |
| First traced batch | 474 / 488 | 590 / 575 |
| Repeat traced batch | 574 / 543 | 546 / 535 |

Each arm ran three times per batch and capacity. The 256-grain worker
interval fell by 12–15 µs, but the 64-grain result changed direction.
Untraced throughput also moved in opposite directions by capacity.
Guest throughput varied across repetitions, so these runs cannot
attribute a throughput change to the scratch read. Keep it opt-in on
the experiment branch. Broker authentication, admission and both
publication barriers did not change. There was no new OpenZFS run.

#### Measure the cost of fresh broker authentication

The broker's own scope refresh took about half the median admission
interval. The trace splits admission without caching process identity
or changing when the broker acquires custody.

| Admission interval, median (µs) | 64 grains | 256 grains |
| --- | ---: | ---: |
| Receive and decode request | 9.7 | 9.2 |
| Open, inspect and lock exact record | 21.4 | 20.7 |
| Read and decode owner record | 9.3 | 9.1 |
| Refresh broker boot and PID/time namespace scope | 78.7 | 75.6 |
| Check owner process start | 25.7 | 25.6 |
| Check credits and charge a slot | 1.4 | 1.4 |
| Total admission | 156.2 | 152.7 |

Each arm ran three times per capacity in the same binary. Each timed
arm published 384 writes and counted 768 backing flushes. Tracing the
admission steps moved median throughput by less than 1% at either
capacity relative to the WRITE trace without those steps. The suite
also changed the recorded start after a successful mounted write,
without replacing the inode or changing the peer PID. The broker
refused the next write, and cold reopen recovered the prior bytes.

Keep the fresh scope and owner checks. The measured scope refresh is
less than 0.08 ms per write on this guest, even before accounting for
overlap. Do not trade custody guarantees for that bound. Return to the
publication and data path. Before changing authority or barriers,
measure how much time a candidate can save against a fresh, same-batch
OpenZFS control and test exact recovery at the affected cuts.

#### Gate the next publication change on a complete comparison

On December 14, 2026, the rerun ended before it produced an OpenZFS
sample. The 64-grain OpenZFS file-vdev pool suspended with `ENOSPC`
in its I/O events. Both clients remained blocked in the kernel after
the harness timed out. The 256-grain run did not start. The guest ext4
filesystem still reported about 11 GiB free, while its thin-provisioned
backing storage reported 98.86% used at the first check. The evidence
does not identify which layer returned `ENOSPC`. The disposable guest
rebooted, came up without an imported pool, and was shut down. Exclude
both completed TideFS rows from comparative performance claims.

Require verified headroom in both the guest and its backing storage
before rerunning. Use fresh scratch and require all three repetitions,
exact live and retained reopen, and complete flush counts before scoring
a change. Keep the two-barrier publisher as the control. The earlier
complete same-member-length batch implies a gap of about 0.28 and
0.16 ms per completed write at 64 and 256 grains, respectively. These
figures divide elapsed time by write count; neither is a per-request
latency target or a result from the interrupted run.

One candidate is to start writeback of the staged body while the job
waits for publication. Test it as a scheduling hint, not a durability
primitive: neither publisher barrier moves; a writeback result never
authorizes selection or releases custody. Use the existing compact
phase trace and a block trace to check that this moves actual work
ahead of the witness wait. Drop the candidate if it adds a wait or
merely shifts time from the publisher to the worker. Check exact
cold cuts and cross-Pool progress before claiming any gain.

**The mounted writeback trial preserves the tested reply boundary.**
The opt-in compact WRITE worker hints at the exact body ranges after all
placements in the job succeed. Adjacent grains share one hint. The
publisher still checks the staged closure and performs both syncs.
A cut before the witness recovered the old bytes after the hint. An
injected hint error left the caller waiting for the normal-selector
sync; after acknowledgment, reopening recovered the replacement. A short
second placement issued no hint, and damage after a completed worker
receipt still prevented selection. The mounted Linux suite passed 40
checks using memory-backed members. That run does not show that the hint
moves disk I/O or improves throughput. Keep it opt-in until the block
trace and matched comparison can run on qualified backing storage.

#### Leave advisory writeback disabled after the disk-backed trial

The hint moved the I/O but made the timed workload slower. In three
mounted cuts with the hint, the guest issued all 256 KiB of staged body
writes before the witness write. In three controls, it issued none before
that point. The guest issued two flushes in every cut, both after the
cut point. That trace records block issue, not persistence. Each cut
completed and reopened the live pair and the original retained bytes.

The untraced comparison used two clients and matched member lengths on
dedicated guest ext4 over a Proxmox ZFS zvol. Each size and arm ran three
times in rotated order, with 384 timed writes per run. All 18 runs passed
exact live and retained reopen. The earlier failed OpenZFS batch remains
excluded. As in the earlier complete batch, the comparison measures the
explicit sync loop, not an ordinary WRITE reply on both systems.

| Body arena size in grains | Compact control (MiB/s) | Compact with hint (MiB/s) | OpenZFS standard (MiB/s) |
| --- | ---: | ---: | ---: |
| 64 | 18.75 | 12.78 | 15.17 |
| 256 | 21.33 | 17.14 | 13.02 |

Across the instrumented runs, the median worker interval rose from
0.429 to 0.534 ms at 64 grains and from 0.509 to 0.536 ms at 256.
The 256-grain witness interval fell in the traced runs, but the
untraced batch did not reproduce a throughput gain. Both TideFS arms
kept both publisher barriers. Guest disk counters recorded 768 or 769
flushes per timed run; those counters include the rest of the device.
No physical power cut was tested.

The unhinted prototype led OpenZFS on this backing, whereas OpenZFS led
in the earlier complete batch. This does not qualify either backing as
a general performance win. Keep the hint off by default and the runtime
off `master`. Use the unhinted two-barrier control for the next design
trial. A different authority representation needs its own recovery
proof and matched comparison; earlier block issue alone is not enough.

#### Test one checkpoint for two ready writes

Share two barriers across a ready pair rather than removing either
barrier from a single write. Keep the unhinted singleton path as the
control. This trial applies to two distinct inodes in one compact Pool,
with at most two admitted writes and three staged grains. Both writes use
the existing host WRITE service. They keep separate placement receipts
and one lifetime-bound reservation per request. There is no new queue or
waiting period to gather a pair. A ready head can publish alone; a ready
tail cannot pass it.

The publisher takes an exact contiguous prefix of the admitted queue.
The group writes a complete checkpoint in the other bank and advances
one generation. Both edits use that generation, but each must fit its
own reserved birth interval. The root sequence is the last reservation's
ceiling. Both edits see the same verified predecessor. Neither may write
a destination reclaimed by the group. The checkpoint uses the existing
wire format; it contains the resulting mappings and allocation rows, not
an independently selectable intermediate edit. No new replay scan is
needed. The old bank remains protected until selection and collection.

Keep the witness wait, fresh verification of both bodies and the whole
checkpoint closure, the normal-copy wait, and exact selector convergence.
With both old normal copies, recovery uses the predecessor. An authentic
successor normal names the whole group; recovery refuses damage in its
closure instead of retrying the predecessor. Both replies and their
attached syncs wait for the owner to collect the exact group. A lost or
uncertain result fences the mount. It does not release the group's
custody for reuse.

For one 256 KiB and one 128 KiB write, the group writes 412 KiB at the
member interface: 384 KiB of bodies, four 4 KiB checkpoint pages and
three 4 KiB selector copies. Two separate turns write at least 416 KiB
and use four waits. The group uses two waits and does not copy either
body into a log or add a bank. At the live readback boundary, check all
three new body grains with the same one-grain scratch buffer and check
five metadata pages including the retained view. These are counts at
the file interface, not device traffic or measured time.

Rocq checked ten closed results for abstract admission, cuts and
collection. The model assumes selector ordering and readable old or
exact-new normal copies. The mounted Linux fixture passed 12 group cases,
including a held tail, both barrier errors, damaged selected data and
checkpoint reuse. At the first normal copy, the grouped arm recovered
both writes; the separate arm recovered only the head. These were
process cuts on disposable file-backed media, not power-loss tests.

##### Ready pairs were too rare to improve the workload

All 72 unforced samples completed with exact live and retained readback.
The compact arms also preserved each full selector frame across reopen.
On the same dedicated ext4 scratch device, each arm ran 384 timed writes
across two clients. The clients wrote 256 KiB and 128 KiB respectively.
`sync` issued an `fsync` after each write. `burst-sync` issued one after
every eight writes per client and timed the final closes. The runner
rotated the three arms over three rounds per workload and member size.

In `group-matched`, TideFS used application `O_DIRECT` and OpenZFS used
ordinary opens. In `group-direct`, all arms requested `O_DIRECT`, and
each OpenZFS sample accounted for all 75,497,472 timed bytes in its
per-Pool direct-write counter. This checks logical WRITE routing, not
identical caching or device durability.

| Mode | Grains | Workload | Separate MiB/s | Grouped MiB/s | OpenZFS MiB/s | Median ready pairs |
| --- | ---: | --- | ---: | ---: | ---: | ---: |
| `group-matched` | 64 | `sync` | 65.47 | 62.82 | 82.79 | 0 |
| `group-matched` | 64 | `burst-sync` | 56.89 | 61.16 | 363.57 | 1 |
| `group-matched` | 256 | `sync` | 64.73 | 64.14 | 74.65 | 2 |
| `group-matched` | 256 | `burst-sync` | 63.29 | 64.44 | 509.66 | 0 |
| `group-direct` | 64 | `sync` | 70.49 | 71.18 | 46.47 | 1 |
| `group-direct` | 64 | `burst-sync` | 63.56 | 63.63 | 49.24 | 2 |
| `group-direct` | 256 | `sync` | 64.49 | 64.93 | 51.37 | 1 |
| `group-direct` | 256 | `burst-sync` | 65.90 | 63.38 | 67.73 | 2 |

The grouped arm found at most six pairs in any sample. Median flushes
fell from 768 to no less than 764. Grouping did not improve throughput
consistently against the separate TideFS arm. The buffered OpenZFS burst
was faster at both sizes. All-direct results favored compact in three
of four comparisons against OpenZFS, but apply only to this backing.
Keep the runtime off `master`. Do not add a wait to gather pairs. The
next prototype needs to reduce singleton WRITE work or prove a cheaper
recoverable representation before acknowledgement. Keep the existing
`fsync` contract.

The separate startup-grant trial passed 14 mounted scenarios across two
Pools. It checked listener saturation, queued import custody, successful
publication after broker and owner death, and refusal after damage to a
staged grain. That trial does not measure throughput or qualify ordinary
mount routing.

| Run detail | Pin |
| --- | --- |
| Compact runtime parent | `0317a09b6e588cf5d035a0678bcc53a3a5fb194b` |
| Runtime and validation harness used | `be519b616130433fabe06551985184b2ffef8d78` |
| Linux and OpenZFS | Linux `7.0.0-44-generic`, OpenZFS module `2.4.1-1ubuntu5.1`, userspace `2.2.2-0ubuntu9.5` |
| Build and backing | Rust 1.88 x86-64 Linux release for timing; six guest CPUs; one dedicated ext4 file-member device |
| Mounted correctness log SHA-256 | `eddaedebbc2a46c2641a4bfebf012c23d201c3c50fe38263e37a4d21632292d4` |
| Complete comparison log SHA-256 | `46b4797033a9274917d7cec3785a354b697a80100cc391bdf7e1478ebbdf5b7a` |


#### Bound close waiters on one compact write

The private compact mount retained one sync reply per in-flight write.
A second valid same-file close returned `EAGAIN` while the first waited
for the publisher. Give the admitted write eight fixed reply slots. The
mount checks each handle before retaining its reply and refuses a ninth
waiter. It sends the retained replies when it collects that exact write's
publication or reports its failure. It does not submit additional body
writes, publish another selector, or change either barrier.

The Linux test held the publisher at the first witness barrier. Eight
separate closes reached FUSE `FLUSH` on the same inode and waited. The
ninth returned `EAGAIN`. On the same mount, an unrelated inode's read,
`fsync`, and close completed while the publisher was held. Releasing the
barrier completed the pending write and all eight closes; read-only
reopen selected the exact new pair. Failing the barrier returned `EIO`
to the writer and all eight closes. Killing the owner at the same cut
produced no success reply. Both cuts recovered the exact old pair and
unrelated file. The existing twelve grouped-publication cases passed.

The test uses `close` to reach the held same-inode path: the attempted
same-inode `fsync` did not reach FUSE before the outstanding write
settled. It does not qualify concurrent same-inode `fsync`, power loss,
or matched performance. Keep the implementation on the experiment
branch; ordinary append-based FUSE remains unchanged.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Runtime and `CompactSyncWaiters.v` | `c79ef472fcfea1fd780a12b02d102a5ca3f1e115` |
| Mounted Linux oracle, `experiment/compact-sync-waiters` | `6ebcaa5ef1526552c55df730f5de0a4d6f60606d` |
| Mounted results | `01b882f853addea4db95228184a003c47f2c34716ab7c32e51d3a987120ebe20` |
| Rocq compile and kernel check (five closed results) | `aab0836bb2e8bf6250b3a58fd91dda11c72113124edc4332fcce0db27355b7a1` |

#### Fund two buffered overwrites before replying

The one-range replacement experiment checked that a grain was free. A
second accepted inode needs its own charge or it can consume that room.
The two-inode prototype uses the existing prepaid host WRITE grant and
one compact owner. Before replying, the owner charges both parked edits
and all posted births against the selected free grains and the grant.
The fixed metadata banks already fund the selecting records. A parked
edit can replace only the same range. Direct and synchronous writes
cannot spend a parked edit's space. The first covering `fsync` or close
posts that inode's immutable bytes through the shared WRITE service.
The exact publisher result releases its charge; the other file keeps
its charge. No selector, barrier, recovery authority, or worker pool
changes. Untouched clean ranges still use the host READ service.

The Linux cut test accepted a 256 KiB `alpha` and a 128 KiB `beta`,
then replaced `beta` before either was selected. The live reads returned
the exact accepted bytes. A different shape and a competing synchronous
write returned `EAGAIN` without changing the prior value. With `alpha`'s
publisher held before the witness write, a read of dirty `beta` and a
peer Pool's real WRITE, `fsync` and close completed. Killing the owner
before posting or at the held publisher recovered both old files.
Injected `EIO` failed covering operations and recovered both old files.
After only `alpha` synced, an owner kill recovered new `alpha` and old
`beta`. Covering both recovered both new values on read-only reopen.
All 24 grouped and prepaid regression cases passed. These are process
cuts, not a physical power-loss qualification.

**One grain left.** Three mounted overwrites on an eight-grain member
left one free grain in the selected allocator. `beta` accepted a
one-grain write. An otherwise valid one-grain `alpha` write returned
`ENOSPC` while `beta` was parked and again after the worker had written
the last grain, before the publisher wrote its witness. The rejected
write changed neither live bytes nor selectors. A process kill at the
parked cut recovered the prior files. Releasing the publisher in a
separate run let `beta` complete `fsync` and close. Cold read-only
reopen recovered the new `beta` and unchanged `alpha`; selection had
returned one grain to the allocator and the three retained grains were
unchanged. This checks pressure in the compact layout, where selecting
metadata already has fixed space.

Three rotated untraced rounds per size used identical 256/128 KiB
application writes and 16 pairs of `fsync` calls, one pair every eight
overwrite rounds. Count through close and unmount, or explicit Pool sync
and export on OpenZFS. Cold reopen verified both current files. The
compact control used the same executable with buffering disabled and
the same geometry and grant. Both compact arms ended with the same live,
free and retired grain counts. The experiment removed placement and
selection of intermediate values rather than just replying sooner.

| Compact grains | Settled median, control | Settled median, funded | Settled median, OpenZFS | Publications, control → funded |
| --- | ---: | ---: | ---: | ---: |
| 32 | 5.453 s | 2.043 s | 9.253 s | 256 → 32 |
| 256 | 5.216 s | 1.477 s | 15.214 s | 256 → 32 |

Covering sync took longer: the funded per-run p95 ranged from 65 to
381 ms, versus 2 to 61 ms for the already-durable compact control. The
OpenZFS reference used a 64 MiB direct-file member with 128 KiB records,
`sync=standard`, BLAKE3, and no compression or dedup. It had about 23 MiB
of dataset space available, versus roughly 4 or 32 MiB of compact free
grains. It had the same logical live content and a checked retained
snapshot, but different physical headroom and cache paths. This is a
workload comparison, not OpenZFS parity, a near-full refill result, or
an improvement to ordinary TideFS. An application that syncs every edit
cannot discard these intermediate writes. Carry the accounting into the
ordinary funded-turn design only after it includes all mapped placement,
reclaim and recovery work.

**Sync after each write.** The same two compact arms ran the same bytes
with `pwrite` and `fsync` on `alpha`, then `pwrite` and `fsync` on `beta`,
instead of eight writes per covering sync. Both selected 256 times in
all six runs and had identical end grain counts. The table reports
three rotated rounds at each size: median settled time and the median
of each run's p95 for the complete `pwrite` plus `fsync` pair.

| Compact grains | Settled, control → funded | Joined p95, control → funded | Settled, OpenZFS |
| --- | ---: | ---: | ---: |
| 32 | 6.933 → 6.663 s | 85.2 → 101.8 ms | 13.123 s |
| 256 | 5.332 → 5.124 s | 61.3 → 67.5 ms | 15.720 s |

The settled medians differ by about 4%, but the funded arm was slower
in one pair and effectively tied in another. The p95 regression at
both sizes rules out claiming a latency win. The gain in the burst
case comes from avoiding intermediate placements and publications.
Prioritize reducing the cost of each complete turn for sync-heavy
loads instead of paying that cost in a different syscall. All arms
verified exact current bytes after reopen. OpenZFS also verified its
retained snapshot. The same headroom caveat applies.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Runtime and `FundedCompactBuffer.v` | `a0aae8c97ddb180dbc17e356e389b8a817d1d409` |
| Mounted cuts and comparison, `experiment/funded-compact-buffer` | `c944474396322510b169e61ea7b068aeb448088d` |
| Candidate mount | `1d46db1d72f219d6032d0a9d1be17c965ab520a6e88ed61719613fd7b2286876` |
| Mounted cuts and 24 regressions | `d3552922cfa6ef56d2785246805b63cf259012746141683fea9c25b3bd1baf69` |
| Untraced comparison | `694bcd6167da75791b99dbf5f5a1ffaa7d44c081675627aa95c956716c7a3f62` |
| Immediate-sync comparison runner | `43e5d0a89a61786b9aec75132bee573ab8e71374` |
| Immediate-sync results | `030ac0e10dac4366046038b7db4b86b5aa356e38eb791e6aaf25c64fab419233` |
| Last-grain mounted oracle | `327197dbafd045b4669519eddee9c0763e5d0c48` |
| Last-grain results | `27b6c49a1a379f646d504b2ca29a3ee59e8b897cc6eb01de2ee239b5ae5439a7` |
| Rocq source, four closed results and kernel check | `5c778de9fda3005f0ebbdde9601da03c8d0ce22962574ac190c015bf64bbe035` |

#### Cover both funded compact writes in one root barrier

A caller that already needs both edits durable can cover them in one
publication without making a per-file sync wait for a partner. The private
buffered mount treats `fsync()` on its fixed root directory as a covering
barrier. It requests `SYNCFS` if the kernel offers it, but the tested kernel
only forwarded directory sync. A zero return from a syscall without a
covering handler does not establish durability: the mounted control returned
zero and recovered both old files after owner termination.

At entry the owner requires an empty posted queue and freezes the funded
edits while the cover is active. The shared WRITE service posts up to two
jobs and three grains. When both placements have reported ready, the existing
pair checkpoint publishes through the same two barriers. New writes and
competing covers get `EAGAIN` while a successful cover is outstanding. A
pre-post refusal can leave a partly posted turn and reports `EAGAIN`, not
success. Per-file sync keeps its existing path. The exact collection owns the
covering reply; terminal failures fence it. The model checks the frozen pair
and reply boundary under the existing exact-selection assumption. It does
not model media or prove refinement of the implementation.

On disposable Linux `7.0.0-44-generic`, a held tail prevented the ready head
from starting publication. With both bodies posted, a process kill before
the witness recovered both old files, and a kill after the first new normal
copy recovered both new files. Witness write failure returned `EIO` and
recovered both old files. Once the root barrier replied, killing the owner
before either writer closed recovered both new files. Each cold check also
compared the three pinned original grains. A second Pool completed its own
WRITE, file sync and close while publication was held. These tests do not
simulate power loss.

Three rotated rounds per size wrote the same aligned 256 KiB and 128 KiB
pair 128 times. The control synced both files separately after each pair;
the candidate synced the compact root once. Both used the same buffered
admission and untraced workers. The candidate made 128 publications instead
of 256 and beat the control through unmount in all six paired rounds.

| Compact grains | Settled, split → cover | Pair p95, split → cover | Settled, OpenZFS |
| --- | ---: | ---: | ---: |
| 32 | 4.842 → 3.242 s | 116.2 → 60.3 ms | 10.474 s |
| 256 | 6.706 → 3.952 s | 164.0 → 94.9 ms | 9.894 s |

Each entry is the median across three runs. All 18 arms reopened the exact
current files. OpenZFS used two file syncs per pair, included final sync and
export, and verified the retained snapshot. It used a 64 MiB direct-file
vdev with about 23 MiB available at entry. The compact images used about
69 and 97 MiB of backing file space and had about 3.6 and 31.6 MiB of free data
grains. This reference matches payload, initial retained content and the
application's durability requirement, not the syscall count, allocator
headroom or cache path. The compact starting census matched, but the grouped
arm finished with one fewer free grain and one more retired grain. The result
supports explicit covering turns. It does not show cheaper independent file
syncs, or parity with OpenZFS on ordinary mounted overwrites.

Keep the runtime off `master`. Before carrying the idea to the ordinary
mount, test a forwarded filesystem sync on a qualified kernel. The ordinary
Pool must freeze the set of already-admitted file and namespace edits,
account for the entire turn, and refuse or classify later conflicting work
without another publication authority. Compare the same ordinary durability
contract through exact cold recovery, scrub and final settlement.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Runtime and mounted runners, `experiment/compact-cover-syncfs` | `8d0465a026dafe570452ca06001c006d2f912d60` |
| Linux mount executable | `9df4a0aff93573871caf223caed4c7c60dc7f6fa5bc94ca79e3d4c80a5b1f3b3` |
| `CompactCover.v`, four closed results and kernel check | `73cf3c6036669da5a478d340352b3f42cc7e9d46d3ed041903acd879bb158add` |
| Mounted cuts | `84c5c208642fa14547d52af06cc6ea8609b2998ee1c0a5e2688d30a0bfa1b77a` |
| Untraced comparison | `701d2b4b2f92aa4b01ef17c24b37ee00a981e826c7488220d0e6359e5ba807e1` |
| Per-file, near-full, grouping and prepaid regressions | `18ec9c510773b5f55654b72c5ff8531ddaae573038147ed0b0f79657dfee5477` |

#### Reuse only a selector installed by this `syncfs`

The ordinary local FUSE path already commits dirty file and namespace
state together. At `tidefs/tidefs@6267ed7909`, the adapter takes every
write-cache reconciliation stripe, captures its dirty projections, and
calls the engine under its lock. The selected dataset owner calls
`commit_if_dirty`, which drains buffered writes and handles intents before
publishing a root when needed. It then runs the final Pool barrier. The
adapter retires its captured dirty projections only after success. This
trial leaves that ordering intact. Ordinary directory `fsync()` still
uses the directory handle and its own dirty check; it is not the compact
fixture's covering root barrier.

The experiment captures the predecessor immediately before the existing
commit on the root filesystem. It applies the shipped file-sync check
after the commit tail. The Pool must have advanced exactly one generation
to a different canonical selection. The Store must still name that same
selection at its exact frontier, with no pending selector, intent,
accounting, or reclaim work that would require the original barrier. The
Pool rereads the selector on the member. An ineligible check keeps the
old barrier; a failed reread fences the owner. The underwidth branch and
non-root mounts keep the old path. The experiment adds no selector,
disk format, executor, or queue.

On an isolated KVM guest, a patched Linux 7.3.8 kernel forwarded opcode
50 to the ordinary `tidefsctl` FUSE owner. The test matched the actual
request and reply by ID. Two existing files received distinct 64 KiB
overwrites and the client created a directory before `syncfs()`, without
closing either writer or issuing a scoped sync. All four clean arms and
the error arm recovered both exact files, their inode identities, and the
new directory on a fresh read-only boot after killing QEMU.

| FUSE mode | Pool generation during opcode 50 | Control member calls | Candidate member calls |
| --- | --- | --- | --- |
| Default, no kernel writeback cache | 5 → 6 | 3 `fdatasync`, 2 `fsync` | 3 `fdatasync`, 1 `fsync` |
| Kernel writeback cache | 7 → 7 | 1 `fsync` | 1 `fsync` |

Counts are calls on the raw member while the request was in flight, not
end-to-end flush counts. With kernel writeback enabled, the pre-`SYNCFS`
writeback delivered the covered bytes and the owner selected the root
before opcode 50 arrived. A separate single-file create and overwrite
matrix reproduced both boundaries. The stale selection is not evidence
for skipping a later barrier. Do not shift the start of the accounting
window from the application syscall to the opcode in a timed comparison.

One injected `EIO` on the final selector reread matched the active
`SYNCFS` request. The syscall, subsequent directory and file syncs, a
create, and a repeat `syncfs()` all returned `EIO`. The fresh boot found
the exact selected successor and no name from the refused create. This
does not turn the failed syscall into an acknowledgment. The
[existing Rocq model](../../proofs/local-root/MountedFinalSync.v) checks
freshness, Store eligibility and fencing, assuming faithful I/O outcomes.
It does not prove the FUSE or media implementations.

Keep the runtime experimental. The test did not time a workload, scrub
a broad dirty set, or exercise physical power loss. Match TideFS and
OpenZFS on the same forwarding kernel, raw storage and occupancy, through
the application barrier and final settlement. For the architectural gate,
count work before opcode 50 as well as inside it. The writeback arm shows
why an ordinary funded turn must own data and namespace placement before
publication, rather than relying on `syncfs()` to group work the owner
has already selected.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Base | `6267ed790970ff2aaa005712bc0af318dc98e74f` |
| Runtime and mixed runner, `experiment/ordinary-syncfs-final-seal` | `545fe87ed9ad4b39b25de0a3203ebd8343c38622` |
| Linux CLI | `6cb6f0ae85d95eeaadbdfb74c904fbcf6a249df35736a72b6c12d4d7f47a6b72` |
| Patched KVM kernel image | `d6f231090263764d820d5564fadf773760132d3809f1b9f2fdd667b99329a38d` |
| Mixed mounted cuts and selector error | `ad6e7387ac7ac1782bd7d9768f2a4c294ac57011d515777981ef46b6bc36db8a` |
| Single-file create and overwrite matrix | `6e08474bcb63ec24cc6d4db5796513de6e70252045080ad7882c9242abd7e4e9` |

##### Repeat through 64 application barriers

A longer run on the same TideFS binary and forwarding kernel tested
whether the saved call persists beyond the first overwrite. Each round
changed two existing 64 KiB files, created a new directory and called
`syncfs()` on the mount. A clean shutdown and a separate read-only boot
verified exact bytes, file sizes, inode identity, all 64 directories and
an unchanged 8 MiB guard file. Scrub passed on all four arms.

| FUSE mode | Member `fsync` in opcode 50 | Member `fdatasync` in opcode 50 | Device flushes through clean shutdown | 512-byte sectors written |
| --- | ---: | ---: | ---: | ---: |
| No kernel writeback cache, control | 65 | 131 | 342 | 25,216 |
| No kernel writeback cache, reuse | 1 | 131 | 278 | 25,216 |
| Kernel writeback cache, control | 64 | 0 | 481 | 30,000 |
| Kernel writeback cache, reuse | 65 | 7 | 496 | 30,584 |

The observer matched all 64 successful replies to their FUSE request IDs.
The device counters include member work before opcode 50 and during the
final Pool drain. Without kernel writeback, reuse saved 64 device flushes
but did not reduce writes. With kernel writeback, the candidate had one
publication inside opcode 50 and the control had none. That run does not
establish a cached regression or a corresponding flush saving. This was
one instrumented pass per arm, not a latency or crash-recovery result.

The console archive has SHA-256
`1786cbbd5fc227e6b31bc727c5484c07a7ed256a53730302603aeaf1a801d9af`.
##### Compare ordinary syncfs through export with OpenZFS

Selector reuse did not meet the performance gate. Without kernel
writeback it saved a median 64 device flushes, but settled throughput
was unchanged within run-to-run variation. OpenZFS was 4.7 times as
fast as the reuse arm through export. The median application p95 was
437 ms with reuse and 93 ms on OpenZFS. Keep the reuse switch off
`master`.

The December 19, 2026 matrix ran three rotated rounds without tracing.
Each arm booted the same Linux 7.3.8 kernel with FUSE `syncfs` forwarding,
two unpinned vCPUs and 2 GiB of RAM. Every run used a fresh, preallocated
2 GiB raw virtio disk with `cache=none` and the same partition geometry.
OpenZFS 2.4.5 used `ashift=12`, `recordsize=128K`, `sync=standard`,
`compression=off` and `atime=off`. TideFS used the same binary across
four arms, no compression or atime updates, and explicit kernel
writeback in two arms. The reference uses its own in-kernel cache;
the test does not equate it with FUSE writeback. This matches member
size, not usable capacity: at seed, `df -k` reported 1,891,712 KiB
available on OpenZFS and 2,077,700–2,077,912 KiB on TideFS. Neither
Pool was near a space limit.

Each application turn created a directory, overwrote the same two
64 KiB files and called `syncfs()` on the mounted root. Both writers
stayed open until all 64 turns finished. Settled throughput counts the
8 MiB of application writes through close, Pool drain and export,
including `zpool sync` on OpenZFS. Application p95 spans everything
from directory creation through `syncfs()` return in each turn. For
TideFS, the syscall column includes kernel writeback before FUSE
opcode 50. The timed interval excludes seed, import, cold
verification and scrub. All 15 runs passed exact read-only cold reopen
and scrub, including both inode identities, the 64 directories and an
unchanged 8 MiB guard.

| Arm | Settled MiB/s | Seconds through export | Application p95 (ms) | Syscall p95 (ms) | Device flushes | 512-byte sectors read / written |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| OpenZFS | 2.352 | 3.402 | 93.177 | 88.577 | 80 | 256 / 22,344 |
| TideFS, no kernel writeback | 0.502 | 15.928 | 479.325 | 398.508 | 342 | 16,384 / 25,184 |
| TideFS, no kernel writeback, reuse | 0.499 | 16.048 | 437.016 | 395.788 | 278 | 8,192 / 25,192 |
| TideFS, kernel writeback | 0.328 | 24.383 | 762.611 | 706.192 | 479 | 12,288 / 30,080 |
| TideFS, kernel writeback, reuse | 0.340 | 23.496 | 762.733 | 719.947 | 488 | 12,288 / 30,232 |

Each value is the median of the three runs. Without kernel writeback,
reuse was slower through export in two of three pairings. With kernel
writeback, reuse was faster in two and slower in one; it did not reduce the
median flush count or application p95. Even the fastest TideFS run
through export took 14.465 s, versus 4.117 s in the slowest OpenZFS run.
Most of the difference precedes close: the median time through close
was 14.768 s in the no-writeback reuse arm versus 2.117 s on OpenZFS.
The counters measure issued device work. They do not assign the timing
gap to flushes alone.

A separate traced pass on the common kernel reproduced 65 to 1 member
`fsync` calls inside opcode 50 without kernel writeback. Both arms
still made 131 `fdatasync` calls there. With kernel writeback, both
arms made 64 `fsync` calls and no `fdatasync` calls inside opcode 50.
The device counters above include work outside the handler.

OpenZFS 2.4.5 uses `zil_commit_flags(..., 0, ZIL_COMMIT_NOW)` on the
waiting pass of `zfs_sync`. TideFS and OpenZFS therefore run the same
application workload without promising identical on-media state when
`syncfs()` returns. This matrix verifies clean settlement, not
mid-workload OpenZFS replay or power-loss durability. The earlier
TideFS cuts test only their stated boundaries.

Target the work before and inside the application barrier. Price a
funded data-and-namespace prefix through one Pool publication before
trying another trailing-sync shortcut. Count normal work from both
kernel writeback and opcode 50 so a change cannot hide it before the
FUSE request or after its reply. Keep the existing publisher as the
control, its cold recovery contract intact, and use the same timed
boundary and exact cold checks in the next comparison.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Runner and matched kernel/toolchain recipe on `experiment/ordinary-syncfs-final-seal` | `334cc00814322889d1cc35d5e428c84f5bc8af91` |
| Machine-readable run rows at `validation/ordinary-syncfs-final-seal/matched/2026-12-19-matrix.jsonl` on that branch | `beb99b82677aeddb84e50a58da0400fadfc081b8` |
| Linux `bzImage` | `a9d8578df1827a2ba6242de2215a51eda699452011272c0b412758b37779a56f` |
| Timed console archive | `e38ab9909e2a31be1573807695e9eef7f7a225a6919be013e9d498c612d4873d` |
| Timed run log | `be44b058b743e36c3094389313b32eb055a5b14500b6e4aa1ffb47c65d098fc0` |
| Common-kernel trace console archive | `56775d2ae3252045ea5d5e43599d6b7109cc9c470a31ed2c01e73d2fce706b65` |

##### Attribute mixed syncfs publications to FUSE calls

With kernel writeback enabled, two timestamp `SETATTR` callbacks selected
one full root each before every `SYNCFS`. No `MKDIR` or data `WRITE`
request selected a receipt. Without kernel writeback, opcode 50
selected one mixed root per turn. Removing the trailing barrier in
`SYNCFS` cannot remove the two earlier publications in the cached arm.

The census reused the binary, forwarding kernel, raw member geometry and
64-turn workload from the [matched comparison](#compare-ordinary-syncfs-through-export-with-openzfs),
with selector reuse disabled. Both arms passed read-only cold reopen,
including exact bytes, file identities and directories, and both passed
scrub. A repeat with a narrower observer found the same 64 versus 128
application choice transitions. This is operation-count evidence, not a
latency or unclean-recovery result.

| Arm and phase | Complete new receipt choices | Observed member `fdatasync` | Observed member `fsync` |
| --- | ---: | ---: | ---: |
| No kernel writeback, before opcode 50 | 0 | 0 | 0 |
| No kernel writeback, opcode 50 | 64 | 131 | 65 |
| No kernel writeback, export | 2 | 14 | 4 |
| Kernel writeback, before opcode 50 | 128 | 135 | 1 |
| Kernel writeback, opcode 50 | 0 | 0 | 64 |
| Kernel writeback, export | 2 | 14 | 4 |

The observer matched one witness and both normal writes for each receipt
choice. In the cached arm, each turn sent `MKDIR`, a page-cache `WRITE`
and `SETATTR` for file A, a page-cache `WRITE` and `SETATTR` for file B,
then `SYNCFS`. The choices fell within the two exact `SETATTR`
request-to-reply intervals. Both requests carried `0x460` (`FATTR_MTIME`,
`FATTR_FH`, `FATTR_CTIME`). The backing-device counters include the rest
of the I/O; they reported 342 flushes without kernel writeback and 472
with it. The owner-side observer counts calls, not device flushes.

The [mounted VFS](../../crates/tidefs-local-filesystem/src/vfs_engine_impl.rs)
defers ordinary `mkdir` under the mounted policy. Its metadata `SETATTR`
calls `metadata_setattr_group_commit_intent`. The raw singleton
[owner](../../crates/tidefs-local-filesystem/src/lib.rs) refuses that intent
path, so the caller uses `force_commit`, which drains accepted file data
and selects the dirty root. This agrees with the existing mixed-fill
[metadata commit investigation](../PRODUCT_BACKLOG.md#raw-singleton-metadata-commit-regression).
That private trial still failed refill. Do not copy its timestamp-only
switch: a field mask alone does not establish the request's origin or
durability contract. In particular, keep explicit metadata operations
and sync requests on their supported path unless the carrier can prove a
safe alternative.

This separates two redesign costs. The cached arm needs a funded Pool
prefix that carries the write's metadata dependency through publication
without weakening request completion. The arm without writeback already selects
both overwrites and the namespace once. Reducing that arm's work means
funding and materializing the two existing-file overwrites together, not
adding another level of root batching. The current small-file group is
limited to previously empty files. The [earlier multi-file seal trial](../../validation/mounted-successor-ingress/README.md#seal-two-overwrites-together)
used a different ingress path and did not show a consistent dense-write
gain. Count
selection, member waits and work through export again, then keep the
matched OpenZFS and exact recovery gates.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Diagnostic harness and counted rows, `experiment/ordinary-syncfs-census` | `58cf122d8413ede1e63c9512674862a3e2a3fdcc` |
| Plain console archive | `22fa43f5706be0b7084843d6eccd91f0871b1f0485ea2c8064b1368297618255` |
| Cached console archive | `87ae2d7b644768dcc80b19ecac058aa2e00e1cbc444998506d0c6e5c0f02f443` |

##### Separate the overwrite claims from the mixed checkpoint

The plain mount holds two file claims before `SYNCFS`, but neither
contains the exact namespace and reclaim work needed to select the turn.
On the cached mount, each writeback and timestamp pair consumes its own
checkpoint. The extra checkpoint writes metadata again; it does not
write either file body twice.

Each 64 KiB overwrite charged 68,217 bytes, including 1,071 for one
canonical root. The quote had zero UNWRITTEN conversion credit. The
first content seal moved its root allowance into the filesystem's staged
checkpoint. The second consumed its content backing and released its
root allowance. The ordinary owner temporarily removes the last root
placeholder while it prices the actual checkpoint under the same owner
turn. The combined checkpoint quote observed no other held payload or
root growth in this run. It is not a transferable reservation at `WRITE`
or `MKDIR` admission.

| In 64 turns, before close and export | No kernel writeback | Kernel writeback |
| --- | ---: | ---: |
| Simultaneous file claims from the workload | 2 | 1 |
| File content batches | 128 | 128 |
| File content and placement record bytes, excluding the one 288-byte receipt ceiling refill | 8,589,568 | 8,589,568 |
| Checkpoints selecting the workload | 64 | 128 |
| Checkpoint append bytes, including placement records and the canonical root pair | 2,327,012 | 3,652,292 |
| Append bytes in one such checkpoint | 24,939–43,938 | 16,618–39,421 |

A file batch wrote 67,106 record bytes plus a 96-byte stopping header.
The receipt ceiling advanced once outside these coalesced records in
each arm. The resource ledger, append record count, and guest device
counters measure different things. The checkpoint row excludes the
three fixed selector writes and the stopping header. Device counters
still include them, the extra barriers, and work during export. The
trace confirms two private content seals even when the owner selects one
mixed root. It does not show that accepted writes fail to drain under
pressure, or that deleting a duplicate root allowance would make room
for the full checkpoint.

The selected arena must give a namespace edit its own page and recovery
budget before admitting it to the same turn as a funded overwrite. Keep
the two file grants and the control floor intact as the candidate takes
custody of the edits. Charge reclaim and a receipt/epoch refill or handoff
where the selected format requires them. The current compact carrier's
fixed namespace is not evidence that a mounted `mkdir` fits. Qualify one
bounded namespace edit against the same publisher first. Then test
exact-fit and one-unit-short admission with the older edits already held;
refusal must leave those edits payable. A crash before selection must not
recover a lone new name, and a successful covering barrier must recover
the two files and name together. Repeat the settlement comparison without
instrumentation before promoting runtime code.

The spending trace ran on the same disposable raw geometry and forwarding
kernel as the census. Both arms passed exact read-only reopen and scrub
after clean export. These are counts, not a latency or crash result.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Diagnostic source | `8a347278650973aee81f2e524fcd998ceb60e95e` |
| Harness and rows, `experiment/ordinary-syncfs-spending` | `693a18a68d277df1d992b9fa8de00fb9084c573d` |
| Plain live console | `a8cf015162d667b386ab759c27f6357c5bde6bd842a58d8c222e0369b348e30c` |
| Cached live console | `06863119ea4469ce2c1ab29e3b05ebfa935ae668be8fe0938b4463f80ca88e81` |

##### Fund a mounted directory edit before combining it with writes

A disposable selected-arena mount now tests one empty directory creation
under the root. The Pool owner holds 20 metadata pages before posting
work: one namespace frame, two inode point edits at up to nine pages
each, and the selecting root. The edit spends no data grain and leaves
the 20-page control floor untouched. It declines to admit a write or
another namespace edit while the namespace publication is in flight.

One selected root binds the name, child inode and updated parent inode.
The publisher uses the existing two barriers and verifies the staged
closure before writing a normal selector. The mount acknowledges the
`mkdir` only after it collects the selected root. A retained view keeps
its original namespace frame and inode tree; cold verification follows
each view's own references and checks the parent link count against its
children. This spends one control turn and creates no separate replay
log or publisher.

On disposable Linux 7.0.0-44, an acknowledged `mkdir` survived owner
death with the same inode, ownership, permissions and timestamps.
A cut after the witness barrier recovered the predecessor. A cut after
the first normal selector write recovered the name, inode and parent
together, even though the interrupted syscall did not succeed. A file
opened before the namespace edit returned its exact bytes while the
publisher was parked. Remount checked both seed files after each cut.
The filled namespace refused a fifteenth entry without changing any
selector. A separate allocator test used synthetic page occupancy to
check exact fit and one page short, retained metadata, and the unchanged
data-grain inventory. The mounted overwrite suite still passed its
shared-worker progress and retirement cases.

The trial uses a 14-name flat namespace and a root-only fixture. It
supports neither nested edits nor non-root caller qualification. Its
process cuts leave the Linux page cache alive. It does not qualify
power-loss durability, a mixed `syncfs` turn, or matched performance.
Before a mixed admission test, use a namespace shape that can sustain
the workload and check the whole budget with the two older overwrite
grants held. Do not rely on an idle-`mkdir` success to qualify that case.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Checked model, `ArenaMkdir.v` | `2097a9aa0f9bed73cadf67ee8f0a81956a4573ca` |
| Runtime, experiment only | `f70f2593cacd7fd9c18e28ccbd8aa42fdcd262a8` |
| Mounted and allocator fixtures, `experiment/selected-arena-mkdir` | `b23505e803a5b9489ba2801f66dfb4e10df56a92` |
| Linux mount binary | `d90e40c7f4ee15bc5e7f081e8fc9a816cdbc4ad746847964321d5304e2391302` |
| Mounted directory cuts | `6fcf34ae6d32f89d4a39d9d1f62b9796d66605850399dc658c7aa3b27b202404` |
| Arena allocator and overwrite regressions | `b4d1737bbb2199bad5d61a3a3e57e81d0706ea36339a47b4482109e2cc6cd317` |

##### Reserve one local split for full-length names

The next arena trial replaces the flat namespace with one index page and
up to 12 leaves. The index stores each child's exact first name and page
reference. A leaf holds up to 14 names of up to 255 bytes. Inserting a
fifteenth splits it into leaves of seven and eight. With at least seven
names per leaf after a split, an insertion below the 84-name cap always
has room for another index entry if it needs one. Byte ordering also
covers non-UTF-8 names and names with a common prefix. It does not depend
on a hash or a limit on the combined length of application names.

The owner reserves 22 pages before posting `mkdir`: up to two leaves,
one index, up to 18 inode pages and one selecting root. An insertion
without a split needs at most 21. Quoting the larger amount avoids an
owner read before admission. The control thread reads the index and
one leaf, replaces the changed path and inherits other leaf references.
Recovery checks full byte bounds, unique inode numbers and each view's
own retained references. The unpublished flat format is not supported
by this experiment.

The mounted trial checked 66 names at the 64-create boundary, continued
to the 84-name cap and then received `ENOSPC` with unchanged selectors.
Each insert removed one old leaf reference from the index. Cold remount
recovered all the names and inode numbers and both seed files. At the
first split, a witness-only process cut recovered the old single leaf;
a cut with one new normal selector recovered both new leaves and the
new directory together. The arena allocator, retained view and mounted
overwrite regressions passed. These cases use real Linux `mkdir`, but
they do not run the two overwrites in the same barrier interval or
measure throughput. The trial does not qualify a general namespace,
power-loss durability, or a product cutover.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Checked model, `ArenaNamespace.v` | `d8b722791dc4b834e5f32759dd3c5340ad7e42f6` |
| Runtime, experiment only | `84c8ae91a9fa5db3ea935373ae5107d054152641` |
| Fixtures, `experiment/selected-arena-namespace` | `5c03c49986b9f9a42131ccab90a0001d1dee3d26` |
| Linux mount binary | `95dc747c0e356136856b5f154c7d69188b3f94dd8cf05970684cda595e018eb7` |
| Mounted namespace cases | `35b18d55f2115d89d5c008915bbc1431e0ef17bab58850def6279eb131f743ac` |
| Frame, allocator and mounted regressions | `5d47b47b3e6d2bf22611cdaeebc7477bc7ea1e2c6277f78517d512d9c089ba91` |

##### Keep both overwrite grants funded during a split

A metadata publication can select `mkdir` while two issued data bodies
are outstanding. Each write keeps its grain and its 64-page budget.
The owner admits the split only if free metadata pages cover both write
budgets, the 22-page namespace budget, and the 20-page control floor.
The publisher still selects one root at a time. New writes do not take
credit during the directory edit, and a completed data placement cannot
select while that edit owns the publisher.

The allocator boundary test uses synthetic occupied metadata slots and
real issued write grants. At 169 free pages it refuses the split, leaves
the old selector in place, and completes both writes. At 170 it reserves
22 pages, completes the split and both writes, then recovers the exact
live and retained mappings. The calculation does not depend on pages
becoming free when the directory edit selects.

The disposable Linux mount tests the same path without artificial space
pressure. The fixture pauses two ordinary full-grain writes inside the
host WRITE workers before they write the member. `mkdir` splits a full
leaf and advances the selector with both workers paused. The two file
writes then select and acknowledge. Cold reopen recovers the new directory
and both new file bodies, and the retained seed data stays intact. The
existing process-cut and cross-Pool progress cases pass on the same build.

This test uses three publications. It does not show one `syncfs` selecting
the directory and both writes, measure publication latency, or cover
physical power loss.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Checked model, `ArenaNamespaceGrants.v` | `fa9eeac42f8c2fc391ee5591fe76f23d7a8b0b2b` |
| Runtime, experiment only | `83a21427a201fc4028dfa3bec9bb7c879621d28a` |
| Tests, `experiment/selected-arena-namespace-grants` | `8889f773a87f27b6ab11a08e7fdd05aaef2e01c7` |
| Linux mount binary | `5b4daad84b5bef6bc3bbbb0fc940acbf4384406358dd0661d804e2601ed42a5f` |
| Mounted namespace cases | `0991028c67abfcf7cfe1102f104459f8b47bfa932f16c5ed1002ef2f458a96f5` |
| Allocator and mounted regressions | `456f18f1a9b9566c5e173a124cda19336e60c3af205ad78e827b49da4d36cb10` |

##### Publish a ready directory split and two overwrites together

On the selected arena mount, `mkdir` checks for exact write completions
without blocking. It includes up to two already-placed disjoint writes
under one selecting root. An unfinished write keeps its grant and takes
its own turn later. The ordinary single-write and directory-only paths
still publish without waiting for another request.

The publisher stages the directory and file edits against one predecessor.
It checks the staged metadata and reads back both placed bodies after the
witness barrier, before writing either normal selector copy. The owner
replies to the included calls only after collecting the selected result.
At the 170-page admission boundary, the two-body split without eligible
retirement reserves 112 staging pages. Each write contributes 45 edit
pages, and `mkdir` contributes up to 22 including their shared root.
The 169-page case refuses admission and both grants still finish alone.

The mounted case parks the `mkdir` request at FUSE ingress until both
host WRITE replies are available. The gate selects a reproducible ordering;
it neither sends nor collects the replies. The acknowledged case advanced
the selector once for all three calls. Killing the owner after the witness
barrier recovered the old namespace and both old bodies. Killing it after
the first normal copy recovered the split and both new bodies. Damaging
the second body after the witness barrier kept both normal copies old
and returned errors to all three calls. A damaged winning name leaf
made cold import refuse without changing the selectors. The retained seed
stayed intact. The same build passed the lone-write and separate-Pool
progress regressions.

This establishes mixed selection for a specific readiness ordering.
It does not establish how often normal workloads hit the ordering or
measure throughput. A sequential client still gets acknowledgements
before calling `syncfs`. Qualify visibility and durability for that
ordinary sequence before comparing it with matched OpenZFS. The cuts in
this trial kill a process, not the host or its page cache.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Checked model, `ArenaMixed.v` | `39fdf061c9f0e53c8cebfd20ff4b8be65d7268ca` |
| Runtime, experiment only | `47b8af28ef01156cf631d8b69954e0760d1dd87b` |
| Tests, `experiment/selected-arena-mixed` | `35032db614e9351f707aba5d01f27274dc342bc3` |
| Linux mount binary | `6cd4f92d5d545b83fc1352c33c4da984d54919644a7bfb978ccd41f3149cd926` |
| Mounted mixed acknowledgement and fault cases | `1ca3d5104d72582f3c9b0ade5180a1948d433c10eedff7741319a4209aac9693` |
| Allocator and mounted regressions | `45a99594feaa8ce5e22171e97e94a3856645f12f3f42236bfe3a76031a25ae61` |

##### Count where the sequential arena workload publishes

With no readiness gate, the selected arena advanced its selector 192
times in 64 turns: once at each successful `mkdir` and each of the two
`pwrite` calls. `syncfs` and clean export added no selections. The client
held both file handles and used full 128 KiB overwrites. Each turn also
checked live visibility. Cold reopen after export recovered all 66 names
and both final file bodies. Fresh trials killed the owner after each
individual syscall; reopen recovered precisely the operations that had
returned, including both overwrites before `syncfs` ran. Retained seed
bytes were unchanged. This is a selector count, not a timing result or
a power-loss test. The [earlier matched comparison](#compare-ordinary-syncfs-through-export-with-openzfs)
uses 64 KiB writes on a different carrier, so those timings are not a
baseline for this arena run.

The current `syncfs` handler verifies a settled selection. It cannot
recruit edits that the sequential client had to wait for before it could
call the barrier. A buffered successor must separate visibility from
persistence at ordinary mutation admission, while leaving explicit
synchronous requests intact. Use the existing [Pool writeback contract](transaction-writeback.md#hold-whole-transactions-in-flight)
and begin with one bounded open group and one sealed group at most.

- Before ordinary `mkdir` or a write can return, charge its whole edit
  and install it in the live view. A placed write can use its existing
  grain lease and exact digest for subsequent live reads through the
  host READ pool. Do not copy the full body into a mount-local cache or
  treat an issued write as readable. The live directory projection must
  drive lookup, attributes, and readdir without changing the selected
  predecessor used by allocation and replay.
- Seal a finite prefix at a barrier or when the group reaches its bound.
  Capture `syncfs` on the owner and wait for every accepted dependency
  in that cut, not new arrivals. Honor synchronous WRITE flags as well
  as synchronous opens, file and directory `fsync`, and clean export.
  The first experiment can seal the whole finite group at each such
  barrier. That is not a long-term dependency policy. A close `FLUSH`
  must retain its separate error and lifetime contract.
- A failed admission cannot change the live view. If selection fails
  after an ordinary acknowledgement, report the failure at its barrier
  and fence on uncertain custody or publication rather than silently
  reverting a live result. Clean export must settle admitted work; a
  process cut before any durability boundary may recover the prior
  selected view. Verify both selector cuts and an acknowledged barrier
  separately.

Qualify eager and buffered modes on the same sequential fixture with
no ingress gate. Require live names and bytes before `syncfs`, one
advance per filled turn, exact cold state after a successful barrier
and export, and a negative control for synchronous calls. Measure final
settlement too; deferring work to export is not a gain. Only compare
throughput with OpenZFS after both carriers accept the same operation
sizes and satisfy the same acknowledgement and durability contract.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Runtime under test, unchanged | `35032db614e9351f707aba5d01f27274dc342bc3` |
| Fixture, `experiment/selected-arena-sequential` | `08011b9369c17c1fdbc40b31a38b0ddb64a4d262` |
| Linux mount binary | `6cd4f92d5d545b83fc1352c33c4da984d54919644a7bfb978ccd41f3149cd926` |
| Sequential count and reopen cases | `37021dc6dbe341d05ddbfc0c5eb5abd276c7010112d69c2579c62c72db13be86` |

##### Read a placed body before selection

The selected arena owner now exposes an ordinary write to live readers
only after collecting its exact placement. The existing host READ lane
reads and verifies that physical birth. It does not read from a mount
cache or from the write request's buffer. An issued write still refuses
same-range reads. A synchronous open or synchronous WRITE flag keeps the
placed body hidden until selection.

The write grant keeps the grain allocated. A read pin holds the exact
birth through completion, including across selection of that birth.
The owner refuses to discard an exposed body and fences a failed
publication rather than reverting the live mapping. Retained readers
still use their selected view. The written bytes do not become durable
just because another caller read them. WRITE replies still wait for
selection, and the ungated 64-turn run still advances the selector 192
times.

On Linux, a separate `pread` returned the newly placed bytes while the
publisher was parked after the witness barrier, both normal copies were
old, and the writer had no reply. Corrupting a byte outside the requested
range made that clipped read return `EIO` without falling back. Killing
the owner at that boundary recovered the old file; killing it after the
first normal copy recovered the new file. A synchronous write at the
witness boundary did not expose its placed body. A separate allocator
test covered retained reads, rejection of a stale live pin, and collection
of the replacement's pin after selection.

This qualifies a read path for a bounded live view. Early ordinary write
acknowledgement, a buffered directory edit, sealing at `syncfs`, and a
matched throughput result remain open.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Model, `ArenaPlacedRead.v` | `cb3de95de130f9e68ac93e64fc920b72c8481cf2` |
| Runtime, experiment only | `647459222c2fb09d52e5f8d9d4d42b073a1ca6e5` |
| Tests, `experiment/selected-arena-placed-read` | `4fdaa60084c1593ffdee0b83ca07f08e6370c629` |
| Linux mount binary | `a8a69f776fbc2c6bf138c4b7d403587a169f1e4f6b9bf6af29c5324e4e83a9d3` |
| Mounted visibility, recovery and allocator tests | `4479fdd88c09537c864135b61bf7eed5b55dd1c1f102b70ceadb1430c0b956c2` |
| Mixed and sequential regressions | `ed3b5376ce9d31cb7e37971844d25c088522665f1e761103adf3cd35e9c1cc77`, `26f729b123ebe7ac7f373b24f575ff4d33750e306dec7d890b1a5259a9939ff4` |

##### Seal two buffered arena overwrites on syncfs

In 64 ungated turns, the same arena mount binary advanced the selector
192 times in eager mode and 128 times in buffered mode. Buffered mode
still selected each `mkdir`. The two ordinary overwrites became readable
before selection, and the next `syncfs` selected both together. Clean
export added no selections after the completed turns. The trial used
128 KiB overwrites, held file handles, and the same disposable Linux
7.3.8 kernel with negotiated FUSE `SYNCFS` in both arms. These are counts
on file-backed scratch media, not throughput or power-loss results.

The opt-in arena mode requires FUSE `SYNCFS` at mount negotiation. Without
requesting it, the initial trial saw `syncfs` return without selecting the
pending group. The existing host WRITE and READ lanes still handle file
bodies. The owner holds at most two grants for distinct inodes, publishes
one frozen cut, and does not admit a successor while the cut is sealing.
A conflicting write can return `EAGAIN` and request selection of the
existing group. This pressure policy is specific to the experiment.

The mounted controls exercised file `fsync`, `fdatasync`, directory
`fsync`, `O_DSYNC`, and clean export with unsealed writes. Killing the
owner after the two ordinary acknowledgements but before `syncfs`
recovered the old file bodies and the already-selected directory. At
`syncfs`, the witness-only cut recovered both old bodies; the first new
normal copy recovered both new bodies. Damaging the second body caused
`syncfs` and teardown to report failure, left both normal copies old,
and did not roll live reads back to the predecessor. Cold reopen
recovered the old bodies. Retained seed bytes survived each case.

Buffering the directory edit is the next step toward one selection per
whole turn. The first experiment seals the entire finite write group
for file and directory barriers. It does not qualify independent
barrier scopes or carry production writeback and export semantics.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Model, `ArenaBufferedWrites.v` | `1cb65730437614e6aa4f0233814f6694890938f8` |
| Runtime, experiment only | `be2a40b5d9a09020a3a9596348f03981cd9a165c` |
| Tests, `experiment/selected-arena-buffered-writes` | `7aedf84405be665a94ab07ecee4f649b9ef32d20` |
| Linux mount binary | `d14a7753c2e703d7aad9bce614d5770d8251c0e035ac6ca35b890b05737824c1` |
| Paired sequential turns and buffered recovery | `aee8dd2c09f891c20ca248899520616cb6fef1c01c2e3d3c1a5f75b17e30148c` |
| Existing foreground and mixed regressions | `ac15a066ea19c6de5262ba4aaba842eac1f42439909f3aac3b238647f44414e0`, `7732b37e58ed98232b122b7349dedeabbc0ac38eafdd3a972895e7abb0b7ca29` |

##### Select one mixed turn at syncfs

In 64 ungated turns, buffered mode selected 64 times and eager mode
selected 192 times. Both ran the same arena binary on disposable Linux
7.3.8 with negotiated FUSE `SYNCFS`. Each turn created a 255-byte name,
overwrote two aligned 128 KiB ranges in distinct files, and called
`syncfs`. Buffered mode selected only at the barrier. A cold reopen
matched all names, the last file bodies and the retained seed bytes.

The owner reserves one exact empty directory edit and funds its
worst-case metadata pages before acknowledging `mkdir`. While the
selected root is unchanged, lookup, enumeration and attributes project
that edit alongside the existing live body placements. The same
publisher freezes and installs the directory and both bodies. A
metadata-credit boundary test refused the second body one page below
its budget and admitted it at the exact limit. Another `mkdir` with a
new name can return `EAGAIN` and request selection of the existing cut;
a duplicate returns `EEXIST` without selecting it.

A killed owner before `syncfs` or at the witness-only cut recovered the
old namespace and both old bodies. After the first new normal copy, it
recovered the directory and both new bodies. Damaging the second body
made the barrier, live reads, enumeration and teardown fail; neither
normal copy advanced. The tests also exercised clean export of an
unselected cut, file `fsync`, `fdatasync`, directory `fsync`, open
`O_DSYNC`, a directory-only barrier and the existing eager controls.

The comparison counts selections on file-backed scratch in a VM. It
establishes neither settled throughput nor physical power-loss safety.
The [block-backed comparison](#compare-the-mixed-turn-with-openzfs)
uses the same ordinary calls in all arms. The runtime stays on its
experiment branch.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Model, `ArenaBufferedMkdir.v` | `d53c0de32303fb7144d2548976c5def4ae802999` |
| Runtime, experiment only | `bdc3153407b24e99a005b7188dfedcf5ace51df6` |
| Tests, `experiment/selected-arena-buffered-mixed` | `78f548a5fd1e431b316cf25465f94356cecf0ed0` |
| Linux mount binary | `c143555641aaf2ac9e3aeba0fc049c89c4e6fd963d3ad992bb9713676949bb49` |
| Paired mixed turn and recovery | `f39006e5e5cc77086a37c40253cb3a70f1483589aa0365da2ddac8944059894c` |
| Credit and eager regressions | `ecfdc168760510a5895b19bcb4a66798b500f8c837d937018b5b6f8a61117df2`, `cc5183d2c16b8d137e70424b463db1c1621cbfdc84fb5a89ddc00eee7a06f233` |

##### Compare the mixed turn with OpenZFS

Buffering reduced median device flushes from 411 to 154 and raised
settled throughput from 1.38 to 1.79 MiB/s. OpenZFS reached 3.80 MiB/s
and its p95 turn latency was 87 ms versus 277 ms for buffered arena. The
buffered arm completed 64 selections per run; the eager arm completed
192. In the first round, fewer flushes did not improve elapsed time.

| Arm | Settled MiB/s | p95 turn, ms | p95 syncfs, ms | 512-byte sectors written | Device flushes |
| --- | ---: | ---: | ---: | ---: | ---: |
| Eager arena | 1.382 | 415.335 | 0.007 | 46,360 | 411 |
| Buffered arena | 1.790 | 277.276 | 186.007 | 39,112 | 154 |
| OpenZFS | 3.799 | 86.989 | 84.869 | 38,920 | 80 |

Each cell is the median of three runs. Each run created 64 names of
255 bytes, issued 128 ordinary aligned writes of 128 KiB to two existing
files on held descriptors, and called `syncfs` after each pair. The
settled clock includes final sync and export for OpenZFS, or FUSE teardown
and backing unmount for the arena. Eager arena did not negotiate FUSE
`SYNCFS`; it selected on every mutating call. The buffered smoke test
confirmed that `syncfs` selected before teardown. For OpenZFS 2.4.5-1,
the pinned Linux path reaches `zpl_sync_fs`; its waiting path calls
`zil_commit_flags`. Neither the OpenZFS log nor the arena witness is a
substitute for the final settled measurement.

The arms used identical preallocated 2 GiB virtio images and partitions
with `cache=none` in Linux 7.3.8 guests. OpenZFS occupied the partition
directly with 4 KiB sectors, 128 KiB records, `sync=standard`, and both
atime and compression off. The arena occupied a preallocated regular
file on ext4 over that partition. This matches the application and
virtual device settings; it does not isolate the cost of ext4 or FUSE.
The cold guest verified exact output names, both bodies, and retained
seed bytes in each arm. OpenZFS also passed a scrub. The arena has no
production scrub here and the trial did not interrupt device power.

The device wrote nearly the same number of sectors in buffered arena
and OpenZFS, but flushed almost twice as often. Time arena staging,
member barriers, closure verification and normal-copy publication
separately before changing their order or durability guarantees. Use
the same workload for the next comparison, including the eager control.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Fixture and nine rows, `experiment/matched-arena-mixed-syncfs` | `73de2cd77208b68e7688b65266cc6aadb06db94e` |
| `validation/mounted-overwrite-arena/matched/results.jsonl` | `86e4814f25967e0b6137092c7463a3077ca9d042fca36ee6dfbc1b6abba77f7d` |
| One-turn smoke including pre-teardown selector | `8e95576a3f507f25c369641144387770d576ef9d38487d9c56d8ad4e01d8350f` |
| Three-round matrix log | `43e2f8c2ff7a830d1bc929eb8190af44d08a5a9436a036ef5f06571fbfbd42f1` |
| Linux kernel | `a9d8578df1827a2ba6242de2215a51eda699452011272c0b412758b37779a56f` |

##### Attribute the mixed arena barrier

The witness and normal-copy `fdatasync` calls took 78% of the traced
application `syncfs` time. The larger wait followed the witness write,
which also seals the staged metadata and both bodies. Exact readback of
those pages and bodies averaged 2.07 ms. The host WRITE service placed
the bodies without a durability wait; the application paid 53.62 ms per
turn across the two writes. That time includes handoffs and scheduling,
not just the worker's CPU or its positioned write.

Four alternating pairs ran the same buffered binary with tracing off
and on. Each run did 64 turns; a fresh guest checked all names, both
bodies and the retained seed after clean export. Each run advanced 64
selections, wrote 39,112 sectors and issued 154–155 device flushes. Tracing
increased settled time in all four pairs, by 12% to 111%. Timings below
locate waits rather than estimate untraced costs or the speedup from
removing work. Intervals include descheduling. They do not split ext4,
the virtio block layer and the underlying device inside a syscall.

| Interval | Mean per traced turn (ms) | Median (ms) |
| --- | ---: | ---: |
| Application `syncfs` | 79.03 | 45.60 |
| Witness `fdatasync` | 47.14 | 17.25 |
| Normal copies `fdatasync` | 14.53 | 7.67 |
| Both member flushes, paired within each turn | 61.66 | 29.59 |
| Both ordinary `pwrite` calls | 53.62 | 36.34 |

Keep both persistence boundaries. The [raw-member control](#compare-the-same-two-barriers-on-a-raw-member)
changes the backing without changing publication. Do not treat the
traced writes or flush counts as a physical loss test.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Fixture, eight rows and phase summary, `experiment/arena-mixed-latency` | `079a2eb91ed16a17921462c12acd4868165122c0` |
| `validation/mounted-overwrite-arena/matched/phase-results.jsonl` | `0c5cb4c542cb2479f6738c85254ac9261caacd1cfdb9331c92d5079265bc6cd5` |
| `validation/mounted-overwrite-arena/matched/phase-durations.json` | `a27c7a6f22dbeb796b163a49025b0f4807d654b4435ac29c320f64a05a097863` |
| Paired matrix log | `dc30bbb27ba54a2cdb617c64898db5b98eaae4ac1c0b086d751453ab4f5afd19` |

##### Compare the same two barriers on a raw member

Removing ext4 cut device flushes from 154 to 128, but the raw arena
was slower than the ext4-backed arena in all three untraced rounds.
OpenZFS led both. Removing the backing filesystem alone did not close
this gap. Device flush counts do not explain the latency on their own.

Both arena arms used the same buffered binary, eight data grains and
unchanged publication order. The raw partition matched the 69,468,160
bytes of the ext4-backed arena file. The ext4 and OpenZFS partitions
were larger. All virtual disks were preallocated 2 GiB images with
`cache=none` on the same Linux 7.3.8 guest setup. This compares the
arena at identical usable geometry. OpenZFS matched the application,
virtual device and sync boundary, not the arena's usable occupancy.
Each arm ran 64 turns in every rotating round and settled through export.

| Median across three runs | Arena on ext4 | Arena on raw | OpenZFS |
| --- | ---: | ---: | ---: |
| Settled throughput (MiB/s) | 4.209 | 3.123 | 5.689 |
| Settled time (s) | 3.802 | 5.123 | 2.813 |
| Turn p95 (ms) | 176.65 | 272.24 | 86.31 |
| `syncfs` p95 (ms) | 119.60 | 153.94 | 75.55 |
| Sectors written (512 B) | 39,112 | 38,528 | 38,944 |
| Device flushes | 154 | 128 | 80 |

Fresh guests verified all names, the two complete live bodies, and
retained seed bytes after each run. OpenZFS also passed scrub. Raw
process cuts left normal/normal/witness generations 3/3/4 after the
witness flush and 4/3/4 after the first normal copy. Fresh recovery
returned the complete old or new turn respectively. A damaged selected
root refused import without changing the image. The default binary also
refused the valid raw member without changing it. The cut harness saves
the observed process-cut image before booting a fresh guest; it does not
establish what the first normal write survives on power loss.

Keep the raw path off the product branch. Use the existing two barriers
until a member-interface or publication change meets the same recovery
contract. The raw test removes one layer, but does not attribute the
remaining time to either barrier or to the host WRITE round trip.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Fixture and results, `experiment/arena-mixed-raw` | `a91a14f09fd888d38fbe991d09324c1fd0e7785c` |
| `validation/mounted-overwrite-arena/matched/raw-results.jsonl` | `6048e49b7a3defb7ee8a083d6694ea83e6ec480fc5a931e8b4df7fc75dc1e633` |
| Matrix log | `935a813d848382c9c26eed76416fe79442e120d0e5a85f11a662f065ebdfaa13` |
| Mounted cut and refusal log | `9be736fc6c3e5dc8c32622d0b1bf6a0d336690a680a0ab2b43c3fcc5e54847eb` |

##### Fund four distinct writes in one cut

Four grants cut the number of publications in half and removed all
application retries in this workload. Median settled throughput improved
31%, but the wider cut moved more work into `syncfs` and still trailed
OpenZFS. Do not treat a larger window as a substitute for reducing the
cost of a selected cut.

The disposable carrier kept the two-grant default. In both arena arms
one Pool owner held the publisher and charged each write one whole grain,
one retirement row, and up to 64 metadata pages. The four-grant arm spent
at most 512 KiB on accepted body inputs. Both used the same five host
WRITE workers with at most four jobs from one Pool. An explicit barrier
closed the grants already admitted; no timer waited for more writers.
Verification of the full group still ran between the two persistence waits.

We rotated three rounds on the same Linux 7.3.8 guest setup. Each of the
64 turns made one 255-byte directory, released four client threads to
write one 128 KiB body each on held descriptors, joined the writes, and
called `syncfs`. Time goes through export. Both arena arms used 16 grains
in the ext4 backing file. OpenZFS 2.4.5 used the virtual member directly;
this matches the application and sync boundary, not the storage layout.

| Median across three four-writer runs | Two grants | Four grants | OpenZFS |
| --- | ---: | ---: | ---: |
| Settled throughput (MiB/s) | 3.142 | 4.127 | 9.996 |
| Turn p95 (ms) | 353.43 | 329.79 | 87.75 |
| Write phase p95 (ms) | 249.52 | 96.80 | 9.47 |
| `syncfs` p95 (ms) | 112.96 | 245.20 | 85.28 |
| Sectors written (512 B) | 76,400 | 71,912 | 72,360 |
| Device flushes | 285 | 154 | 80 |
| Arena selections | 128 | 64 | — |

The two-grant arm retried 2,406 to 3,275 writes per run after `EAGAIN`;
those retries count in wall time. It had already selected the first pair
when `syncfs` arrived, so its barrier latency excludes that selection.
The four-grant arm was faster in each round despite higher barrier p95
in each round. With one active writer, both arena modes selected exactly
64 times and neither retried. Median settled rates were 1.49 and
1.70 MiB/s, with barrier p95 of 106 and 109 ms; the paired timings varied.
The selector count establishes no fill requirement, not a latency bound.

All 18 runs reopened in fresh guests with exact live names, modes and
bytes, and with exact original retained bytes. OpenZFS also passed scrub.
At the four-grant witness cut, selectors 3/3/4 recovered the entire old
turn. After the first normal copy, 4/3/4 recovered the entire new turn.
In both cuts the blocked `syncfs` failed when the owner was killed. These
are process cuts, not tests of power loss. A separate Linux test refused
the fourth grant with one page missing; after funding it, damage to its
body fenced the entire cut and cold import chose the unchanged predecessor.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Runtime and fixture, `experiment/arena-four-grant-cut` | `4519b043b0b4b9c44121f4d60d48b469245f7af2` |
| `validation/mounted-overwrite-arena/matched/four-grant-results.jsonl` | `00b643ccb7e0463d85ff39a092ebbf760e2bcfa1ad176e3beb99382dd99ec18a` |
| Mounted process cut log | `4b94356351904c8606eb4146d4bc78e6ceb2b0d25318bf422b2845dc73baa249` |
| Linux arena tests | `1b57ad8632094ea264c755c2f295126ad8c8c5d92d68fee8da99d2d308c6e7fb` |
| Rocq `ArenaFourGrantCut` and `ArenaPublicationCuts` | `87696c04fea9fc5d85183a5c6b8c26d7ef7026cd2285f9c336d37ad7c4114cd2` |

##### Place one successor outside a sealed cut

The four-grant control rejects ordinary writes while the buffered cut
publishes. The prototype lets one disjoint overwrite reach the shared
WRITE lane if the old cut already owns all dependencies of the waiting
syncs and the successor fits the existing grain, page, row and WRITE
slot budgets. It does not add a queue or grow the cut. The old cut
still owns the only publisher and uses the same two barriers. A
successor cannot return bytes or acknowledge WRITE before collection of
the old cut. A later sync can cover the successor.

On disposable Linux FUSE, the matched control returned `EAGAIN` for the
second write while the first `syncfs` held the witness. The prototype
sent the second write to its worker during the hold. A same-inode
write and an additional successor were refused; the second file did
not return either version while the write was held. Releasing only the
old publisher completed the first `syncfs` at generation 4 while the
second write stayed held. After releasing it, a later `syncfs` selected
generation 5. Both arms reopened with both exact edits and all retained
seed grains.

In a separate process cut, the successor completed its member write
while the selector copies were 3/3/4. Both clients failed after owner
loss. Cold reopen returned all four old files and the retained seed
bytes. The guest kernel and backing cache survived; this is not a
power-loss test. The matched control and ordering trials used the same
binary with different mount options. Held trials prove ordering, not
speed. Compare successive cuts with useful work offered across the
barrier, include final settlement, and keep the lone-writer and fully
charged cut as negative controls. The runtime remains experimental.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Runtime and fixture, `experiment/arena-one-successor` | `27472af643178f95dc77671298c10d7e8cf87e54` |
| Runtime | `9b1bbb2e86093f2aa7cddd3e8a9156360f6c3c3f` |
| Linux arena mount | `0a686b8acb64299551d6d34103b78ca089990203b8d8d1266f3a68e9d0d96609` |
| Mounted control, ordering and process cut | `b54e8ff9449bacb4d60d07bc3a499bb5aed4c48b873fe7e0be7c6e11087aaad1` |
| Rocq `ArenaSuccessorCut`, compiled and checked | `fff22885420b155386de0ada66ac55fea6d0d13ff197423b96ebde5983972407` |

##### Trim one selected free grain without waiting in foreground

A separate host TRIM lane punched a retired 128 KiB grain on a
preallocated ext4 arena member. The Pool first selected and verified the
free transition, then withheld the grain from its allocator. It left at
least one grain available for writes. The worker received the member and
an exact import claim, with no payload buffer, selector or allocation
rights. The Pool did not add a persistence barrier or wait for trim in
`syncfs`. An exact terminal response returned the grain to the allocator;
a missing response kept it unavailable for the rest of that import.

All three arms used the disposable FUSE arena on Linux 7.3.8. The fixture
held the trim worker at its first member label read, after it took import
custody and before hole punch. In each arm, a disjoint mounted `pwrite`
and `syncfs` finished and reads returned the expected bytes before release.
The fixture unlinked the listener pathname after the hold to isolate one
accepted job; the already connected service kept its custody.

| Arm | Observed result |
| --- | --- |
| Release with owner alive | Grain read as zero and the backing file released 256 blocks of 512 bytes. Both neighboring grains matched. The next overwrite reused the exact grain. |
| Kill owner before release | A replacement mount refused while the trim worker held the import record. After the worker released custody, the replacement mounted and reused the same grain. |
| Kill worker before punch | The owner received no terminal status. The next overwrite synced at a different grain, and the original retired bytes were unchanged. |

All three cold boots verified all four live files and the retained seed
bytes. The same binaries passed the three held-successor controls with
trim disabled, including the witness-only process cut. The checked model
covers the reservation transition, not Linux syscall lifetime or Rust
refinement. The worker-death arm kills before the syscall; it does not
establish fencing across a kernel/device crash, physical discard, or a
power cut. This is a correctness test, not a foreground latency or
capacity comparison. Leave the runtime experimental. Qualification still
needs uninstrumented trim, spare-space pressure, and a matched
foreground comparison with and without maintenance.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Rocq transition model | `ee3c5c6636e5bdd402f689fb6b8fdf7cc6ba2d9e` |
| Experimental runtime | `e3987a60f70def4bcbbb59863eeb80c5fcad536b` |
| Mounted fixture, `matched/run.py --mode trim --active 4` | `3587458b38e5f299d29c1fe1c69d44b9fe52d7b8` |
| Linux mount executable | `eda00100ef15c3eac264ad7c6a1cd7388ec684652a501674122cbca4e89e6c93` |
| Linux host executable | `33bb5aca4fa009f32d6b569bc323282508e404b160c0d43a517bd8bb05d4abc7` |
| Trim run summary | `25cfa62e1a4bd1fb49afac21adb931fda677932d5311540e611834d5b8695f54` |
| Trim-disabled regression summary | `c688e54569d88527bc5592f38a70391aa085ec2197530049006b237582aa048c` |

###### Share the trim service across Pool owners

Three independent FUSE owners used three preallocated member files on the
same disposable ext4 filesystem. They used the same host READ, WRITE and
TRIM listeners. The fixture held Pool A and Pool B inside TRIM, after each
took a distinct import claim and before either issued a hole punch. Pool C
then retired the same grain number on its own member. Only the host TRIM
limit changed between arms; the per-Pool limit was one in both.

| TRIM slots | Pool C before either hold was released |
| --- | --- |
| 2 | Received a terminal refusal. Its old physical bytes remained intact, and the next mounted write reused its returned grain. |
| 3 | Punched the exact 128 KiB range before the next write reused that grain. |

All three Pools completed an ordinary separate-file `pwrite` and `syncfs`
and read the exact resulting bytes while the two holds remained. After
release, A and B punched their grains. Both arms reopened all three Pools
cold and checked every live file, the retained seed data, and the physical
state of the three target grains. This identifies shared host admission by
its effect on real mounted work. It does not measure throughput, exercise
more than one offer from a single Pool, or qualify raw device trim. The
runtime is unchanged and remains experimental.
The same fixture also reran release, owner death and worker death with
one Pool. It now samples allocation after the worker drops custody, so
reading zeros cannot race an earlier block-count sample.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Fixture, `matched/run.py --mode trim-sharing --active 4` | `aa0c8a559572085256aeebfd6f6e665850dcdb5c` |
| Full/spare run summary | `1d86d6318e0efbdaf461de270c67f79ec9275eed9018620a0404c83366fac620` |
| Single-Pool regression summary | `a35a265830ef7afa4680ee17eea24d02f697ed6d370d872d9a08978b456b5f96` |

##### Offer the successor without holding publication

A separate unheld census found that 32 of 32 later writes reached the
shared WRITE worker's positioned write before the first `syncfs`
returned. Two of 32 did so with the feature off: publication can finish
before the caller receives its sync reply. The census uses application
and worker timestamps, not the exact internal cut boundary. The held
trial establishes that boundary. In the nine uninstrumented timing
runs, the client offered the later write during the first `syncfs` in
all 32 turns per arm. The two arena modes advanced 64 selections each
and ended with the same four free, four live and eight retired grains.
The successor removed 314–925 `EAGAIN` retries per control run but did
not remove a durability wait.

Each turn overwrote the first 128 KiB file and called `syncfs`. A
second thread offered a disjoint 128 KiB overwrite 1 ms after the start
gate. The caller joined both operations before the second `syncfs`.
Timing includes close and final settlement. The arms rotated on the same
Linux 7.3.8 nested fixture and equal virtio device geometry. OpenZFS
2.4.5 used `sync=standard`, 128 KiB records and compression off. It
matched the application work and sync calls, not arena usable capacity.

The three rounds exceeded the trial's original absolute steal limit.
The successor delivered 26% to 74% less throughput than OpenZFS.
In two rounds OpenZFS led despite 1.62 and 3.02 percentage points more
steal. The third round had a 9.04-point imbalance against the successor.
OpenZFS led on this workload. The earlier series does not estimate the
size of the gap on an unloaded host.

The successor's throughput relative to the four-grant control changed
by +102%, +6%, and −61%. Its steal difference was −7.37, −3.60, and
+10.81 percentage points. Those arms do not establish a repeatable gain
from early placement. Steal is measured over the outer guest, so it
cannot be used to adjust the application's I/O wait or selector timings.

| Observed range | Four grants | One successor | OpenZFS |
| --- | ---: | ---: | ---: |
| Settled MiB/s | 1.93–3.88 | 1.17–4.11 | 4.45–5.80 |
| First `syncfs` p95 (ms) | 48.5–185.2 | 55.6–321.4 | 48.4–88.1 |
| Second `syncfs` p95 (ms) | 42.2–224.7 | 37.7–151.5 | 23.0–30.5 |
| Virtio flushes | 148 | 149–150 | 77–79 |

We reran the exact fixture and binaries with the idle CPU burner paused
on the benchmark host. We restarted the burner immediately afterward and
all 16 idle workers returned. The table gives throughput in MiB/s and the
outer guest's steal over each live boot, not over the inner timing interval.

| Order | Four grants | One successor | OpenZFS | Steal (four / successor / ZFS) |
| --- | ---: | ---: | ---: | --- |
| Four, successor, ZFS | 13.32 | 17.79 | 8.04 | 4.35% / 0.73% / 13.16% |
| Successor, ZFS, four | 17.71 | 15.87 | 19.02 | 0.09% / 3.68% / 3.29% |
| ZFS, four, successor | 18.25 | 20.63 | 23.83 | 0.15% / 0.05% / 0.21% |

The successor trailed OpenZFS by 16.5% and 13.4% in the two rounds
with similar steal. It led in the first round, when OpenZFS steal was
12.43 percentage points higher. Against four grants the successor was
33.6% faster, 10.4% slower, then 13.1% faster. It eliminated retries
in all three rounds, but did not cut persistence work: 150 virtio
flushes versus 148 for four grants and 76–80 for OpenZFS. The census
with matched steal placed all 32 successors early, versus zero in the
control, while delivering 3.5% lower throughput. Early placement is
real; a durable throughput win remains unproven.

All 15 runs in each series reopened byte-exact in a fresh guest,
including retained seed bytes and exact directory contents. OpenZFS
passed scrub. The one-file and four-file controls offered no successor.
They made one selection per turn in both modes and had no retries. Leave
the runtime experimental. Use repeated same-build controls to price the
successor and treat the two-barrier cost independently of admission
retries. Do not grow the window based on this result.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Fixture and rows, `experiment/arena-successor-pipeline` | `1a0ea33e24cb221a175757f912b18c16c14ee984` |
| `validation/mounted-overwrite-arena/matched/successor-pipeline-results.jsonl` | `413be40e8231dbb6ccd30e51648dbcc260747f058cd756fea09244cba5d77f91` |
| Original matched matrix log | `3547aa528e5eaaeb01b949b2cce72692fc70b04ed5a9bef2c85c2d860fe7befb` |
| Matched rerun with idle burner paused | `b27f128491043a33a3d4ff3d2df7873ed1a3affeb1b276690492233d81f9686a` |
| Burner pause and restore record | `278b61195b1b2281554456ebbaec905efd23bc7e01e5c64f3458642c7c803138` |

##### Count overlap at the final member flush

The successor's 128 KiB write returned from the shared WRITE worker's
`pwrite` before the older cut entered its final `fdatasync` in 83 of 96
turns. With the successor mode off, all 96 writes completed after that
flush. The trace stops at the syscall boundary. It does not show when
the Pool owner collected the placement receipt or had a complete set
of successor metadata ready to write.

| Pair order | Four grants: before / during / after | One successor: before / during / after |
| --- | ---: | ---: |
| Four then successor | 0 / 0 / 32 | 25 / 7 / 0 |
| Successor then four | 0 / 0 / 32 | 29 / 3 / 0 |
| Four then successor | 0 / 0 / 32 | 29 / 3 / 0 |

The fixture reused the previous binaries and workload on disposable
Linux 7.3.8, with the idle burner paused for both arms. It independently
matched each pair of normal flushes to the application's two `syncfs`
calls and excluded the earlier mount epoch. Each run advanced 64
selections, issued 148 or 150 virtio flushes, and reopened the live and
retained bytes exactly in a fresh guest. This instrumented run counts
opportunities. It neither measures a speedup nor cuts power.

Keep both persistence barriers with this selector format. Staging one
candidate's unreferenced data or metadata alongside the current normal
copies does not make that candidate selectable. The single witness slot
is different. Suppose the member holds generation G in both normals
and G+1 in the witness. If the G+2 witness persists before either G+1
normal, recovery sees a gap of two and refuses despite the intact G
normals. Keeping the old witness through the next reply is also unsafe:
a later loss of both normals can expose the older generation. Writing
both normals and the witness together allows all three copies to tear
in one cut. Saving a flush needs a different recovery representation
or a backing interface that enforces the missing dependency; earlier
body placement alone does not provide either.

The [selector model](../../proofs/local-root/ArenaSharedFlush.v) checks
the old-or-new cut and the early or stale witness cases. It
assumes the existing identity and predecessor checks and is not a
proof of the backing device or of the Rust implementation. For a new
publication protocol, require exact predecessor or successor recovery
at every unacknowledged cut, recovery of the acknowledged successor
from any surviving choice, and refusal if that choice's closure is
missing. Fund the successor's receipts, metadata pages and pins before
staging it. A lone `fsync` must not wait for a successor. Compare flushes,
settled throughput and p95 on identical calls and occupancy before
claiming a benefit.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Matched census fixture, `experiment/arena-shared-flush-census` | `d67fb829bc514c37c7d184d2f677ca6f8ab97ab5` |
| Six mounted census runs | `b722bea4ddf4c7ae9fba87166ee753e93753d72af7d0d254aafd8db46370ec17` |
| Live and cold guest consoles | `bac99a10e2a5783b00e92d28c715b2c837967df47c38a8269b960027088cd3b2` |
| Rocq compile and kernel check | `b8d2e7bcb319e994e2e9384ae757f3202b70123e2c13e51c2d3342d470b51192` |

##### Build the final allocation leaf once

On the experimental sparse arena, one overwrite called the physical
point editor twice. The second call verified the staged intermediate
leaf, then replaced it. The publisher already excluded that intermediate
page from writes and readback. The trial checks the exact old row and
requires the new grain to be absent in one authenticated input leaf.
It packs the final rows using the same split rules. Interior roots use
both original edits. Slot and sequence reservations, selected retirement
checks, member readback and the two persistence barriers stay in place.

Each build completed 146 aligned overwrites with `fsync()` on a fresh
262,144-grain sparse member. The selected allocation maps matched after
each write. The root used one fewer sequence number on the first 30
turns and the split turn, and the same number on the 115 interior turns.
Each publication starts at a reserved sequence interval, so this counts
staged encodes per turn, not writes or flushes saved. Both builds ended
with 128 rows on eight pages, reopened with exact live and retained bytes,
and refused a damaged selected physical root. The separate mounted
fault suite checked witness and first-normal cuts, same-mount work while
WRITE or publication stalled, and cross-Pool progress. These are Linux
process cuts on file-backed media, not power-loss tests.

The uninstrumented comparison used the same compiler, 32-grain members,
and 256 whole 128 KiB overwrites with `fsync()` per run. Each row gives
the arms in execution order. All 12 runs reopened with exact live and
retained bytes. The idle burner was stopped only for this measurement
window; the controller verified restoration of all 16 workers.

| Run order | Throughput (MiB/s) | Per-write p95 (ms) | Guest CPU steal (%) |
| --- | ---: | ---: | ---: |
| Stock, direct | 31.28 / 30.81 | 4.832 / 5.183 | 0.18 / 0.17 |
| Direct, stock | 30.63 / 31.27 | 4.889 / 5.166 | 0.17 / 0.18 |
| Stock, stock | 30.41 / 32.73 | 5.485 / 4.972 | 0.34 / 0.00 |
| Direct, direct | 32.74 / 32.56 | 4.860 / 5.043 | 0.19 / 0.00 |
| Direct, stock | 32.73 / 32.63 | 4.724 / 4.842 | 0.00 / 0.37 |
| Stock, direct | 32.58 / 32.18 | 4.943 / 4.808 | 0.00 / 0.18 |

Throughput changed by −2.05% to +0.32% across the mixed pairs. The
stock-versus-stock pair differed by 7.65%. Tail latency moved in both
directions. Keep the runtime experimental. This saves an in-memory
encode, not a member write or persistence wait. It did not repeatably
improve the mounted workload and does not qualify against OpenZFS.

[ArenaPhysicalLeaf.v](../../proofs/local-root/ArenaPhysicalLeaf.v) checks
exact row-map equivalence and preservation of unrelated rows after
authentication; it does not model page packing or durability.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Stock sparse arena | `470e07d6eab60eef159e4ce18a3ad18253e60e6d` |
| Runtime on `experiment/arena-direct-physical-leaf` | `90b59a54879ea081eab6cd4d0e95baf86ecddf09` |
| Exact candidate build and fixture | `8ca46ae62302b135254bd734fa2c4c8a09f92f75` |
| Mounted allocation census and fault suite | `34aadd053dc355e6714d275b7a88d9f76fe54f6376db749898338afdc06ca1b4` |
| Paired timing runs | `a464d10227b7b80aa47d700bea13b8e247a73bb3890f4acad60d664f6827eb34` |
| Focused Linux tests, 24 passed and two ignored | `45600da8e2a70fc40b46d154c9c01b43686d2e28c56c18a3662218a6bbe3d94e` |
| Rocq compile and kernel check | `14959243dace5a7ac5cbaa869344d9a18acd284c93acfcce7d3a164cb85a1c78` |

#### Replace a pending same-range overwrite before placing it

The early-reply arena still placed and selected each overwrite. The
checkpoint group shared waits only when two distinct inodes were ready.
Neither removes durable work for repeated writes to one range between
barriers. Test that case by keeping one replaceable value in the owner
until the first durability boundary. A workload that calls `fsync`
after every WRITE still needs one durable turn per WRITE. This trial
will not reduce its publication count.

Use the disposable compact mount at `be519b616` as the control. Its
FUSE `write` validates shape and submits a physical placement before it
can answer. `Reader::submit_write` chooses free grains and births, hashes
the bytes and sends a sealed buffer to the shared WRITE service. The
publisher verifies the placed bytes and metadata between the existing two
barriers. `fsync` and `flush` share the mount's completion path. They do
not currently capture a value that has yet to reach the broker.

Start with ordinary, non-append writes of one whole aligned grain to
one existing inode at a fixed offset. Qualify request-time synchronous
flags as well as open flags. Keep application `O_DIRECT`, synchronous
writes, partial writes and namespace changes on their old path when the
slot is empty; if they would overlap accepted dirty state, settle that
state or refuse before doing work. The initial fixture may refuse other
writes in that Pool while the slot is occupied. No new media format,
per-mount worker, kernel writeback-cache mode or idle batching delay.

1. Before accepting the first value, charge one 128 KiB overlay and a
   completion entry and reserve the right to finish one ordinary singleton
   publication. The owner must back this right with a free destination,
   exact edit capacity and a funded fold if one is due. Keep competing
   mutations from spending that capacity. Do not assign a physical birth,
   hold a shared worker or create a broker offer yet. A subsequent whole
   overwrite to the same range replaces the buffer in place and changes
   the live revision without adding any of those charges.
2. A new read of the accepted range sees that value. Do not admit the
   first overwrite while an old read of that inode is in flight. While
   the slot is dirty or frozen, read its value until exact collection.
   Other eligible media reads still use the host READ service.
3. The first covering `fsync`, `fdatasync` or dirty `FLUSH` freezes the
   exact owner epoch, inode, range, revision and value. Stop replacement
   for that range. Submit the frozen bytes to the existing shared WRITE
   lane, using the original publisher and both barriers. Debit the overlay,
   the outbound sealed copy and the worker's existing scratch separately
   while they overlap. A bounded attached waiter gets success only after
   the owner collects the exact selected result. `RELEASE` does not drop
   the accepted value or answer a barrier. Clean drain must settle the slot
   or return an error.
4. A typed clean refusal preserves the latest live value and its debit;
   the covering barrier reports the error and can retry the same value.
   A stale or uncertain completion fences the owner. It must not restore
   older bytes to the live view or authorize reuse. Cold recovery uses
   only the existing selectors, regardless of the live revision. Before
   any selector write, an owner cut must recover the predecessor. After
   a successful covering barrier, it must recover the exact frozen value.

[CompactOverwriteCut.v](../../proofs/local-root/CompactOverwriteCut.v)
checks the one-slot state transitions. It assumes backed credit and an
exact completion from the existing publisher. It proves neither funding
nor live FUSE ordering and does not model device failure. The mutation
that acknowledged a replacement but kept the prior value failed the
visibility proof. Rocq compile and kernel check log SHA-256:
`3968114d94badc9d447adbfd9e44029f72007abd2e3d53ddcf13538dee921f18`.

Require three different values to return from real mounted writes before
placement, each readable through another handle. Hold the frozen write at
the publisher and exercise an overlapping write, a dirty close, explicit
sync, and progress on a second Pool using the same lanes. Test clean
broker refusal against post-write uncertainty, owner loss before selection
and after successful barriers, and exact retained bytes after cold reopen.
Check `O_DSYNC` and request-time synchronous flags against the old path.

For timing, compare one-write and eight-write cuts, each with a no-reuse
control. Use an ordinary application open in each matched arm and keep
application-direct results separate. In a barrier-free same-range prefix
of eight writes, expect one placement and two waits instead of eight
placements and sixteen waits; measure through sync, all closes and drain.
Report pressure, allocation, exact reopen and media traffic. Compare the
whole workload with standard OpenZFS on the same backing, with matched
usable occupancy. Reject a result that just defers work, harms the
single-write control, or substitutes fewer writes at the application.
The ordinary raw mount and its separate replay trial are outside this
experiment.

**The one-slot mounted trial passed its first six cases.** Three ordinary
writes returned from the same handle. A second handle read each exact
value without closing, and neither the selector nor the free destination
changed before the barrier. A process cut before the barrier recovered
the old bytes. A cut after `fsync`, dirty close, or `O_DSYNC` recovered
the exact final bytes. The retained grains stayed unchanged.

While the first Pool waited at its publisher, a second Pool completed a
write and `fsync` on the same host service. In a separate case a witness
sync error returned `EIO` and left the predecessor selected. These cases
use the fixed `beta` range on disposable Linux, not ordinary Pool mount
routing. They do not measure throughput or check power loss, all
synchronous flag combinations, pressure, or node-wide overlay admission.
Keep the runtime on `experiment/compact-overwrite-cut` pending those gates.

##### Replacement reduced durable work only when writes shared a cut

All 36 mounted samples reopened with exact live and retained contents.
One client issued 192 timed 128 KiB overwrites to `beta`, with ordinary
application opens. Each workload used three rotated runs of the same
compact binary with the switch off and on, plus OpenZFS `sync=standard`.
Timing includes covering syncs and the final close. OpenZFS used a
file-backed vdev of the same member length on the dedicated ext4 disk.
Usable space was not matched: compact had 7.5 and 31.5 MiB of effective
headroom; OpenZFS reported about 31 and 39 MiB available, respectively.

| Grains | Writes per `fsync` | Compact MiB/s | Replacement MiB/s | OpenZFS MiB/s | Compact publications, off / on |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 64 | 1 | 33.01 | 32.44 | 35.93 | 192 / 192 |
| 256 | 1 | 33.04 | 31.29 | 35.40 | 192 / 192 |
| 64 | 8 | 33.34 | 185.00 | 268.47 | 192 / 24 |
| 256 | 8 | 26.21 | 137.77 | 192.56 | 192 / 24 |

At eight writes per sync, compact replacement reduced the guest's
counted flushes from 384 to 48 and write sectors from 55,872 to 7,304
at both sizes. OpenZFS counted 24 flushes and 7,104 write sectors. At
one write per sync, the replacement path moved most of the wait from
`pwrite` to `fsync` and reduced no member work. Its median throughput
was lower at both sizes. Keep the experiment off `master`. The result
supports removing superseded writes before placement; it does not
address the cost of the remaining durable turn. The switch-off mounted
suite also passed six existing recovery and progress cases.


| Mounted replacement evidence | Revision or SHA-256 |
| --- | --- |
| Runtime and fixture | `4e57a9da3521023f46fa09925b497464a64424ba` |
| Linux release build log | `affca5393328a5c0d284fa37006a29247a7ee4029503bc6c1fa78ef91d2ebbd2` |
| Six mounted cases | `4b235dad60d01844d837b7e85c04acab5d1d1c5b5ac7a393216673a4ee2282eb` |
| Matched workload harness | `74cfb543237daae385a8bf494eb9e453ba9168a3` |
| Complete matched samples | `2e11d92cb8f1afb22d5138b5910724e67d6479bd3def6a47f5a8304198126da0` |
| Switch-off recovery and progress | `331a7928bf632518507457ecb55a415610e154f0c2beb156c791454b2f157414` |

##### Ordinary buffering already collapses the same range

The ordinary local FUSE mount already merges superseded writes before
placement in this workload. `write_open_handle` feeds the file's existing
`WriteBuffer`. File sync materializes the dirty bytes and publishes the
selected root. The compact trial's switch-off path placed each write and
is not an ordinary-mount baseline.

The [mounted census](../../validation/mounted-ready-file-sync/overwrite.py)
ran on three fresh 256 MiB singleton loop members on Linux
`7.0.0-44-generic`. A normal application file handle overwrote one existing
128 KiB range with distinct values. Each run alternated one and eight
writes per explicit sync, four turns each. One run reversed the order.
The recorder checked the actual FUSE WRITE and FSYNC sequence and all three
selector writes for each chosen generation. Member counters came from the
dedicated loop device, so they also count I/O outside the traced libc calls.

| Application writes per `fsync()` | Syncs | Member write bytes / flushes before sync | Member write I/Os / KiB / flushes during sync | Selected generations per sync |
| ---: | ---: | ---: | ---: | ---: |
| 1 | 12 | 0 / 0 | 7 / 164–168 / 3 | 1 |
| 8 | 12 | 0 / 0 | 7 / 164–168 / 3 | 1 |

A second handle read each acknowledged final value. After the last sync,
the harness killed the owner before closing the writer. Each fresh
read-only owner recovered the exact file and guard. Snapshot extraction
through that owner returned the exact pre-test file. These are owner cuts,
not power-loss tests. The private mount runtime ran without RAM read-cache
retention. The census includes no timings, OpenZFS comparison, pressure
sweep, or claim about other write shapes.

Do not add another same-range overlay to the ordinary path for this case.
The [flush attribution below](#attribute-the-three-ordinary-overwrite-flushes)
identifies the work that remains inside `fsync()`.

| Ordinary census evidence | Revision or SHA-256 |
| --- | --- |
| Unchanged runtime source | `c8a5d93649b35315296b1c6cbf25c43127446727` |
| Linux `tidefsctl` | `f4bd8f299b1e4d43e772cbe8f3592904cc133e8946a8b91bd0032fc35f9bc6c0` |
| Runner | `093d3c8ed6e5b810919ab5b40d51f9840cfa4b50c3d4a7283a324f9bac88ca3d` |
| Selector recorder | `7c900f5f034bc5f19387cb9529d0b9329deece29fd7150772d43c0f36fe60ee5` |
| All 24 qualified turns and three cold checks | `39d7ba5f1f3858163e4e9fe07140f80029ec6d690ebc77030b7e39b4dee5f630` |

##### Attribute the three ordinary overwrite flushes

All 24 mounted file syncs issued the same three member calls. Linux
loop counters gave three flushes during each `fsync()` and none during
its preceding writes. The diagnostic labeled the existing syscall
sites and matched their monotonic intervals to each application sync.
All three calls used the same member descriptor within each turn.

| Order | Site | What the call seals |
| ---: | --- | --- |
| 1 | `sync_prepublication_batch` | The content batch, its placement receipts and manifest, and the append terminator. The Pool checks the placed records before using them to build the successor closure. |
| 2 | `sync_raw_checkpoint_with_receipt_witness` | The prepared root records and the disjoint successor witness. Both normal selector copies still name the predecessor. |
| 3 | `WrittenWitness::execute` with a prepared witness | The two updated normal selector copies. The Store reads all three copies back before it installs the verified choice. |

There was no additional final member flush in these turns. The
[shipped scoped file barrier reuse](../../validation/performance/hosted-singleton/NATIVE-SCOPED-FILE-SYNC.md#shipped-retest)
checks the same selected receipt and clean Store after the commit tail.
Its fallback is still necessary when the conditions for reuse do not
hold. This census does not cover `fdatasync`, mirrors, span transitions,
or busy Store states.

The diagnostic reran the same one-write and eight-write workloads on
three fresh loop members. Each turn completed one exact three-copy
selection. After each owner cut, read-only import recovered the live
file and guard, and snapshot extraction recovered the retained bytes.
The logging build did not change syscall ordering, retries, or the disk
format. No barriers were removed, and the run is neither a performance
comparison nor a power-loss qualification.

Dropping the first call from the existing sequence would treat staged
placement receipts as already sealed. A two-flush path would have to own
and verify those exact dependencies inside root prepare, then keep the
normal selector barrier. The [bounded fresh-file trial](#share-a-prepare-barrier-only-when-the-whole-file-commit-fits)
and [split overwrite trial](../../validation/performance/hosted-singleton/HOSTED-RAW-PREFIX.md#split-the-full-overwrite-pair-before-the-root-suffix)
did not meet the OpenZFS gate. Keep the existing path; do not repeat
those layouts or widen their envelope just to remove a counted call.

| Ordinary attribution evidence | Revision or SHA-256 |
| --- | --- |
| Diagnostic source on the same runtime base | `4e653f9b4a442118eb82a02001ca5e386ae9ac50` |
| Linux diagnostic CLI | `65dd624cc2971775b671783d07d35876b10fc257e7ee3b82f5c8a297d0bbd886` |
| Runner with call-site correlation | `7d7a8947c33f4e0d6b39d50d613559d7de724ccd1bc604dade9b1fad79355a41` |
| All 24 attributed turns and three cold checks | `1b62d2737dd4f6ff5665e903647390a8056811a8d667473c7bea5efdb788ba52` |




| Evidence | Revision or SHA-256 |
| --- | --- |
| Mounted phase trace on `experiment/arena-live-write` | `28d6e9f91d5172426e2966266884278ed98c371d` |
| Direct WRITE wire probe on `experiment/arena-live-write` | `899ee47c792c6877d317a643bd6a3314d3d68ca0` |
| Narrow and wide Linux wire transcript | `f25ccb06ada46ba1b52dc74280141552b40cd33d8dcdabed67048622e3e91e44` |
| Mounted candidate and tests on `experiment/arena-wide-commit` | `a2e28f9aadebf060560260d07d6df5b012921b89` |
| Six mounted wide-write cases | `03380643f3b2558f37c5fa86f4a2e98d62f983ebab814241fa067e9ce2313ecb` |
| 18 one-client comparison runs | `4bf927c719005fe8f799abfb3a87ee7188b349b340331cd153779737115a9c64` |
| Mounted candidate on `experiment/arena-wide-admission` | `a90e18f27411fa6dd4d412eefb08c3d649ad3d70` |
| Mixed admission and process-stall transcript | `9e846f0377892feed9016f0ed2a12995b16ecbb763e78651c05ea2657cacd849` |
| 18 mixed two-client comparison runs, 12 completed | `2df251c3d315c242a7c30db295b78e48a763c3144852cc8685dcbab45f994a54` |
| Split-post fault harness on `experiment/arena-split-host-post` | `955263c0790509b14a5ad3543d145244ba35621d` |
| Four-case split-post transcript, repeated byte-for-byte | `395927a33ae41c6bb79830bff48bbc9580dd08106aa0ecd04a2ba2caebb5c3df` |
| Whole-request experiment | `d20ed6d45d96c1b2ff1c81d7ba41c752ce359c24` |
| Nine mounted whole-request cases | `0cccf552797da1ff8c70f7598f7f8ac64897969b3171493c7b0b0fdd66b11220` |
| 36 whole-request comparison runs | `06708c2b4faacd64cb2418ae6a4ac2700ce9a76be87fec28e39140c7e33cd32d` |
| Correlated host phase diagnostic | `038c56f23cbab2bab80d21f166dea88c6b4e4a7e` |
| 24 run summaries with trace digests | `8329997911354567b3eb35af1fe940a92b0f32dd5495ac963beb31b3ae5726a8` |
| Mixed readiness probe | `9f88d59420ad6722220fad4c4c88f45ff6988e31` |
| 12 corrected mixed readiness run summaries | `b9f81d0808edf2025978488b42265e14ce994b9e23ce0c26f994586af659a6eb` |
| Compact checkpoint and replay model | `b72a12ac0d40c32264fb30d6a44ccb64a3da1063` |
| Rocq compile and kernel check; 14 closed results | `59c23790f64fd4e8dbbd1c6a8801a48f582933679e259fd935894ed47cdd8a60` |
| Compact file-image oracle on `experiment/arena-compact-checkpoint` | `7d598b3c9ee820157100c2f917beaec95c3ee908` |
| Linux oracle, digest-removal control and focused regressions | `20fe6cde663037611942d7ad2f90a9a1b955f73be91280b704f4acb0e70a9235` |
| Compact custody and epoch tests | `8bb78257c1b2de4e0f82f894c94dcca578f02420` |
| Linux custody tests and focused regressions | `2895fa62cc472d337b96ac68445d4e259c05747b87e533f273aa88b9de401dcd` |
| Stale-record exclusion control and restored run | `9ce3fe1f8320c23307d287ee7605347f15aa51d9018ed71c9ca5be4a3705c57f` |
| Rocq checkpoint and import custody checks | `6b7b81e9e9e6411935565ab1c384e9fc7be3d37426a327e71ddd049a612bd5f5` |
| Compact read-only mount and Linux harness | `356d41cc914b403dfcf90f6a579462c022897426` |
| Mounted Linux run, per-Pool charge control, and regressions | `b9d972c7a1ddab96f5aa937e56eb886146c13d10f3d6251a034d1cb65db09563` |
| Rocq checkpoint and mounted READ checks | `53a84fa91c301f9a3d5554ff0d8744a3dff1b23e389b1ca8e22d1559ac84e315` |
| Aligned compact WRITE and Linux recovery harness | `d6ce0cfcc68871d9920805a53192444b4d2383d8` |
| Mounted Linux cases, prepared-body check control, and regressions | `afb27d3f93c3aa4afa295a8662396435dc66555a3290a9e8ebe4b0c338c7372d` |
| Rocq checkpoint and mounted WRITE checks | `b41143a9215b0bec7c9871e15722bf31a8ebc2c6b5434851243ca7d07cc2eb7f` |
| Compact pair WRITE and Linux recovery harness | `4266fb48ac3fed32aa5f7573a997e5431b6528e7` |
| Mounted Linux cases, second-grain verification control, and regressions | `ba80c4dc40ca6987e3ff55dd8ddf0077ddd83db9a55986b374cedd1fbeb7ed6b` |
| Rocq checkpoint and whole-pair checks | `028c8f49fbae48ce3d2157c4fc70e7365ec811a36aa2f6ea05708feed1750ce6` |
| Matched compact comparison runner and seed | `71b36bb3b012473ddc8f9b73f80ae22fa85cee53` |
| Manifest for 48 clean runs, 24 trace runs, and regression evidence | `3d42fad68cc7a51752956aa2320f11004b9b14844e7d653d5ed70b35a5527bf8` |
| Compact comparison result summary | `aa3def024e31d62cd6930e34d01ec6168cc8cd1c2032063d1daee5307bccc993` |
| Mixed compact overlap runtime and mounted harness | `ef83a146d1d5a4477f4c10eb35c2cd5bbef64645` |
| Mixed runs, idle controls, and fault and proof manifest | `d3199c574f3ebb470db970cd58675413c2352bd4960c5a646f39337956134076` |
| Mixed owner and publisher trace runner | `6e4a2408f64aef3b05f3f61a26b7af0e603ce0dd` |
| Paired traced and untraced runs, build and regression manifest | `eeae93cf8b68f47c337c8bf2803e8f7c03c5b816dce979bc1305221b6d135bf9` |
| Compact mounted READ saturation harness | `af8d5b7942fc9c8987d2ffeedbabb27661bb900a` |
| Mounted Linux capacity control, regressions, and Rocq evidence manifest | `b58a6d8f8e5d4e252efc8c6917ef12ebe9fbe5ead5defac281f611e8bcc6efc8` |
| Inline intent model and mounted selector fault oracle | `cc37d380aeb9a3181a461581cfd3d783c4ebc364` |
| Mounted Linux fault and Rocq evidence manifest | `3c04b3050c566342c24ce6391109f2adbe0b98a7db4f3fae831a87e34f5e9dd7` |
| Inline cold interpreter and Linux exercises | `588072ea8b49221cf7deaedfedb19aa0ee14754b` |
| Inline cold build, file-image tests, negative control, and ext4 CLI manifest | `7a7efe70ab4f69e0ce293941e58e1df92133a012afe410153add3ae6ee79c4ae` |
| Offline inline receipt submitter and fault matrix | `3cc8f002814347ca749e60ce1d2655d9a7628784` |
| Offline receipt build, ext4 cuts, negative control, and regression manifest | `eed06d3eefeb92d50d642fb999566a29a82601cb0cdead23913708548946d410` |
| Offline inline fold and repeat-cut harness | `f8ced12a7c60fa855db42daed123e14876adb78d` |
| Offline fold build, ext4 cuts, regression, and Rocq evidence manifest | `5e1bba483ed6e80d40dc6140e4f4e3a63da572b168b0fced0f69f93e6c292cc9` |
| Inline member I/O accounting harness | `d31bad3284dae74f30b333de0ec436d1476f5188` |
| Inline cost inputs, binary pin and ext4 evidence manifest | `376578cbe2f904b29973474f1083b4094a53a32a232385a2c6dbf16b2e3486bd` |
| Compact closure readback and mounted fault harness | `c01f8587e2cababb946cde277d817f49a9d3cece` |
| Closure proof, fault tests, and matched throughput manifest | `0385dad54e46b150d88554e81f9eb41c26e80707d9186ee1ca06e7f4debe964e` |
| Combined checked fold and mounted comparison | `355ed0bb2b582ac7389f0f319458953f7c9dd592` |
| Fold comparison, corruption control, regressions, and proof manifest | `bade5b0da7c6eeaa4e3853fd6534d16c305b3e04ff1c3a265a1702a0b6189ea5` |
| Mounted WRITE phase join and gate tests | `a9fb6f01cd9247f9defc2a2127422f4a6d6d29bf` |
| WRITE phase release build, matched trace controls and regression manifest | `07c9eb42a93ed63f7776f7fc303f4035c232430e3d1f53726ebb6b41871f8854` |
| Compact pair scratch comparison and tests | `ea11753fb907e29e54f54b68c704828d3d517a83` |
| Pair scratch build, traced and untraced comparisons, and fault manifest | `18fa86d6218a3f93ccc6b5a90b598e1c972ee369d0dc8f615ce364a1eeadf0a4` |
| Compact broker admission trace and native stale owner test | `652752788d59a95da8b4e668887b33d7d6a5f478` |
| Admission trace build, controls, regression and stale owner manifest | `90b934220966492f9d2b391804ad8f5facc34a543d6083f11d69be3c3343eef5` |
| Incomplete matched run, failure and guest recovery manifest | `2e297f0effa29e043da99415cbebd3bfbc0d35a876f4140bdee79d88e4083e63` |
| Advisory writeback trial and mounted oracle | `b0bd3b163bd25c2fd76365c60aebb6f1a2be6f1b` |
| Mounted Linux writeback and unchanged compact proof manifest | `fd58bd40f0a36c39773e92ba0d28d6fb8640124efb572290c1e6aa43f2daa7ba` |
| Disk-backed block request and comparison harness | `6fa96e05e498c970b4a3477a5238668d56c85894` |
| Disk-backed writeback and complete matched OpenZFS manifest | `c9080547ff886a6bc3ae69eecb032bde5aea717b700070e0448fa4782ff899c1` |
| Checkpoint group prototype, model and mounted cut fixture | `01ec9b76da9c63719e57b293519e2fe30330df0f` |
| Rocq 9.3 compile and kernel check; ten closed results | `904815b45bcba9a34cacbc0192b7af00735b6893e7d883e27c97c71a73530ada` |
| 36-arm Linux phase transcript | `5525757ba1b2747d9ae1f662990867ac63d4d99843914a1e7c12a3041f302e13` |
| Earlier ready-pair experiment | `12e264b1c` |

#### Check a split write on every required target

An 8 KiB mirrored payload needs all 8 KiB on both members. Suppose A
reports both 4 KiB halves and B reports the first half twice. The sum is
16 KiB, but losing A would lose the second half. A count of successful
calls, a byte total or a union across members would all miss this error.

At `4a3f71da8`, [volume preparation](../../crates/tidefs-pool-runtime/src/lib.rs)
packs dirty ranges into immutable objects. The [Pool](../../crates/tidefs-local-object-store/src/pool/mod.rs)
uses its own redundancy setting in `plan_pool_wide_placement_with_credit`
and `receipt_from_decision`. At [dataset policy cutover](../POOL_WIDE_REDUNDANCY_PLACEMENT_CONTRACT.md#bind-the-promise-before-admitting-work),
use one bound revision for both decisions. The following check belongs to
the common publisher, below the file manifest and volume map. Neither FUSE
nor ublk should reconstruct it from completed requests.

1. Freeze the accepted logical edit with its exact ticket. Verify the map
   change covers that edit, including retained slices, holes and any short
   prefix. For each new stored object, enumerate the required roles from
   the admitted plan **before** dispatch. A missing completion cannot shrink
   this list. Check the planned width, distinct devices and failure domains.
   Use each role's actual encoded length, not the logical edit size. A hole
   needs an authenticated map change, not a successful empty payload list.
2. Match each result to the operation, cut, policy, member incarnation,
   allocation birth, role and exact bytes. Reject overflow and out-of-grant
   offsets. Count only bytes covered by the required persistence barrier.
   A short transfer leaves a suffix pending and its reservation intact.
   Conflicting contents or an uncertain device outcome require reconciliation,
   not a union of intervals. Keep outstanding work pinned until terminal.
3. For each role independently, walk the verified half-open intervals in
   order of start. Begin at zero. If the next start exceeds the cursor,
   there is a gap. Otherwise advance to the greater of the cursor and the
   interval end. Require the exact end on every role. Reusing the same
   physical result for two logical slices also requires both map bindings.
4. Pass that result to the existing selection and reply check. Preparing
   every payload does not select the map or replay prefix.
   On recovery verify the selected dependencies, not an in-memory cursor.

[SplitCoverage.v](../../proofs/local-root/SplitCoverage.v) proves that the
scan accepts exactly full byte coverage for sorted inputs and a nonempty
list of obligations. It assumes correct target assignment, version binding
and durable observations. It does not prove any of those from a write reply.

Keep the single-transfer check inline. For a known split, reserve slots in
plan order and mark results by slot, not completion order. This takes one
linear pass over the fragments. Sort irregular retry intervals within the
reserved window only if necessary. Bound memory by in-flight fragments,
not payload bytes. If another split cannot fit, stop issuing work and drain
the window. Never drop an unresolved gap or relax the policy. At high fanout
finish independent object checks outside the publisher lock and recheck
their bindings under it. Reject this design if fragmented writes force a
whole-dataset scan or make the ordered check dominate mixed sync latency.

#### Reserve the drain before staging ingest

Prefer direct placement when it meets the requested protection. If staged
records cannot serve as final placement, the move adds a read and a write
for each staged byte. Test a bounded range batch that can reuse its
verified records before adding a copy path, provider, or log format. Do
not reroute ordinary writes or syncs to make a staged reply look faster.

A stage fitting on the member does not mean the job can finish. Before
dispatch, price the stage and the remaining work through selection together.
On each member, count the existing claims and durable reservations, this
stage's framed data and control records, and the final data, mapping, and
selector work. Leave the allocator's recovery space out of this budget.
Charge a placement receipt or generation marker on the member that actually
stores it. Do not add a separate charge for the same record if the Pool's
batch quote already includes it. If the planned finishing layout needs
more than the held credit, defer the optional stage before its first write;
do not depend on reclaimed space or an idle worker showing up later.

Keep the remaining physical drain credit with the Pool owner. Charge
appended records as occupied, including abandoned stages, until the Pool
can reuse their exact births. As a drain writes, convert its claim into
real occupancy in the same owner decision without exposing a momentary
free window to other admissions. A write that has not been selected must
not release a committed source. Separately reserve a completion slot and a
bounded drain quantum that does not require new ingress credit. Free the
slot only at terminal collection; a timeout or temporary pause is not a
refund of either space or custody.

This start does not authorize an acknowledgement from staged bytes. For a
later replayable path, the Pool must select enough ordered metadata to find
and replay every acknowledged effect after restart, and protect the drain
obligation across import. A transient `PayloadClaim` is not that obligation.
The [recovered drain design](recovered-ingest-drain.md) makes that hold a
Pool-wide admission prerequisite and does not let retries consume another
fresh prefix after each restart. Keep explicit sync on the direct path until
that obligation is verified. Report final-layout completion only after the
required final placement is selected. An uncertain stage or selection still
follows the existing fence and recovery path.

[IngestDrainReserve.v](../../proofs/local-root/IngestDrainReserve.v)
checks that the earlier claims and drain still fit after a bounded append,
that converting a claim to occupied bytes does not expose free capacity,
and that submission or uncollected completion cannot release its slot.
It assumes valid per-member costs and a matching owner/allocator debit.

A Linux raw-member trial reproduced the space trap using existing Pool
admission. With 768 KiB of unclaimed Data append credit, a 512 KiB body
could stage, but the Pool could no longer grant a separate 512 KiB
reservation representing a drain. Taking that reservation first made
staging refuse before append. In both cases an already admitted sibling
volume still flushed and reopened with its exact bytes. This tests where
to reserve the drain; it does not price, run, or recover an ingest drain.

**Is this good enough?** A small host must be able to decline staging and
continue directly without parking a second copy of every write in RAM or
buying faster media. A wide checkpoint stream needs independently bounded
member work and a protected share of selector service, not a single queue
whose drain waits behind more ingress. Verify both on real carriers:
hold an admitted stage, refuse another under pressure, and prove that an
earlier writer reaches sync and cold recovery without reducing protection.
Compare direct and staged ingest at the same final layout, including
export, retirement, and foreground sync tail. Until that is faster than
the existing eligible route and meets the matched gate, leave staging off.

#### Bound the small extent-map closure

The ordinary grouped FUSE drain already seals the file bodies before
staging the filesystem transaction. A 48-file wave still quotes up to
149 checkpoint objects against a limit of 128. The
[mounted count](../../validation/performance/hosted-singleton/ORDERED-FIRST-SYNC.md#small-extent-maps-account-for-a-third-of-the-object-quote)
attributes 48 of them to 172-byte extent maps. The maps are small enough
that a per-map envelope and receipt cost more objects than the logical
edit needs. This is separate from the work to encode manifest transcripts
or retire reclaim pages.

Test bounded immutable extent-map pages for small files. Keep the
existing per-file mapper and store multiple complete inline maps in one
physical object. Start with at most 16 rows and 4 KiB per page, indexed
by fixed inode-number ranges. Keep large or complex maps on the existing
path. Match a member by dataset, inode, map birth and canonical bytes;
verify the authenticated page before returning a row. Reject duplicate
maps across pages and standalone roots, and reject a missing or damaged
selected row rather than looking for an older version. The page has one
physical receipt, not 16 independently placed receipts. A sibling copied
into a replacement page keeps its logical map identity. Keep the prior
page and its exact placement alive while a snapshot, older selected view,
or admitted reader still needs it. Splitting a large file's map out of the
page must change both references in the same selection.

A [mounted directory edit](../../validation/performance/hosted-singleton/ORDERED-FIRST-SYNC.md#a-directory-only-edit-rewrites-untouched-grouped-maps)
replaced an untouched group with two or three new standalone maps. The
ordinary publisher only looks for each standalone key in the predecessor
manifest. Plan from the authenticated grouped edge before asking the Pool
for credit. When all members are unchanged, carry the exact object and
placement receipt and quote no new maps for that page. If a member changes,
quote the replacement page and any standalone output in the same selection.
Reopen the selected root and check both logical births and the physical
receipt; a byte-correct file read alone cannot detect this rewrite.

Update every reader of the changed layout together, including native
lookup and edit, import, send/receive, and bounded rebake. The current
native editor expects a single manifest row for a file map. It must use
the authenticated page and replace its exact member without dropping any
siblings; it cannot treat the page as a standalone map. Keep leaf and
page resource limits in both decoders. Do not pack the inode records in
this trial: the current content transcript ends each file's chunk rows at
its owning inode row, and native editing uses that row. The extent-map
trial leaves that ordering alone.

With all other counts unchanged, 48 consecutive maps would need three
or four pages and bring the observed quote to 100–105 objects. That is
arithmetic, not a passing quote. Manifest paging, reclaim page fan-out,
and framed byte cost can change. One measured wave had only 69 receipt
generations left, and the stock 64 KiB queue-copy guard still stops the
wide wave before Pool admission. Keep both safeguards. Test the map
economics first under the same test-only queue limit. The current Pool
must quote every remaining object, actual framed bytes, and available
receipt credit before any append. An exhausted receipt window must take
the existing protected path or decline before mutation; do not extend a
reservation or stage metadata behind the queue limit to make the trial pass.

The [ordinary writer trial](../../validation/performance/hosted-singleton/ORDERED-FIRST-SYNC.md#pack-new-small-maps-before-the-pool-quote)
confirmed the smaller quote. With the test-only queue allowance, all
eight packed 48-file waves combined. With the stock guard, the same
workload still passed through the separate publication path. The
[reclaim overlay trial](../../validation/performance/hosted-singleton/ORDERED-FIRST-SYNC.md#stage-reclaim-changes-within-64-kib)
priced additions, the index and rewritten pages within that stock budget.
Both packed widths combined in all eight waves. The trial kept fresh
predecessor verification and still traverses the full queue. The
[mounted cut trial](../../validation/performance/hosted-singleton/ORDERED-FIRST-SYNC.md#recover-the-mounted-root-and-reclaim-queue-together)
recovered the exact old root and queue after the prepare barrier, and
the exact successor after acknowledgement. Damage to an untouched
selected page still made `fsync()` return `EIO`. The
[untraced OpenZFS comparison](../../validation/performance/hosted-singleton/ORDERED-FIRST-SYNC.md#compare-untraced-durable-waves-with-openzfs)
found higher median throughput through export, but much worse first-file
sync tails. At 48 files the overlay also regressed all-file sync p95
against its TideFS parent. Keep the prototype off `master`. A
[phase trace](../../validation/performance/hosted-singleton/ORDERED-FIRST-SYNC.md#split-the-first-file-sync-into-phases)
found a roughly 10 ms median reclaim check at both widths. The slowest
traced calls instead spent time in commit preparation, outside the
inode-sync call, or in selector completion. The trace did not reproduce
the longer untraced tails. A [finer trace and hold](../../validation/performance/hosted-singleton/ORDERED-FIRST-SYNC.md#hold-selector-sync-on-the-real-fuse-path)
separated the dirty buffer drain from the normal selector's `fdatasync`.
The ordinary receiver still blocked a disjoint direct read while that
barrier was held. A [historical hosted control](../../validation/performance/hosted-singleton/HOST-SELECTOR-PAIR.md#read-exact-bytes-during-selector-sync)
returned exact bytes before release when the receiver parked the sync
and the separate host READ service performed the read. The
[current prepared selector trial](../../validation/performance/hosted-singleton/HOST-SELECTOR-PAIR.md#delegate-the-current-prepared-selector)
kept the one-barrier sequence on the host WRITE service. Its mounted
callback still joined the service. Park the exact attempt without
holding the receiver or Pool mutex, then accept the verified result and
settle the original reply on the owner. Keep the all-inode buffer drain
a separate write-path target.

Reject the design if mounted files that pass the existing funding checks
still exceed the Pool's object limit, or if page rewrites shift the cost
to single-file sync or snapshot retention. Test the 32- and 48-file waves,
then repeatedly edit one member beside unchanged, open, and snapshotted
siblings. Include a short write, growth out of the page, truncate, and
unlink. Check process cuts before and after selection, torn or missing
selected pages, and stale placement after reuse. Require exact recovery
and no extra visibility domain. Compare untraced first-file sync, full
wave plus export, one-file sync, read cost and retained bytes against the
parent on the same host. Before shipping, repeat on the named ordinary
profile under production limits and against matched OpenZFS with the
same media, dataset settings and sync boundaries. A diagnostic quote or
clean reopen alone is not a pass.

#### Keep the direct payload batch

Ordinary buffered FUSE writeback already writes the final content
objects before selecting the filesystem root. The filesystem builds
the content manifest from the exact placement generations returned by
the Pool batch. The Store reads the appended range back after the
barrier; selection does not write those payloads a second time.

A [16 MiB streaming trace](../../validation/performance/hosted-singleton/DIRECT-INGEST.md)
joined all 128 content bodies to one member append and one readback of
the same range in each of two owner cuts. Cold reopen returned the
exact file. Preserve that placement path and the readback. The next
useful question is which preparation and verification work keeps the
owner occupied, not how to remove a second payload copy that does not
exist here. Bound memory and move only work that can use an exact
immutable batch and return verified evidence to the same owner. Do not
infer that the append's barrier also covers later metadata or selector
writes.

The [hosted copy census](../../validation/performance/hosted-singleton/HOSTED-RAW-PREFIX.md#count-ordinary-append-copies-separately-from-member-readback)
locates copies before the final member write. The owner copies an
assembled frame into a sealed memory file, the worker materializes it,
and the owner retains a separate exact comparison body. The latter
compares against the single installed-range readback. The witness and
selectors require fresh observations at different times. Do not remove
those checks to save a copy. The measured transfer alone offers no
reason to expect parity with OpenZFS. Prefer a layout that removes a
content seal or permits another already-funded write to make physical
progress during it. A copy-only change needs a separate, measured large
batch or memory-pressure benefit before adoption.

#### Share a prepare barrier only when the whole file commit fits

Keep the direct path for large syncs. At `tidefs/tidefs@0fd3715a4`, the
ordinary raw checkpoint publisher caps shared preparation at 256 KiB of
framed records. Its filesystem caller supplies transaction metadata and
typed roots, not the content already sealed by the FUSE preflush. The
content batch already binds the manifest to the exact leaf receipt
generations. Neither the combined checkpoint API nor a buffered write
acknowledgement makes those generations available to a new draft before
the content batch runs.

The [signed-pair comparison](../../validation/performance/hosted-singleton/HOSTED-RAW-PREFIX.md#time-the-signed-pair-without-holding-the-writer)
took this path for compressed overwrites, without a fill timer. It did
not beat OpenZFS, and the same envelope cannot carry two full 128 KiB
payloads with their framing. Keep that envelope. The
[split overwrite trial](../../validation/performance/hosted-singleton/HOSTED-RAW-PREFIX.md#split-the-full-overwrite-pair-before-the-root-suffix)
used a separate bounded payload prefix in the same append span. One
worker wrote that prefix and the small root suffix before the existing
prepare and selector barriers. The split recovered the expected roots
across the mounted cuts but kept full readback, added a member write
and missed OpenZFS in all six unpaused comparisons. It remains a
recovery control. A successor must reduce observed work on the ordinary
path; moving bytes across a transfer boundary is not enough.

Do not raise the cap to fit the 1 or 16 MiB sync intervals in the
[stream comparison](../../validation/performance/hosted-singleton/DIRECT-INGEST.md#vary-the-explicit-sync-interval).
One larger prepare would still write and verify the full payload, occupy
the shared append frontier for longer, and compete for memory under
checkpoint bursts. Splitting today's one content append just to merge its
last part into a checkpoint adds work without removing a prepare barrier.
It also cannot close the measured gap by itself: the entire 16 MiB
content batch took about 145 ms in the instrumented run, and sharing a
prepare does not eliminate record staging, the payload write, or the
fresh readback.

The first candidate is a full file `fsync` on a precreated, durably empty
file on a healthy raw singleton. Require one dirty file, no unrelated
commit work, and plain fresh content under the current mounted owner.
Do not apply it to dirty close, overwrite, a replayable intent reply,
mirrors, or EC. Integrate at the adapter's existing `fsync` boundary,
before it runs the ordinary preflush. A clean decline retains the exact
dirty overlay and runs the existing preflush and sync in order.

1. Prepare the content leaves from the existing dirty lease. The Pool
   quotes the next receipt generations in the order it will allocate
   them, including the content manifest's generation. This does not
   allocate a generation or certify a receipt. Use those identities to
   build the manifest and authenticated filesystem closure before issuing
   any member write. Keep the candidate inode, extent map, and accounting
   private until selection. Borrow the existing bodies rather than
   queueing copies.
2. Under the same Pool authority, recheck the selected root, exact file
   version and dirty cut, roster, receipt ceiling, and vacant keys. Root
   equality is insufficient: an unrelated append may have spent the
   quoted generations without selecting a new root. Price the whole
   framed closure, receipts, canonical root, zero tail, readback and
   remaining selector work. Keep ordinary Data credit separate from
   root and recovery reserves. Decline if the actual closure would need
   a split, a receipt refill, a span transition, or unavailable credit.
3. Use one owned serial append and prepare barrier. Verify the exact
   persisted prefix and bindings before the existing selector can
   advance. Keep the final carrier boundary and install the matching
   filesystem view before replying. After a possible write, an error
   follows the existing fence and recovery path; never try the old path
   as an error fallback. Replay may find valid unselected frames, but
   they do not authorize a new filesystem root or refund occupied bytes.
   If two ready requests conflict on the append frontier, do not park
   under the owner or wait to fill a batch.

The [fresh-file model](../../proofs/local-root/FreshFileSharedPrepare.v)
connects the leaf and manifest generation order to the live receipt
ceiling. It permits ordinary preflush only after a typed clean decline
with the accepted overlay untouched. A preflight I/O error is not a
clean decline. The model requires exact ordered readback before
selection and verified selection, final sync, and view installation
before a reply. It assumes the Pool can check those inputs. The existing
shared publisher takes a list of encoded dependencies, not this quote;
its ordinary key ordering cannot stand in for the order the manifest
uses. Implementation must preserve the quoted order rather than infer
it separately in the filesystem.

The private Pool trial (`tidefs/tidefs@0f178bea6`) used the existing
publisher with a separate ordered input to its planner. On a disposable
Linux file-backed member, it rejected an intervening append that spent a
generation without changing the root, and rejected an oversized closure.
Neither refusal moved the append frontier or reached the root encoder.
An admitted leaf and manifest, supplied in reverse key order, reopened
with the quoted generations and exact bytes, along with the new root and
the unchanged guard. An injected verification failure after prepare
fenced the owner, refused retry, and reopened the prior root.

Both trial cases and eight existing raw singleton checkpoint tests passed
on Linux `7.0.0-44-generic`. Test log SHA-256:
`d9020d5f83aa905d56414e1c86156c15e40cc75b6b800c78363e6c8df51bb4b0`.
That first trial used placeholder manifest and root bytes.

A follow-up private trial (`tidefs/tidefs@c9ba67feb`) encoded an accepted
4 KiB buffered write to a durably empty file, built the authenticated
filesystem transaction and typed root, and submitted them with the
content in one ordered prepare through PoolRuntime. Staging did not
advance the member frontier. After selection and the final carrier sync,
read-only filesystem recovery returned the exact file, inode, unchanged
guard, selected root, and submitted receipt generations. The fixture
fenced its live owner before drop so the still-dirty overlay could not
publish a second root. It did not install the new live view or answer a
FUSE `fsync`. The existing test that refuses an unplaced content change
also passed. Linux `7.0.0-44-generic` log SHA-256:
`9079e5ce66262ddceaddad12201cc15606b56e00e4b9380ca98326fc85466994`.

The next private fixture (`tidefs/tidefs@c9d0bcb23`) prepared the edited
inode's extent map and successor accounting without cloning the whole
filesystem state. After selection it installed that same edit, retired
the buffer and its admission claims, and ran the ordinary commit tail
and final sync. The owner was quiescent and read the exact file; a
read-only reopen without a clean close returned the same file, inode,
extent entries, accounting, guard, and selected typed root. That test
and the unplaced-content refusal passed on Linux `7.0.0-44-generic`.
Log SHA-256: `9409e4905d95184a79c157b336683f38c4e0812f08eb8c25724370a8c9832ac5`.
The fixture calls installation directly; it does not exercise a FUSE
reply, owner loss, or a failure during installation.

A private hosted FUSE build (`tidefs/tidefs@e35637670`) took the ordered
path for a held-open 4 KiB write on a warm Linux file-backed singleton.
Full `fsync` returned success after installation and final sync, and a
read on the same descriptor matched. A sparse write and the first write
after a cold writable import used ordinary sync instead. The cold import
had burned the old receipt reservation; do not extend it inside a path
that promises a read-only decline. An injected error after selection but
before installation returned `EIO`; retry returned `EIO` too. After
killing each owner without export, read-only FUSE imports returned the
expected file and unchanged guard, including the already-selected file
that had not been acknowledged. Linux `7.0.0-44-generic` log SHA-256:
`ac199de19360445bf8366c5ec607b27dde342255b01bfb09132ed832eb9e482d`.

Six alternating-order pairs compared the same binary with the private
path on and off on the same carrier. Each run wrote and fully synced
24 precreated empty 4 KiB files, one at a time, while a second descriptor
read an unrelated file through `O_DIRECT`. The candidate used shared
prepare for all 144 syncs. After export and read-only import, all 288
files and all 12 guards matched.

| Metric | Ordinary | Shared prepare | Median paired reduction | Faster pairs |
| --- | ---: | ---: | ---: | ---: |
| File `fsync` median | 8.52 ms | 6.81 ms | 20.1% | 6/6 |
| Workload through export | 346.02 ms | 298.23 ms | 13.6% | 5/6 |
| Unrelated 4 KiB read p95 | 7.62 ms | 6.00 ms | 23.9% | 6/6 |

The table gives medians of the six run summaries; each read tail had 25
samples. Linux log SHA-256:
`5b2a28a6f5c8df9d9e81e75b5b91c3673b2fc01a2ac3c379947328a630f2be92`.
This is a reason to keep testing the warm, bounded case, not to widen the
serial owner hold. It does not show a win over OpenZFS or Ceph, or predict
cheap-device or supercomputer performance.

A private Linux build (`tidefs/tidefs@4c75c9db2`) held a full FUSE
`fsync` at three points in the existing singleton selector sequence.
Killing the owner before the first normal selector write recovered the
empty predecessor. Killing it after syncing and verifying one normal
copy, or after the second selector barrier, recovered the exact 4 KiB
successor. Both repetitions at each point returned `ECONNABORTED` to the
caller, with no successful `fsync`. All 18 imports (read-only, writable,
then read-only for each cut) matched the expected file and guard. Log
SHA-256: `64da58490eb9749744931ebfbbacb0e23468c5e8f0f346b1671fb393c5192052`.

A private build (`tidefs/tidefs@bdb30e4c5`) then exercised three faults
before selection: a real 7,820-byte transfer of a 15,641-byte append, an
injected prepare-barrier error, and a byte changed on the member before
strict readback. In two repeats per fault, full `fsync` and retry both
returned `EIO`. All 18 imports after owner loss recovered the empty
predecessor and unchanged guard. Two fault-free controls selected and
recovered the exact successor. Linux log SHA-256:
`fc034cf5be2f0bca044f2612d2ac5474b5ff42eb078f02da3de5acc15a001e5a`.

The private credit trial (`tidefs/tidefs@faa48c1cc`) tested the real
combined planner through full FUSE `fsync`. The 4 KiB write required
15,545 framed bytes and a 49,461-byte conservative planner charge,
including root publication work. A test-only hold left exactly that
charge available in both admitted requests. Increasing the hold by one
byte made both requests decline without spending a receipt generation
or advancing the append frontier or selected root. The ordinary sync
path then completed each declined request. All four files and guards
matched on read-only reopen after owner loss. Linux log SHA-256:
`4dd42219442a012679561a3d40c63724e9e4564143a8120fd668b15c542d3307`.

This checks the planner boundary with an added hold, not physical
exhaustion or a real competing writer. The 256 KiB cap and existing
holds stayed in force. Neither the prepare faults nor the selector
cuts simulate power loss. Keep default runtime and rebake unchanged.

The warm 4 KiB path still missed OpenZFS in all six alternating-order
pairs. Each run used a fresh 512 MiB file-backed singleton on the same
Linux host, precreated and synced the namespace, then wrote and fully
synced 24 files serially. OpenZFS used `sync=standard`, one copy, and
no atime updates, compression, or deduplication. Both sides exported
and then imported read-only; all 288 files and 12 guards matched.

| Metric | TideFS shared prepare | OpenZFS | Median paired TideFS/OpenZFS ratio |
| --- | ---: | ---: | ---: |
| File `fsync` median | 6.88 ms | 1.70 ms | 3.99× |
| Workload through last close | 174.51 ms | 37.68 ms | 4.63× |
| Workload through export | 294.08 ms | 70.44 ms | 4.19× |

The table gives medians of the six run summaries. TideFS admitted all
144 timed syncs. Two separate TideFS owner-kill runs, excluded from
timing, recovered all 48 files and both guards without a clean export.
OpenZFS ran in the kernel; there was no matched kernel loss or power
cut. This compares the explicit local sync contract and clean import,
not recovery under an identical crash. The trial used Linux
`7.0.0-44-generic`, ZFS userspace `2.2.2-0ubuntu9.5`, and module
`2.4.1-1ubuntu5.1`. Log SHA-256:
`6df345aac43d553df90293acd823ec2667a8a8161a4c95c9725b56ef474367c1`.

Keep shared prepare private. The gain against ordinary TideFS is not
enough to justify this per-file root fold as the foreground design.

Four alternating pairs on the same Linux carrier compared clocks off and
on in private build `tidefs/tidefs@9ab10aa94`. Each run synced 24 warm
4 KiB files; all 192 files and eight guards matched after export and
read-only import. The median paired `fsync` ratio with tracing on was
1.00×. The 96 traced callbacks gave these median elapsed times:

| Interval | Time |
| --- | ---: |
| Filesystem owner entry through complete closure | 1.35 ms |
| Of that, signed metadata through reclaim and closure assembly | 1.03 ms |
| Complete closure through Pool completion | 4.11 ms |
| Of that, prepare barrier and its checks | 1.73 ms |
| Of that, selector publication and verification | 1.37 ms |
| Pool completion through FUSE reply | 1.35 ms |
| Of that, final carrier sync | 1.18 ms |
| FUSE callback through reply | 6.90 ms |

The prepare barrier, selector sequence, and final carrier sync together
took a median 4.32 ms per call (65% of callback time). The selector
interval includes both serialized selector syncs and their checks; the
other sync intervals are also wall time, not device-only service times.
The reclaim interval includes rereading the currently selected reclaim
pages as well as building their successor. The run did not time those
parts separately. Log SHA-256:
`07125e67b142334529af83215be939761d1748bcc75dc46b7b6204c1da5fa59e`.

Improving the encoder alone cannot close this gap. Do not remove the
final sync or combine selector writes merely because they cost time:
the current acknowledgement depends on them.

#### Admit the first file extent through the shared replay authority

Use the same selected intent prefix and fold as overwrite replay. Do
not reinterpret a fresh write as an overwrite of an existing extent.
The native writer at `tidefs/tidefs@82e7230de` admits only existing
allocated bytes, and its read-only view checks that same geometry.
The canonical userspace recovery path returns the committed root
without applying intents when replay is disabled. Neither behavior can
serve a recoverable acknowledgement for an empty-to-nonempty file.

1. Start with one durably named empty regular file on a healthy local
   singleton. Admit a bounded, contiguous offset-zero write with no
   prior extents, unwritten credit, or overlapping namespace work.
   Quote the exact selected root and inode, the owner epoch and next
   intent position, and the target inode version, length and metadata.
   Reject work whose timestamps, permissions, allocation, or accounting
   cannot be reproduced from the chosen prefix. Do not change current
   `fsync` or `fdatasync` routing.
2. Before issuing I/O, reserve the framed append and durable drain
   obligation in the Pool, plus bounded replay memory and completion
   capacity. Count the first extent as new quota usage, unlike an
   overwrite. Keep file size separate from charged bytes. Bind the
   payload and the exact allocation to the ordered intent. Prefer the
   same verified payload placement during the fold; otherwise charge
   the extra copy before admission. Clean refusal must preserve the
   accepted dirty overlay. After a possible write, fence uncertainty
   rather than trying the ordinary publisher.
3. Before any future `Recoverable` reply, verify that the shared
   authority selects the exact intent and install the matching live
   view. Read-only import must produce the same bytes, file length,
   extents, inode metadata, and dataset usage without repairing media.
   It may show the empty predecessor only when it verifies that the
   intent was not selected. Unknown or invalid evidence must not look
   like absence. Until every affected import path can observe this
   view, keep the writer disabled.
4. Build the covering root outside the foreground sync. Preparation
   is not coverage: before selection, recovery still uses the intent.
   An authenticated selected root may suppress replay only when it
   covers the exact intent; a newer generation alone is insufficient.
   Atomically select the folded allocation and usage with that root,
   then retire the covered intent and release its drain hold. A crash
   between selection and retirement must not reapply the extent or
   charge the allocation twice.

[FreshFileReplayAdmission.v](../../proofs/local-root/FreshFileReplayAdmission.v)
checks the exact acknowledged view before and after the fold, including
read-only observation with no repair, rejection of a mismatched root,
and the loss of the acknowledged view if retirement runs too early.
The model assumes authenticated selection and allocation; it does not
prove the media ordering, extent lookups, or recovered credit.

**Is this good enough?** Only if the shared authority can verify a
bounded append without a foreground root fold. On inexpensive media,
try for one durability round trip, but only if the existing recovery
can establish an ordered, self-validating prefix and preserve earlier
acknowledged entries when a later append tears. Do not add a separate
log device to hide an extra barrier. For checkpoint bursts, prepare
independent files outside the owner, bound the selected tail by bytes
and entries, and reserve drain service before taking more work. Test
before selection, after selection but before reply, after reply before
fold, and after fold before retirement. Check the first extent and
usage on read-only and writable imports, pressure, and corrupt tails
with an earlier acknowledged prefix. Compare OpenZFS through the same
recoverable cut and charge the full drain. Ceph and wider protection
need their own matched gates. This design does not enable replay for
the existing `FinalLayout` floor or change rebake.

##### Take the intent head out of forward raw discovery

The two mounted counterchecks in the [product backlog](../PRODUCT_BACKLOG.md)
rule out deriving intent selection from the first unreadable record. A cut
can leave malformed bytes before an unselected intent, and damage after
acknowledgement can leave those same bytes before a selected intent.
An empty inventory successor can also begin in arbitrary old bytes. A
zero stop is not positive evidence either: an erased selected header can
look the same. Never repair a stop header to make admission succeed.

For the first plain singleton, test extending the existing three-copy
Pool receipt choice in place. Keep the receipt birth unchanged when
selecting only filesystem intent state. Couple it to one independently
readable replay obligation: exact dataset and base root, the last selected
head object (key, birth and full digest), the active span identity and the
required exclusive physical end. Root authentication and replay validate
the actual entry and payload identities; the end is a minimum required
raw frontier, not a proof of payload integrity. An empty obligation must
be encoded and verified, not inferred from zeroes, a read error or a
failed decode. A root-only selection preserves the obligation unless the
new authenticated root covers that exact prefix. Do not select a new
canonical root merely to advance the intent head.

For two-round publication, stage the data, entries and head object with
the next witness; sync and verify the exact bytes with both old normal
copies held. Then publish both normal copies and sync; acknowledge only
after verification and installation of the same view. A prepared witness
and matching body alone do not change two matching normal choices. Keep
selection of a new head separate from ordinary raw object discovery: a
newer unselected PUT or tombstone cannot shadow the selected head birth.
If the required prefix is incomplete, refuse, even if an older head is
readable. If the required prefix verifies, a malformed suffix does not
prevent read-only recovery of the selected prefix. A new writer may reuse
unselected space only after fencing the prior owner and verifying the
complete Pool recovery boundary, including every other selected raw
obligation; an intent-only bound does not authorize resetting a Pool tail.

Keep the bound during the covering Pool-root selection. The new
filesystem root records a digest of the complete bound in its keyed
root authentication transcript, not in a raw tombstone. Before signing
that digest the fold must validate and consume every selected entry and
payload against the exact authenticated base. Both root choices remain
safe at a cut: the predecessor requires replay, while the verified
successor has already applied it. Then publish a separate selector change
that keeps the canonical receipt and clears only this bound. A cut before
that change permits an exact retry; a cut after it permits retirement or
span reuse, but does not permit replay of any head discovered by scanning.
Retain the digest in root summaries so that recovery can reconstruct the
same authentication transcript. No general root publisher, root
generation comparison, or generic head deletion may authorize clearing.

This targets one pending dataset strand, not one local singleton for
all time. A different dataset may proceed without using this optimization;
it must not consume or displace the held strand. Before a raw inventory
move changes the span or locations named by the obligation, either select
the covering root and clear the exact obligation, or carry the exact
mapping in one verified transition. Start with the former. Reserve fold
and retirement credit before acknowledgement, exercise pressure before
enabling this path, and never overwrite a reuse window before selecting
its inventory. Do not modify replica or block recovery contracts to
approximate this local change. Updating the shared selector layout means
updating every active producer/reader, including raw bootstrap, mount
admission, repairing selector copies, inventory and block/guest opens
that read the same Pool; no decoder fallback or second mode for the old
encoding. Audit retained-media requirements before changing the layout.

[OrdinaryIntentBound.v](../../proofs/local-root/OrdinaryIntentBound.v)
checks the normal-copy choice, exact prefix lookup, and coverage matching.
It assumes authenticated tuples and says nothing about barrier correctness
or which raw records the carrier must verify. Ten obligations passed Coq
8.18 and `coqchk` (log SHA-256
`3efc2c91d5ad353bf5666e95e8546d97821acdec5848670eca84f6ff7d2c0c98`).

This is a candidate ownership and ordering boundary, not a wire or
performance claim. Test the same signed native/FUSE package with the
earlier acknowledged head, a second unpublished append, damaged selected
payload/entry/head frames (including zeroed headers), an interrupted
selector update, an empty nonzero reuse window, and a fold followed by
slot reuse. Read-only results must not rewrite the image. Include loss of
one selecting copy after acknowledgement and failure during resolution;
measure the selector writes and both barriers on the same recovery floor.

##### Extend the checked prefix, not the placement tree, on each EOF write

At `tidefs/tidefs@84bbae8cc`, native `plan_mutation` and `verify_published`
check the full predecessor and successor for each EOF write. The
`generic/001` attribution isolates roughly half of the sampled work to EOF
alone; namespace operations still need a separate bounded edit even if EOF
work went to zero. A second lower read of every fresh selected append did
not help (95.44 s versus 93.25 s control). Keep the failed path off the
fast path and change how many full graph publications growth requires.

Use the dataset's existing ordinary intent head in the existing Pool raw
append order. A *typed growth entry*, distinct from `SyncWriteRange` and
`OdsyncDataRange`, binds the exact signed base root, inode incarnation,
committed base data version, next position, expected old and new EOF, accepted
bytes and timestamps. Its immutable payload binding includes the digest,
length and raw birth. One pending prefix grows one named, non-privileged
regular inode from a checked empty base. Later entries extend the same
prefix, not the base EOF. For this first cut, refuse sparse and overlapping
writes, mixed overwrite or metadata entries, quota geometries the same
interpreter cannot derive, and detached or clustered owners. Fall back to the
unchanged path only before any new I/O and, if a growth prefix exists, only
after settling it. Never encode a growth entry as an overwrite and never
route an uncertain result into a fallback attempt.

Use the existing two durability turns (`RawAppend::publish_range`): write
and sync payload/entry first, then write and sync the selected head. The
head is the only replay cut; an orphan entry beyond it cannot extend visible
EOF. Keep the current checks. No change to final-layout completion for
barriers that require it. A successfully selected prefix must preserve the
same application-visible bytes, length, mtime and ctime after a cut without a
separate sync. Both native and FUSE read-only mounts need the same projection
for stat, read, and usage. An offline committed-root inspection must not
purport to describe that live mount. A prepared fold is not coverage: the
selected signed root must bind the exact consumed ordered prefix, not just
its final entry number, generation, length, or a coincidentally equal run
of file bytes. A mounted session may cease replaying it only after checking
that binding. Retirement removes exactly that prefix; it may not clear a
newer head or recycle bytes reachable by a retained root.

Carry the coverage commitment in the already authenticated filesystem
superblock, not a side object that can be advanced without its root. The
optional record names one dataset and predecessor root, the inode
incarnation, the physical birth of the prefix and its selected count, and
a domain-separated digest of the complete ordered canonical entries and
their payload bindings. Each growth entry binds its predecessor prefix,
dataset, ownership window and exact payload frame identity; verify the
keyed entry transcript independently of raw-frame integrity. Bind the full
existing root authenticator, not only the manifest's 64-bit checksum.
Sort neither transcript; both follow the selected order. A prepared root
and a selected root carrying this commitment must go through the same
native and userspace decoder. Existing roots without the record persist
unchanged until actually folding growth. Older readers must refuse roots
with the new dependency. Reuse an existing signed root dependency and do
not create another selector or couple this optional extension to the
transaction manifest's page layout. Clear the coverage record only when
ordinary recovery proves the old head is retired; a new head must start a
new incarnation even if its slot numbers restart at zero.

Price the accepted count before first I/O: logical quota counts the new
bytes once; separately bound selected payload and entry bytes, allocations
staged for the fold, resulting manifest and receipts, memory, and recovery
reserve. Reserve the *whole unchanged drain tail* even if the foreground
write could fit without it. A durable obligation must remain reconstructible
from the selected prefix under a fresh owner; an in-memory semaphore alone
is not credit. Prepare other work without holding the member only if its
admission rechecks the exact head and owner. At pressure, drain a complete
prefix with separately funded progress or refuse cleanly. The exclusive
Pool write order still limits a busy file; do not extend the bound just to
shrink commit counts on one benchmark. Use 128 KiB per call as the current
native iterator cap; choose the total byte and entry limits based on the
minimum carrier RAM, member recovery reserve and measured drain, not just
native's existing 4 KiB overwrite geometry.

[FreshFileReplayPrefix.v](../../proofs/local-root/FreshFileReplayPrefix.v)
checks the pure fold of contiguous exact entries and distinguishes prefix
credit, coverage identity, and materialized state. Its abstract prices are
conservative debits supplied by the caller; it does not prove a raw byte
quote, signatures, or persistence. It is not a new disk format. Develop
one shared encoding and interpreter for ordinary native and FUSE recovery;
keep the writer disabled until prepared replay, both mounted observations,
and actual capacity refusal can handle the entry. Then exercise at least
three writes spanning two allocation grains, a short write, no extra fsync,
corrupt second entry with the first previously acknowledged, a tear before
head selection, and a cut between fold selection and retirement. Confirm
that both mounts see the same EOF, bytes, times and quota charge; cases with
unverifiable selected data must refuse, not truncate to the older length.
Require fewer full root selections on the unchanged `generic/001` row,
including drain, and test the same stable-acknowledgment workload on
OpenZFS. One working file does not qualify whole-row performance, and higher
namespace cost or deferred work after timing cannot be called a gain.


#### Make large scratch retention optional

Lend the empty append allocation only to a fresh read of the completed
batch after its barrier. Return it after the readback evidence is consumed
or invalidated. An allocation is not evidence that the media contains
the expected bytes.

Release large empty allocations unless the host can charge them to a
bounded idle cache. Keep that charge separate from the live batch's
scratch, queue slots, and completion reserve. On a host without a shared
idle budget, release the allocation; do not grant the same idle allowance
to every Pool or process. Evict only empty allocations, never a buffer
still needed by an append, a read, or recovery. A cache miss must not
change write admission, wait under the Pool owner, or weaken `fsync`.

Always releasing the large allocation removed about 96 MiB of idle
append capacity across three mounted Pools, but forced a busy Pool to
rebuild that allocation for every batch. See the [retention comparison](../../validation/performance/hosted-singleton/DIRECT-INGEST.md#release-oversized-idle-scratch).
Size live scratch from the existing plan. On the plain raw singleton,
the payload debit, already-priced receipt records, and one successor
header predicted the full content append in the [sizing trial](../../validation/performance/hosted-singleton/DIRECT-INGEST.md#size-the-buffer-from-the-placement-plan).
Do not size from total member credit spent: the generation extension
and later barrier writes are outside this buffer. Keep checked size
arithmetic before the first write and do not infer exact lengths on
transformed or multi-member paths. Test the current carrier and its
failure paths before adopting the reservation. Compare a shared idle
cache only if repeated batches need it. Neither experiment closes
the matched OpenZFS gate.

### Authenticate an exact extent with one payload hash

Start with a whole, plain data extent on one raw member. The authenticated
mapping in the selected commit binds the dataset, inode, file version and
logical range to the Pool incarnation, topology, member, offset, allocation
birth, framed length, payload length and stored-payload digest. Bind the
view through the root that selects the mapping. Do not copy the logical
identity into a physical record shared by snapshots: keep it in the mapping.

1. Prepare the expected payload hash and frame description with the immutable
   write image. The publisher accepts that digest for the mapping only when
   the member barrier covers the completed write and a readback matches the
   exact frame and digest. Use the same owner epoch and install attempt for
   both observations. Submit the readback after the barrier succeeds; receiving
   a read's completion later does not prove that the read started later.
   Do not substitute staging bytes or let the frame supply its own expected
   digest. A certified mapping is eligible for selection, not selected.
2. Admit the read under that view and pin the exact member extent. Verify
   the returned frame's structure, lengths and required completion markers.
   Bind every field that changes interpretation to the selected mapping or
   require its one canonical plain-frame value. Compare the physical
   reference and birth against both the admitted source and the observed
   header. Hash the stored payload once and compare
   it with the authenticated digest. Equal bytes at another location do not
   validate that placement.
3. Reply from that verified buffer only if the pinned view still authorizes
   delivery or the owner revalidates the exact reference. Check the dirty
   overlay and clipping at the same authority boundary. A retired address
   remains unavailable for reuse until all existing custody rules pass.

[AuthenticatedExtentRead.v](../../proofs/local-root/AuthenticatedExtentRead.v)
checks the whole-extent read. Success needs the exact selected mapping,
observed source and header, complete plain envelope, lengths and digest.
[AuthenticatedExtentBinding.v](../../proofs/local-root/AuthenticatedExtentBinding.v)
connects that read to the publisher's evidence. It rejects a missing seal or
readback, a seal for another frame, evidence from a prior attempt, and a
readback submitted at or before barrier completion. If the commit selects
the certified reference, a successful later read returns the readback bytes
under the explicit no-collision premise for those two payloads. The model
assumes the provider reports real barrier coverage and post-barrier member
bytes. It does not prove those facts, the decoder, lease validity, or durable
commit selection.

The existing raw trailer's two digests cover different transcripts. Neither
can be substituted for the Pool's logical payload digest. This proposal
moves trust to the selected mapping; it is not permission to remove any
check from today's reader. Compressed or encrypted extents, reconstructed EC
ranges, and redundancy or repair decisions require their own stored-to-logical
binding and failure tests. With no verified selected mapping, do not recover
or repair from a self-consistent frame alone.

**Is this good enough?** On a small host, a single payload scan can cut
verification work without another queue or dedicated hardware, if the
authenticated mapping is already available or cheap to fetch.
On wide hosts, verify exact extents in parallel and amortize authenticated
map lookups over adjacent reads. Do not require a separate mapping read or
cache entry for each small chunk if it erases the gain. Before proposing a
format change, count payload bytes hashed and metadata bytes fetched under
both designs. Carry the digest check in the required readback; do not add a
second barrier or readback just to certify the mapping. For independent
extents covered by a shared barrier, track which completed writes it covers,
not which requests happen to finish first. Reject a design that saves time
on reads by increasing total write-and-drain cost beyond the workload's
budget. The real-carrier trial must account for publication and scrub work,
preserve exact recovery and corruption refusal, and include first and repeat
reads. No parity or scale claim follows from the model.

#### Separate verification from placement and batching

Keep 128 KiB as the first plain-data verification unit. A 1 MiB allocation
or transfer group can carry eight units without making all eight part of
every read. A selected mapping must bind each unit's ordinal, exact length,
physical birth and expected digest. Admit only the units that intersect the
request, verify each complete unit before slicing it, and hold the exact
source pin through reply delivery. For a request that covers several adjacent
units, combine I/O where the physical ranges and admission permit it. Do not
infer that a neighboring unit is verified because it shares a placement.

[AuthenticatedMappingGeometry.v](../../proofs/local-root/AuthenticatedMappingGeometry.v)
proves which fixed spans a range touches. The
[raw-singleton fixture](../../crates/tidefs-local-object-store/tests/selected_partial_units.rs)
checks the boundary with ordinary current receipts after reopen. The
[shared-placement fixture](../../crates/tidefs-local-object-store/tests/shared_plain_unit_placement.rs)
then selects a single durable Pool object and reads only its touched plain
units from a quiescent member. The exact selected offset and raw sequence
reject a same-key replacement even when it contains identical bytes. That
sequence is a fixture identity, not an allocation birth or a live source pin.

Bind the plain frame as well as the payload units. The fixture records an
envelope digest alongside the unit digests. After a successful member
barrier, it observes the fixed header, footer, and trailer around a strict
whole-group readback. The fixture chooses those byte ranges from checked
geometry, not lengths from the unverified header. The reader matches the
envelope before reading payload. This checks exact envelope bytes; it does
not recalculate the raw trailer's whole-record digests on a partial read.
Untouched payload remains unverified. Never report a partial read as a
whole-group scrub or use it to certify repair.

The Linux raw checkpoint regression holds the existing shared generation
lease across a same-key append. A test-only partial verifier reads the old
envelope and touched unit through the retained member handle. A checkpoint
cannot advance while either pin remains and the captured source cannot
acquire the successor generation. [LeasedRawRead.v](../../proofs/local-root/LeasedRawRead.v)
checks the distinction between a disjoint append and reuse under a live pin.

A live raw lease does not authorize a logical reply. A same-key append can
leave the admitted bytes intact while the current index points somewhere
else. Under the Pool owner, bind the exact raw location and pin to the
selected root, view, and placement epoch. Do not look up the key again to
finish that read. Before delivery, require that the original view still
permits the reply or revalidate the exact mapping and dirty range. If a
reader parks and releases custody, reuse its earlier physical reference only
after reacquiring custody and checking those bindings again.

The [Pool completion fixture](../../crates/tidefs-local-object-store/src/store/selected_partial_reply_tests.rs)
reads the actual selected root receipt at admission and again before
invoking the reply callback. The old unit still verifies after successor
selection, but the receipt mismatch refuses current-view delivery. This is
a test rule, not a plan to reread the Pool root for every callback. For
mounted reads, issue a non-reused ticket under the owner after checking the
exact selected mapping and the clean range. Bind the ticket to the owner
incarnation, dataset, inode incarnation, half-open reply range, and held
physical reference. Keep tickets only for admitted work, with a fixed table
charged to the existing read credits. Do not retain an invalidation history.
If the ticket table is full, use the owner path or decline detached admission.

Invalidate tickets before a mutation can become visible:

- An exact dirty write or mapping change revokes tickets for overlapping
  bytes in that file. Preserve disjoint tickets only if the operation also
  preserves their mapping and clipping. Treat a resize, hole change with
  unknown extent, or inode replacement as a whole-file change.
- An unrelated typed update can preserve a ticket when it leaves the exact
  mapping, placement authority, and logical bytes intact. An uncertain
  publication, unknown effects, or a change to the owner or placement
  authority revokes the affected authority; revoke all tickets if its scope
  is unknown.

Verify the bytes outside the owner. Then check and enqueue the reply in one
short serialized step with respect to mutation visibility. A successful
bounded enqueue consumes the ticket and passes custody to the reply path.
Keep the pin through delivery. A full queue allows no detached enqueue; retry
under authority or fall back, without sleeping or calling the transport in
the serialized step. An earlier check is not a transferable permit. On a
revoked ticket, discard the candidate reply and revalidate the exact mapping
and dirty state or retry under the owner. Neither revocation nor cancellation
releases a pin while provider I/O remains outstanding.

[ScopedReadCompletion.v](../../proofs/local-root/ScopedReadCompletion.v)
checks the range overlap, sticky revocation, and one-shot enqueue rules. It
also exhibits a stale-reply window when check and enqueue are split. The
model assumes accurate mutation scopes and a serialized enqueue; it does not
establish either property in the mounted adapter.
[AuthenticatedMappingPage.v](../../proofs/local-root/AuthenticatedMappingPage.v)
separately models clean-range and exact mapping revalidation.

The current Linux FUSE session dispatches synchronously and sends its reply
inline. Holding a child read's `writev` to `/dev/fuse` stopped both an
intersecting write and a different-file write on that child session, while
a parent-session write and sync finished. This is a carrier limit, not a
range-authorization test. Do not add a reply queue just to apply the model
to this serialized path. If a candidate returns control to the session before
reply delivery, test the actual new handoff: a revoked range must not enqueue,
a disjoint update must not cause a retry, and transport backpressure must not
hold the Pool owner or recycle an in-flight buffer.

Keep production whole-record checks until this admission and completion path
exists. Charge envelope and mapping reads, whole-group writes and readback,
and scrub when comparing costs.

**Is this good enough?** Separate verification units do not require
separate durable publications. On a Linux raw singleton, one ordinary
Pool batch staged eight 128 KiB objects with the same write and sync call
counts as one 1 MiB object. Grouping reduced the fixture root from 1,112
to 384 bytes and the read calls through selection from 55 to 26, mostly
in the separate strict dependency reread. It did not remove a barrier or
materially change the number of bytes read. Both arms selected one root
and verified the complete payload after reopen.

Use the existing batched units as the control. Do not add a grouped format
for a barrier saving this control already provides. A grouped design must
earn its extra complexity by reducing mapping, receipt, or verification
work on an actual workload. On a small host, keep unit digests together in
the authenticated mapping and bound admission even without read batching.
A bounded ticket table needs no root reread on an unchanged hit and no
unbounded range history. On wide hosts, keep admission and completion local
to the owning Pool or dataset; do not put every reply through one host-wide
lock. Coalesce reads and installs without enlarging the verification unit or
widening the commit that a reader must trust. Measure invalidations, retries,
and enqueue contention under mixed traffic. Test this against the
buffered control, including unaligned reads and mixed traffic, and charge
mapping, write and scrub work. A group is not ready to ship until the mounted
carrier meets the existing gates without requiring `O_DIRECT`.

### Reuse one authenticated mapping leaf for adjacent reads

Keep at most one decoded leaf per admitted sequential cursor, charged against
both the Pool and host metadata budgets. Do not allocate a leaf for every open
file or pin the full tree. On a miss, use the authorized read view to resolve
one leaf. Authenticate it against the reference selected by its parent,
check its encoded and decoded size bounds, and reject overlapping or unordered
ranges before installing it. A leaf's own checksum cannot authorize it.

Tag the retained leaf with the Pool incarnation, exact view, dataset, inode,
file version, and authenticated leaf identity. While serving adjacent ranges,
reuse that leaf without another parent walk only if the owner still authorizes
the admitted view and the request fits the leaf's verified bounds. Crossing
those bounds or changing the view requires a new lookup. In the first design,
do not retag an old leaf when a newer view selects unchanged bytes. A missing
entry or invalidated leaf cannot supply a hole or an EOF; use the authoritative
path for those. A leaf that fails authentication under the selected parent is
an integrity failure, not a miss that allows fallback to an older view.

Keep metadata residency separate from physical custody. Retaining a decoded
leaf does not pin the extents it names; each read still leases and verifies its
exact extent. Before delivery, recheck the selected view and dirty-range
eligibility under the owner's authority. A write that dirties the range while
a read is in flight cannot be hidden behind a cached clean mapping. Under
pressure, decline new retention or evict unpinned metadata; keep its charge
until the last user has released it.

[AuthenticatedMappingPage.v](../../proofs/local-root/AuthenticatedMappingPage.v)
checks the one-slot decoded entry bound and exact whole-extent lookup. It
composes lookup with extent verification at completion and demonstrates reuse
for two adjacent ranges, but not after a leaf or view change. The model assumes
real parent authentication and a current clean-range decision; it does not
prove the parser, tree lookup, or aggregate byte accounting.

This avoids a metadata read and parse per chunk when adjacent requests share a
leaf, without requiring read-ahead or more worker threads. A small host can
bound both resident metadata and in-flight verification. On wide hosts, keep
cursors local to read lanes rather than funneling hits through one global cache
lock. Test long streams and interleaved cursors alongside sparse reads and
truncate or overwrite during I/O. Count parent walks, leaf reads, and metadata
bytes on both sides; a lower lookup count must improve end-to-end throughput
and tail latency at the same guarantees before it qualifies the read path.

#### Compare small-read verification units without changing allocation

The [mounted READ controls](../../validation/performance/hosted-singleton/HOST-SELECTOR-PAIR.md#separate-manifest-traffic-from-chunk-verification)
separate the two costs. Caching the existing 128 KiB-chunk manifest removed
two member calls but left 131,833 bytes for a 4 KiB reply. A 16 KiB content
chunk took 17,145 bytes on the same kind of hit. An independent 4 KiB chunk
took 4,857 bytes, but a first read took 8,186 bytes once it fetched the larger
manifest. These results do not set a new default chunk size. The existing
whole-record integrity trailer and placement receipt cannot authenticate a
slice of a larger chunk on their own.

The [write-and-export comparison](../../validation/performance/hosted-singleton/HOST-SELECTOR-PAIR.md#price-smaller-chunks-through-export)
rejects a blanket switch to 4 KiB for this workload: the replacement pass
wrote 47% more member bytes and took longer in all four paired runs. Keep
that cost in the acceptance gate for grouping independently verified units.

Use the existing independently framed chunks as the control for a design that
keeps larger allocation and write batches. A selected mapping must bind each
verification unit's exact address, birth, length, ordinal and digest. Keep
whole-unit verification in the shared READ path. Do not fetch a sibling unit
or trust bytes from an unauthenticated offset merely because they share an
allocation. Keep the 128 KiB bulk-read control. Include 4 and 16 KiB as candidates
for small plain reads and charge metadata, complete write and sync cost,
reclaim, and scrub on the same workloads.

For this small-read trial, require a 4 KiB reply to use at most two charged
member ranges and 6 KiB on a verified mapping hit in the 4 KiB-unit arm. Price
bounded mapping reads separately on misses. Reject any arm that exposes a
stale or damaged requested unit, pins reusable space after terminal custody,
or misses the existing matched write-and-drain and saturation gates. Exercise
buffered and direct requests, first and repeated reads, and comparison against
matched OpenZFS before calling the design a throughput improvement.

The [cached raw mapping trial](../../validation/performance/hosted-singleton/HOST-SELECTOR-PAIR.md#separate-cached-unit-hits-from-mapping-misses)
met the two-range hit budget at 4,192 bytes from one selected 128 KiB
placement. A miss cost eight ranges and 6,757 bytes, including mapping
lookup. Define the read scope as the verified header and requested unit.
Keep whole-body checks for publication and scrub. The trial refuses a
moved body until a new mapping selects its placement. The mounted path
must either publish that change with relocation or use a mapping that
separates stable identity from physical address. Charge all mapping and
preparation work to the mounted comparison.

The [mounted warm-page trial](../../validation/performance/hosted-singleton/HOST-SELECTOR-PAIR.md#verify-warm-pages-on-the-mounted-read-lane)
meets the same hit budget with the existing filesystem wire format. It
learns one digest table from a full read of the current immutable chunk,
so the first read still transfers 132,682 bytes with a cold manifest. Use
this as a no-format-change control for a persisted map. The [locality comparison](../../validation/performance/hosted-singleton/HOST-SELECTOR-PAIR.md#price-mounted-page-table-locality)
found lower burst medians in six pairs but higher alternating-body medians
in four. [Learning after verified reuse](../../validation/performance/hosted-singleton/HOST-SELECTOR-PAIR.md#delay-page-table-construction-until-verified-reuse)
avoided repeated table construction on alternating misses. It improved
that profile over immediate learning, but gave up part of the burst gain
and still paid for a full body on a miss. Keep both policies opt-in. A
persisted layout still needs crash and relocation proof.

The [buffered routing trial](../../validation/performance/hosted-singleton/HOST-SELECTOR-PAIR.md#separate-buffered-fuse-misses-from-kernel-cache-hits)
proved that a verified buffered miss can finish on the shared READ
service during a parked disjoint `fsync()`. Kernel-resident pages also
finished, with no READ worker traffic. The trial raised unstalled read
medians under the tested discard workload. Keep it off `master` and
measure admission and handoff costs with cache residency observed before
changing buffered routing again.

#### Keep one allocation for thirty-two small verification units

Test 4 KiB reads inside one full plain 128 KiB file on an ordinary
Linux FUSE singleton. Keep one exact content record, its receipt, and
the existing file and Pool publication order. The private
[one-seal pilot](../../validation/performance/hosted-singleton/AUTHENTICATED-READ-CARRIER.md#one-seal-for-content-and-witness)
published eight 128 KiB unit digests inside a 1 MiB allocation. Use its
pinned code as a geometry control, not as evidence for production
routing. The [small independent chunk comparison](../../validation/performance/hosted-singleton/HOST-SELECTOR-PAIR.md#price-smaller-chunks-through-export)
already ruled out making each page a separate allocation and placement.

Reserve 1,056 bytes in the manifest quote: one existing payload digest
and thirty-two unit digests. Encode the table in the same parent as the
exact selected receipt generation and content identity. The private
wire discriminant must differ from the eight-unit pilot. Neither stock
nor the previous pilot may accept the new mapping. Write, sync, export,
and reopen ordinary media with the pilot disabled as a separate control.
The candidate must not add another persisted object or durability wait
per file. Keep whole-body verification for strict import, full-file
reads, and scrub. Do not mount new-format media on an older binary or
admit it into a live Pool.

A small read verifies fresh complete units covering its reply from the
exact frame and current receipt. An uncovered sibling is outside the
new unit read's scope; its damage still fails a covered read, strict
reopen and scrub. No newly returned page may use a prior reply's body.
A stock mapping retains whole-frame refusal. Reject malformed unit
geometry or identity, including neighboring unit substitution and a
stale receipt. Do not fall back on a failed selected data or integrity
check. Allow no read of freed space after withdrawal of the exact source.

First compare a private 4 KiB-unit build with the same build selecting
the ordinary 128 KiB format. Measure cold buffered misses at the default
FUSE settings and separate aligned direct misses, full reads, and
app-visible writes through `fsync` and export. Count mapping and receipt
work too; the two-range, 6 KiB ceiling on a verified mapping hit remains
a delivery gate, not a promise for the first implementation. Require
exact old/new snapshots through process loss, stale placement refusal,
complete scrub coverage and no extra durability wait. Stop on a proven
whole-write or bulk-read regression outside paired control spread, even
if the small read transfers fewer bytes. Use matched OpenZFS before any
promotion. This geometry trial has no host-wide-execution claim; a
production route still needs separate shared READ and WRITE admission,
real cross-owner progress, and bounded retire and relocation coverage.

| Pin | Revision |
| --- | --- |
| Current stock FUSE baseline at intake | `b5b10e58df` |
| Experimental geometry base | `f9c3ecfe204e44925d8e199d7dd464311d1446bf` |

**Result: smaller transfers without an extra write barrier.** On four
disposable 512 MiB singleton images, use the same release executable
with the experiment enabled or disabled, and either clean export or
owner loss after acknowledged overwrite. The enabled arm writes a
1,056-byte table in the existing parent and keeps one 128 KiB content
allocation. Both shapes recovered the exact file, guard and retained
snapshot after each closure. The read-only checks did not change media.
These are owner-loss runs, not power cuts or pre-acknowledgment cuts.

| Cold 4 KiB buffered reply | Same-build strict | Small units |
| --- | ---: | ---: |
| Positioned member bytes | 133,628 | 7,708 |
| Positioned member calls | 7 | 9 |
| Requested payload in the unit arm | — | 4,096 bytes |

Both default buffering and `POSIX_FADV_RANDOM` produced those counts
for separate pages. An already cached page made no member calls. The
unit arm fetched the mapping, frame envelope and current receipt as well
as the touched page; repeating the mapping work misses the two-range,
6 KiB mapping-hit target. These numbers count syscalls, not media
traffic. The earlier product build retained a verified manifest, so its
lower call count is a separate baseline, not the strict arm above.

After changing a byte in page 8 on the mounted test image, a different
cold page still returned exact bytes in the new layout. An aligned
`O_DIRECT` read of the damaged page and a full-file direct read returned
`EIO`. The ordinary format still refused the different cold page in
that same frame. A separate disposable image passed scrub before the
fault, reported one unreadable or corrupt block with the fault present,
and refused a fresh read-only import. Restoring the byte reproduced the
exact selected file and image. The Rocq check covers unit ordinals and
aligned-page geometry, not current receipt identity or the Rust path.

The traced twelve-file create/write/fsync wave issued 85 writes,
53 `fdatasync` calls and 14 `fsync` calls in either arm. It transferred
1,767,019 bytes for strict and 1,778,718 bytes for small units. This
trace counts through the directory sync, before export. Separate
untraced runs timed through export and checked every read after reopen.
For each run, take the median read latency, then compare paired runs:

| Unit versus strict, percentage change | `strict → unit` | `unit → strict` | `unit → strict` | `strict → unit` |
| --- | ---: | ---: | ---: | ---: |
| Write through export | −17.2 | +53.9 | +22.6 | −4.3 |
| 4 KiB buffered read | −9.1 | −75.5 | −87.5 | −77.7 |
| 4 KiB direct read | −4.0 | −73.4 | −71.9 | −53.5 |
| 128 KiB direct read | +37.9 | −18.1 | −63.8 | −63.3 |

The strict/strict and unit/unit control pairs differed by +50.5% and
+6.1% through export. The experiment went second in both write wins and
first in both losses. The CPU burner was unchanged, and no steal
correction was applied. This is a read signal and a byte/flush count,
not evidence of a write or bulk-read speedup. The write trace also does
not isolate the contribution of the witness from other frame-size
variation. A comparable OpenZFS run, pre-acknowledgment cuts, placement
turnover, and the shared foreground services still need qualification.
Keep the runtime on its experimental branch. Do not tune the unit size
or add a new executor on the strength of the syscall reduction.

| Artifact | Revision or SHA-256 |
| --- | --- |
| Private runtime | `1f6203caa0e1de915287eb5a84284bc7a7feae6c` |
| Fixtures and geometry model | `a30d5d535dbd25133743bbb8c8cc6bb2625f3ab6` |
| Linux release CLI | `ef83fdbcd475489ea22d94120571bfa0991773a31d82d00c68d881d66ab9ab6b` |
| Mounted range and recovery matrix | `eea8aa39e15b2b3157f06c112582fc9b7ceb2b8b0586ae148a41f8f677c28ccf` |
| Scrub, fresh import and restored image | `df3822b925c8aaa2ebfea9be52f3e2e998c94809f2a7d8ad000ae9a5e241cf3b` |
| Owner member writes and syncs | `e2fea77e04ed00b1700b73ebcdca9291ce8c26dd21cd54cc9d3bd88f32063359` |
| Twelve untraced timing rows | `c1a05a82be6eda4ec1eb078be08d7468c39111cc24590455dd682d101e89eb05` |
| Rocq compile and kernel check | `6db7b0a69bc7117baa46a6993aa1e6962ed6c75b85a353f0bdd5c269c4fee77a` |

#### Compare grouped small units against OpenZFS

**Keep the grouped layout off master.** Compared with stock TideFS, it
reduced the median 4 KiB direct-read latency by 71%. It raised full-file
direct-read p95 in every pair. OpenZFS completed every synced replacement
wave through export in less than 83 ms; the fastest grouped wave took
232 ms. The byte reduction does not close either of those gaps.

Four rounds rotated four arms. The grouped and disabled arms used the
same executable and different formats. Stock used a separate build from
master. OpenZFS used a single 128 KiB-record dataset with `ashift=12`,
`checksum=blake3`, `sync=standard`, and compression, deduplication,
encryption and atime off. All arms used fresh 512 MiB preallocated loop
members backed by ext4 on the same six-vCPU Linux guest. Member lengths
were equal; usable Pool headroom and integrity layout were not. No test
filled a Pool or simulated a power cut.

Each wave wrote twelve 128 KiB files, called `fsync()` on each file and
the directory, and exported. After reopening and verifying every file,
the fixture repeated the wave with distinct replacement bytes. It then
reopened read-only and verified each read, the final namespace and the
full files. The grouped arm persisted 24 tagged mappings per run. Both
other TideFS arms persisted none. All 16 comparison runs and eight
same-arm controls completed exact checks.

| Arm | Create / replace through export (ms) | Replace MiB/s | Per-file replace sync p95 (ms) | 4 KiB buffered p50 / p95 (µs) | 4 KiB direct p50 / p95 (µs) | 128 KiB direct p50 / p95 (µs) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Grouped | 263.48 / 263.31 | 5.75 | 18.03 | 179 / 224 | 170 / 221 | 692 / 1,225 |
| Stock TideFS | 301.84 / 224.97 | 6.67 | 16.53 | 568 / 642 | 580 / 644 | 578 / 699 |
| Same build, disabled | 287.98 / 287.28 | 5.22 | 17.42 | 565 / 682 | 557 / 630 | 664 / 877 |
| OpenZFS | 87.58 / 82.09 | 18.27 | 10.41 | 14 / 343 | 13 / 29 | 42 / 139 |

Each cell is the median of four run-level measurements. The per-file
sync timer includes open, write, `fsync()` and close, not directory sync
or export. The replacement-wave timer includes both. Read timers measure
individual `preadv` calls. Each arm ran 48 buffered 4 KiB reads before
48 aligned direct reads, then twelve full-file direct reads. The buffer
and cache states match at the application boundary, not at the member.
The loop reported no read sectors during the TideFS read passes; OpenZFS
read about 1.5 MiB during the buffered phase and no sectors after it. The
grouped buffered p95 beat OpenZFS, but its median and full buffered phase
both took longer. Its direct p95 was 7.5× OpenZFS for 4 KiB and 8.8× for
128 KiB. These are results on the tested cache states, not cold-device
estimates.

During replacement through export, the loop counted 73 flushes on both
experimental arms, 49 on stock TideFS and 22 on OpenZFS in every round.
Do not charge the experimental base's extra 24 flushes to the unit table.
Against its own disabled control, the grouped arm changed wall time by
+0.6%, −1.7%, −19.6% and +3.2%. Against stock it lost all four pairs.
Against OpenZFS it took 2.83–3.65× as long, with at most 0.72 percentage
points of paired guest-steal difference. No ratio was corrected for
steal. The same-arm controls ran with the idle burner active after its
restoration; they expose contention sensitivity without setting the
noise budget for the four comparison rounds.

**Keep the unit size separate from allocation, but stop tuning this
layout in isolation.** The grouped and disabled arms show that smaller
verified units can help 4 KiB reads without mandating another seal. The
full-frame path and ordered publication still do most of the work in
the slow phases. A replacement must demonstrate gains against current
stock and matched OpenZFS through those phases, keep the exact current
format's refusals, and qualify the host-wide READ and WRITE paths.

| Artifact | Revision or SHA-256 |
| --- | --- |
| Stock source | `ccd9ebccfc632b73429576a98891d9faa6ae4939` |
| Stock release CLI | `4af4046b7ffc758ac501f0e195d821667bf67a846dc95d9655b798145054ba16` |
| Fixture on private branch | `5be79b116a1591f6df1abb673e63dccb5ad59960` |
| Carrier | Linux `7.0.0-44-generic`; ZFS tools `2.2.2-0ubuntu9.5`, module `2.4.1-1ubuntu5.1` |
| Four rotated rounds | `652456b6f8f05731dca908b2caa66314295a0021fd919f8d41af6995fee79d00` |
| Burner-active controls, separate | `ca50da81dbad2cb6a7049022254f00697e5b0c4a1df70cad8598f9e32f786b69` |
| Run order, counts, latency and paired differences | `8df8680750d636db3b9fe2db4cda42720c44c41e9b5625bbeee2f81cf5b232be` |

#### Bound the metadata work for a fixed read window

Use fixed logical leaf spans for the first prototype, not a split by the
number of present extents. A missing sparse leaf does not shift its neighbors.
Only authenticated parent or file metadata can establish a hole or EOF.
For the measured 128 KiB chunks, start with 32 chunk numbers per leaf (a
4 MiB span), parent fanout 32, and a 4 KiB budget per framed page on one
raw member. Keep exact references rather than targeting fanout 64 by
compressing their identities. The trial budget is:

| Part | Bytes | Contents |
| --- | ---: | --- |
| Shared page fields | 128 | Page kind and level; Pool and member GUIDs, Pool incarnation, topology; dataset, inode, inode incarnation; logical base, chunk size, and present-slot bitmap |
| Each reference | 104 | Raw key, member offset, allocation birth, raw sequence, frame and payload lengths, raw checksum, and expected payload digest |
| Raw record envelope | 224 | 96-byte header, 16-byte footer, 112-byte integrity trailer |
| **Full 32-reference frame** | **3,680** | **416 bytes remain before the 4 KiB limit** |

Use the same reference budget for data in leaves and mapping pages in
parents. The parent authenticates each child's range, type, and identity;
bitmap slots have fixed logical ordinals, not file-dependent ranks. Derive
the logical length from the selected file size and canonical plain chunk
geometry. Bind the file version and size in the selected file root, not in
every retained page: that root must authenticate the exact page chain for
its view. This allows copy-on-write reuse of unchanged pages without
allowing a cached old view to authorize a new one. Check lengths before
narrowing them to the proposed row's 32-bit fields. Do not treat this size
table as an encoder or a claim that arbitrary redundancy fits.

[AuthenticatedMappingBudget.v](../../proofs/local-root/AuthenticatedMappingBudget.v)
checks the byte count, including why 64 rows with the same fields need
7,008 bytes. [AuthenticatedMappingGeometry.v](../../proofs/local-root/AuthenticatedMappingGeometry.v)
checks the touched ranges. An uninterrupted sequential cursor in one view
walks once per touched leaf without assuming shared ancestors stay resident.
The aligned 8 MiB window from 4 MiB covers two leaves. With one parent
level it costs up to four pages (16 KiB). With fanout 32, the dense 256 MiB
fixture needs two parent levels, so the same window costs up to six pages
(24 KiB); an unaligned 8 MiB window can need nine (36 KiB). Nine parent
levels can cover 64-bit byte offsets and bound an unaligned window to
30 pages (120 KiB). That is a geometry ceiling, not a supported file-size
limit. Count the selected-root read, carrier alignment or allocation costs
beyond the frame budget, decoded scratch, and retries separately.

Choosing 32 over 64 keeps one framed page small enough for a bounded
software read without giving up the verification fields. The cost is an
extra walk level sooner on wide files and more paths to update when writes
are scattered. Batch changed paths in the same Pool commit and reuse a
verified common ancestor within the bounded traversal if it pays for
itself. Do not assume either optimization in the page counts or pay for it
with a global cache lock. Test cold small reads and concurrent checkpoint
writes as well as streams; one small read can still straddle two leaves.

The installed path requested 0.32–5.00 MiB of manifest payload for the
same 8 MiB window as file size grew from 16 to 256 MiB. The page calculation
is not an I/O or latency comparison. Keep one retained leaf per cursor and
charge parent traversal and decoded scratch as well as encoded bytes. Admit
new work before fetching, and split a crossing request into bounded slices
without allowing a later slice to use an obsolete view. Under pressure or
interleaving, count additional walks explicitly; the uninterrupted bound
must not justify an unbounded retry loop. Start with this geometry rather
than extra read-ahead or a full-tree cache; measure small random reads,
wide streaming, and publication cost before retaining it.

The [raw copy-on-write fixture](../../validation/performance/hosted-singleton/HOST-SELECTOR-PAIR.md#test-a-fixed-mapping-through-raw-selection-and-relocation)
checked one changed path, sibling reuse, and exact reopen at the receipt
selector's process cuts. It also exposed a limit of persisting an offset:
a raw checkpoint moved a selected leaf while preserving its raw sequence.
The old file reference failed and the sibling still read. The
[stable-reference fixture](../../validation/performance/hosted-singleton/HOST-SELECTOR-PAIR.md#resolve-stable-mapping-references-through-the-selected-inventory)
kept the same file root through separate leaf and receipt moves. The
selected inventory supplied the addresses under one raw generation pin.
A same-key rewrite did not satisfy the old reference. Use this separation
for the next mounted trial. Bound inventory lookup and replay, and keep
the exact physical pin through dispatch and completion.

The [mounted overwrite control](../../validation/performance/hosted-singleton/HOST-SELECTOR-PAIR.md#overwrite-one-mounted-range-with-a-retained-snapshot)
verified exact live and retained snapshot bytes through the current
checkpoint, including before- and after-selector process cuts. It also
priced the same 4 KiB overwrite against OpenZFS. For a stable-mapping
candidate, replace the changed file's mapping inside the existing
checkpoint. Keep dependency sealing, extent and grant accounting,
retirement, and the root selector under the same owner. Reuse the
control's recovery cases before comparing latency and member writes.

The [mounted claim comparison](../../validation/performance/hosted-singleton/HOST-SELECTOR-PAIR.md#price-the-stable-mapping-before-replacing-the-flat-claim)
shows why admission must know the selected shape. For the trial geometry,
the existing flat claim underfunded the fixed path on a 256 KiB file and
covered it on a 32 MiB file. Charge the bound for the selected shape in
the existing claim before accepting dirty bytes. A later plan may use
less credit, but a change of shape must not spend credit the caller never
secured. Do not select by the measured crossover: it omits conversion,
checkpoint dependencies, and topology-dependent member credit.

The [mounted debit trial](../../validation/performance/hosted-singleton/HOST-SELECTOR-PAIR.md#debit-the-selected-mapping-budget-in-the-mounted-pool-ledger)
charged the proposed budget in the existing ledger. An artificial
ceiling one unit short refused a write without altering the earlier
accepted edit. The same owner reused the credit after that edit's
checkpoint. The trial still wrote the flat format. A writer for the new
layout must bind the held budget to its selected predecessor and present
the full dependency plan to the Pool before issuing member writes.

The [funded raw seal trial](../../validation/performance/hosted-singleton/HOST-SELECTOR-PAIR.md#seal-stable-mapping-tiers-under-the-selected-raw-pool-owner)
used one raw Pool owner to seal the changed chunk and two mapping pages.
It supplied the exact checked birth to each later tier. This avoided
predicting a raw sequence from a receipt generation or storing an offset
in the mapping. The trial paid a data barrier for each tier. Use it as a
correctness control, not a reason to require those barriers on the
mounted path. That path still needs one funded dependency plan and one
filesystem selection, with no second writable layout.

The [serial mounted trial](../../validation/performance/hosted-singleton/HOST-SELECTOR-PAIR.md#keep-the-serial-mounted-stable-root-as-a-correctness-control)
connected the claim and selector for a two-row stable root. It recovered
exact bytes but issued more flushes and had a worse sync tail than the
shared-WRITE flat control. Keep the trial off the production path. Derive
stable birth identities as part of the one member append plan and verify
the batch before selection. Price receipt renewal separately so a fresh
import can fund the same operation as a warm owner.

The [combined seal trial](../../validation/performance/hosted-singleton/HOST-SELECTOR-PAIR.md#seal-the-stable-leaf-and-mapping-in-one-append)
computed both raw sequences in the Pool's append plan and verified them
on readback. It recovered exact bytes and removed one dependency barrier,
but still issued more flushes and had a worse sync tail than the matched
flat control. Price receipt renewal independently and test including the
filesystem checkpoint dependencies in the funded append. Preserve the
separate ordered selection barrier.

The [receipt-window trial](../../validation/performance/hosted-singleton/HOST-SELECTOR-PAIR.md#fund-receipt-renewal-once-for-the-mounted-mapping-burst)
priced the marker separately and used the ordinary bounded generation
window. The widened marker kept the same readback and reopen rules. It
removed the second renewal path from the matched workload and brought
flush counts back to the flat shared-WRITE control. OpenZFS still had a
substantial latency lead. Preserve the measured receipt policy while
isolating checkpoint preparation and selection in the next comparison.

The [signed prefix fixture](../../validation/performance/hosted-singleton/HOST-SELECTOR-PAIR.md#seal-the-mapping-with-the-signed-filesystem-checkpoint)
sealed the leaf, mapping, signed transaction, and typed filesystem root
in one funded append. Cold reopen returned the predecessor until the Pool
selector ran. The fixture did not use mounted `fsync()`. To qualify that
route, include its allocation and reclaim changes in the same candidate
and hand off selection through the existing host WRITE path.

The [mounted combined checkpoint](../../validation/performance/hosted-singleton/HOST-SELECTOR-PAIR.md#use-one-shared-checkpoint-for-the-mounted-mapping)
now carries the mapping, allocation, and reclaim work to the existing
host WRITE selector. It removed a flush per edit without improving the
matched sync tail. Keep it as an experimental correctness control.
The [phase and read-count trial](../../validation/performance/hosted-singleton/HOST-SELECTOR-PAIR.md#separate-retained-reads-from-checkpoint-and-selector-time)
removed one full retained read. The prepared append and barrier still
held the owner longer than the duplicate read. The
[separate mounted holds](../../validation/performance/hosted-singleton/HOST-SELECTOR-PAIR.md#the-same-pool-read-stalls-before-selector-handoff)
showed that neither the append nor its prepare barrier can stall under the
current owner without delaying a disjoint same-mount read. That read
proceeded once the owner posted selection.

The [hosted prepare trial](../../validation/performance/hosted-singleton/HOST-SELECTOR-PAIR.md#park-the-mounted-prepare-on-host-write)
kept the qualified same-Pool read moving under both holds. It exercised
this two-stage handoff for one bounded mapping edit:

1. The owner reserves the exact frontier, freezes the bounded coalesced
   prefix and witness plan, and submits them to the existing host WRITE
   queue. The worker holds delegated import custody and can write only the
   prepared ranges and sync that member. It cannot name a new root in the
   normal selector copies. Account for queued bytes as well as running jobs.
2. The owner collects the prepare result and checks the original
   predecessor, member, frontier, witness, and prefix from media. Only
   then may it post the existing normal-selector request. The native
   receiver must poll the new completion source under the same original
   sync reply and deadline; an fd from the prepare stage cannot stand in
   for the selector completion fd.

A refusal before transfer must preserve accepted dirty work. Unknown
execution must fence mutation and retain delegated custody until member
I/O is terminal. A late status cannot grant a retry or advance selection.
The abstract `PostedMappingPrefix.v` model on the experiment branch
checks these ordering rules given trusted inputs. It does not prove the
transport or implementation. The [two-Pool trial](../../validation/performance/hosted-singleton/HOST-SELECTOR-PAIR.md#share-prepare-and-read-capacity-across-pools)
verified shared capacity for the qualified requests. The [matched run](../../validation/performance/hosted-singleton/HOST-SELECTOR-PAIR.md#compare-parked-prepare-with-openzfs)
missed the OpenZFS performance gate. Offloading a barrier lets reads
progress, but still leaves the barrier on the sync's critical path.
Keep the prototype off `master`. Cold reopen remains a trial fence for
tentative layout failures, not a production retry contract.

The [two-edit commit trial](../../validation/performance/hosted-singleton/HOST-SELECTOR-PAIR.md#seal-two-ready-mapping-edits-under-one-selector)
shared those two barriers across already-buffered edits. It matched
OpenZFS's active flush count while missing the sync latency target. The
[first-sync trace](../../validation/performance/hosted-singleton/HOST-SELECTOR-PAIR.md#measure-the-first-sync-separately)
found substantial owner CPU time before submission, including reclaim
planning and signing. Keep prepare-before-selector ordering. Reduce
repeated predecessor verification and staging work before widening the
cohort. A wider cohort also needs a quote that can refuse without leaving
a tentative live layout.

The [reclaim phase split](../../validation/performance/hosted-singleton/HOST-SELECTOR-PAIR.md#separate-selected-page-checks-from-queue-encoding)
put selected-page verification ahead of successor encoding as a cost
worth reducing. A bounded exact reader slowed the check. The
[packed-page trial](../../validation/performance/hosted-singleton/HOST-SELECTOR-PAIR.md#pack-reclaim-pages-without-weakening-the-sync-check)
cut the page count but did not cut median verification CPU time or meet
the OpenZFS target. Keep the [foreground damage check](#preserve-file-sync-damage-refusal).
The [changed-path design](#price-the-exact-changed-paths) can reduce fold
preparation work, but its inherited references cannot replace a fresh
check of selected media before a file-sync reply. Measure the actual
verified frames and bound selected bytes before another layout trial.

The [record-size control](../../validation/performance/hosted-singleton/HOST-SELECTOR-PAIR.md#check-whether-smaller-records-improve-first-sync)
reduced member writes with the same first-sync work still in the path.
The [borrowed leaf trial](../../validation/performance/hosted-singleton/HOST-SELECTOR-PAIR.md#verify-paired-plain-leaves-without-copying-them)
did not show a repeatable latency gain. Require the candidate to bound
both payload and mapping work per edit, rather than choosing a smaller
grain for an entire file. Account for the exact publication and reuse
work in the [complete overwrite cycle](#specify-the-complete-overwrite-and-reuse-cycle).

#### Remove truncated mappings before publishing the new size

A shrink must change the live mapping, not just lower EOF. With fixed
plain chunks, keep the full prefix, unlink complete suffix subtrees, and
replace the one materialized chunk that straddles the cut with a verified
copy of its retained prefix. A cut at a chunk boundary, or through an
authenticated hole, needs no payload rewrite. Publish the exact changed
mapping and size together through the selected file root. An unselected
replacement does not change the live view. A snapshot retains its own root
and continues to see the old bytes.

Growth makes the new range read as zero until written. If growth changes
an existing partial data chunk's canonical length, prepare a replacement
with that verified prefix and a zero-filled tail. Do not reattach the old
extent even if a snapshot still holds it. This keeps the plain extent rule
that the verified stored length matches the selected logical chunk length.
For reads spanning the resize boundary, validate the entire reply against
one authorized view and its dirty state. An old physical lease preserves
custody, not permission to supply stale bytes or an old EOF. A failed
metadata read or failed authentication is not an authoritative hole.

[AuthenticatedMappingResize.v](../../proofs/local-root/AuthenticatedMappingResize.v)
checks the logical effect: exact prefix, zero live tail after regrowth, and
unchanged snapshot bytes. Its negative control shows why changing EOF alone
can expose the old tail. The model also checks that at most one chunk
straddles a cut. It does not implement subtree edits or establish durability.
A carrier test should shrink a nonzero file inside a chunk, sync and reopen,
then regrow and verify the live bytes and the retained snapshot. Repeat at a
chunk boundary and across a held read.

Budget at most one boundary payload rewrite per resize, plus the changed
mapping path and publication dependencies. Unlink whole suffix subtrees
without loading their payloads. Queue their retirement under the existing
protection and custody rules; charge the remaining work rather than counting
it as free space. This bounds foreground payload work on small hosts. At
checkpoint scale, a resize storm or retained snapshots can still exhaust
metadata or retirement credit. Reserve space for the commit and a durable
retirement entry before admission. Charge the later drain and recovery work
when comparing performance at equal guarantees.

### Select file ranges, not a serialized allocator

The [paired overwrite census](../../validation/performance/hosted-singleton/HOST-SELECTOR-PAIR.md#attribute-paired-overwrite-bytes-to-raw-member-records)
found twelve 128 KiB replacement bodies for twelve 4 KiB edits. Sharing
six publications with the paired path did not avoid those replacements.
The new mapping must avoid copying unchanged bytes without increasing
commit work in proportion to the file size or the number of earlier edits.
On the same paired workload, require twelve short replacement bodies, no
whole-chunk rewrite for isolated edits, and no extra selection or barrier.
Compare loop-device bytes and first-sync latency against both the existing
paired path and OpenZFS. Count read amplification and pinned old frames
separately. A lower append total alone does not qualify the format.

A mounted 4 KiB write into a synced unwritten reservation should not have to
rewrite the other 124 KiB of a 128 KiB record, or describe unrelated parts of
the file again. In one commit late in the 96 MiB member test (16 MiB grant,
64 MiB competitor already durable), the raw member accepted 298,442 bytes:
131,340 for content, 122,915 for the extent map and 24,592 for the transaction
manifest, before counting the remaining records. Paging the serialized extent
map helped, but a trial still stopped with 9,003,008 granted bytes unwritable.
These are append costs and a single trial, not live-space usage or a bandwidth
comparison. Do not select the paged format on that evidence.

The mounted commit currently calls `sync_extent_allocator_to_state`: it
looks up the whole dirty inode and assigns fresh local IDs to its entries.
`ExtentMap::serialize` writes the ID-to-range table and the range map.
`allocator_from_committed_extents` restores the live allocator from the range
entries. Separately, the content manifest names the frames that supply the
bytes. Splitting either serialized stream at byte offsets preserves that work.
Changing the global record size to 4 KiB instead would trade the small-write
problem for many more placements and receipts on a large sequential write.

**Proposed representation for plain local files.** Use the fixed logical tree
above. Its selected file root binds size, incarnation and mapping. In a 128 KiB
span, a dense write can use one immutable frame. An isolated aligned 4 KiB
write can use one small frame. For a mixed span, a bounded leaf describes up
to 32 logical units, naming the exact source frame and source offset of data
and distinguishing holes from charged unwritten ranges. Represent a contiguous
run once where the source frame, offsets, allocation state and custody permit.
When packing permits, keep a dense mapping in the existing parent slot;
materialize the subpage only for a mixed span. The earlier 3,680-byte budget is
for plain exact references, not this new encoding: count offsets, charged masks,
edge ranges and envelopes in the encoder before choosing its capacity.
A reference points straight to data, never to the preceding file version. No
chain of overlay records to replay, and no global switch to small frames.
Preserve written zeros as allocated where the operation requires it. Preserve
byte-exact range ends, including KEEP_SIZE reservations past EOF: slot coverage
is not permission to round a user's grant outwards. A partial-unit write must
verify and preserve its unaffected bytes (or establish zeros from the selected
mapping). A large frame without authenticated subunits still requires whole-
frame verification to serve a slice. Sharing saves a write, not that read.

Keep one selected source for each fact. The file map owns logical ranges and
which immutable bytes they name; the Pool owns physical placement, custody
and capacity. Derive lookup tables and FIEMAP from the selected mapping plus
legitimate live changes. Do not drop allocation births, sharing, quota,
reservation or retirement state because a runtime lookup ID is disposable.
Select changed pages, file size, grant conversion and their Pool accounting
together under the existing root. Snapshots retain their own paths. A missing
or damaged selected frame is an integrity failure, not a sparse zero. Do not
retain both the old manifest and the new map as independently writable truth.

**Space must be usable on each required member.** Fund the durable growth of
all outstanding grants *and* working space for one safely serialized conversion
(or the sum for admitted concurrent conversions). Include the new data and
metadata, receipts, allocator updates, selector, and any relocation needed to
produce an installable run. Before admitting a sibling or a new snapshot, check
what it would actually keep pinned. A replaced frame shared by a surviving
slice, a snapshot or a reader cannot pay for the next conversion. Only verified
retirement can return credit. A byte total is necessary but not sufficient:
fragmentation, snapshot pressure and the allocator's progress bound still need
carrier evidence. This does not reserve worst-case lifetime append traffic for
every future `fsync`, nor assume that obsolete history is already free.

[FileRangeReplacement.v](../../proofs/local-root/FileRangeReplacement.v) checks
that splitting a run preserves the predecessor's source offset outside the
write, reads the replacement inside it, and does not turn a failed verification
into a hole. It also checks a one-member space inequality **given** a bound on
permanent growth and separately funded staging space. It does not derive that
bound, implement a tree, or prove that a reservation can be honored.

Start with the uncompressed singleton carrier: convert one aligned unit in the
middle of both a reserved run and a dense nonzero frame, select, cold-open,
and read both neighbors and the retained snapshot. Cut before and after root
selection; fail on a damaged frame or wrong slot. Exercise partial-unit writes,
punch, shrink/regrow, and full and incremental receive before switching the
format. Compare the 4 KiB sync loop **and** the 1 MiB sequential control on the
same 96 MiB member. Require the whole grant and exact peer data after reopen;
count total member bytes, pages rewritten, pinned bytes, refill/checkpoint work
and tail latency. A proof about a slot, a smaller frame, or less work charged
to the foreground alone is not acceptance.

#### Use one range contract in the ordinary writer

Retain the existing chunked format as the control. Its `chunk_index`
locates both the logical chunk and the stored object. The row length is
fixed by that position and EOF. A mixed mapping needs two coordinates:
a logical range and a checked source offset into a frame. Do not assign
new meanings to legacy chunk indices or use a short row where the legacy
decoder expects a full one. The
[offline overwrite](bounded-metadata-publication.md#plan-an-aligned-overwrite-against-authenticated-mixed-spans)
shows that the short write works in the mixed map. It also shows why the
ordinary patch decoder cannot use the test wire as its predecessor.

Use a versioned layout under the existing selected file root. For legacy
rows, expose the implied source range at offset zero without allocating a
second map or changing the disk bytes. For a mixed span, resolve each run
to an immutable frame and its source range. Keep logical allocation state
separate from frame custody: overwriting one of the slices of a dense frame
can change logical accounting without returning any physical space. A hole
or unwritten grant has no data-frame reference. An unverifiable data run
must fail, not turn into a hole. Keep the existing Pool birth identity and
current receipt checks when resolving a frame. Retained roots name the
same immutable identities; append credit returns only when the Pool can
reissue the storage safely.

| Current owner at `8b66b337bf` | Required handoff |
| --- | --- |
| `MountedContentReadAuthority::read_patch_predecessor`, `LocalFileSystem::rewrite_content_with_patch_batch`, `write_mounted_content_with_patch_batch` | Read the selected layout under the existing inode, version, and receipt authority. Take the patch from the ordinary writeback path. Reuse unchanged runs; encode new data only where required. Keep the existing legacy fast path. |
| `content_allocation_entries_for_layout`, `rewrite_side_state_after_content_write`, `obsolete_extent_keys_after_receipted_full_replace` | Use logical coverage for grants and capacity decisions. Compare exact frame sets for retirement candidates; the existing comparison by logical chunk index is valid only for legacy rows. Do not let a candidate refund physical credit. |
| `validate_versioned_content_with_pool_in_keyspace`, `recover_canonical_committed_state_for_dataset`, `fold_selected_raw_intents` | Check the selected range map and its frame identities before replay or repair can write. Reuse the same patch rules when folding intent; one Pool publisher selects the existing root. |
| `collect_canonical_reclaim_keys` and the Pool retire path | Check protection from selected and retained roots, plus in-flight custody. Reclaim a physical frame only after its last protection expires and the Pool checks the exact birth. |

First wire the range contract into a real ordinary patch consumer with
legacy bytes unchanged. The feature-off path must keep its format and
allocation and copy bounds. Then qualify the new format behind an explicit
incompatible dataset capability: an older reader cannot interpret these
selected bytes, even read-only. Check mount, inspection, reclaim and
transfer entry points; unsupported readers must refuse before mutation.
Keep the trial's writable-open guard until the mounted writer, replay and
retirement can all consume the selected layout. Do not enable writable
mixed roots merely to obtain a performance sample.

For the mounted comparison, hold the same dense sibling, initial layout,
retained snapshot, sync contract, and member geometry. Compare against both
the legacy whole-chunk writer and matched OpenZFS. Count reads as well as
writes: without authenticated subunits, checking a surviving slice still
reads the whole frame. Include the next ordinary edit after cold reopen,
then snapshot release and a second reopen. A byte-damaged surviving frame
must refuse before writeback, selection or release. A smaller append with
more reads or no sustained refill is not by itself a performance win.

#### Count allocation rebuilds and cold hydration on the mounted writer

A mounted 4 KiB overwrite rebuilt 34 allocation rows in a dense 32 MiB
file. Of those, 31 matched the predecessor exactly. The same operation
on a sparse 32 MiB file rebuilt five rows, two of which matched. The
writer paid for the allocated ranges it already held, rather than for
logical file length alone.

Each ordinary buffered FUSE fixture synced a 4 KiB, a 128 KiB, and a
4 KiB overwrite, in that order. The edits did not grow the file or
change its allocated-block count. The sparse fixture allocated the
first 2 MiB and the last 128 KiB, and all edits landed in the first
2 MiB. The trace compared complete logical allocation rows, including
their locators and flags. These rows are distinct from content chunks
and Pool frame receipts.

| File | First 4 KiB rebuild: prior / new / exact retained rows | Encoded map bytes, first sync | Live rows hydrated after owner loss | Snapshot rows decoded |
| --- | ---: | ---: | ---: | ---: |
| Dense 2 MiB | 2 / 4 / 1 | 499 | 8 | 2 |
| Dense 32 MiB | 32 / 34 / 31 | 5,111 | 38 | 32 |
| Sparse 32 MiB | 3 / 5 / 2 | 608 | 9 | 3 |

Every measured sync rebuilt the target inode's complete normalized
allocation map and encoded one new map object without reusing its
predecessor object. After `SIGKILL`, read-only import decoded the live
and snapshot maps and hydrated the full live map. It verified the live
file, allocated-block count, guard file, and original snapshot bytes
without changing the canonical receipt selectors. The fixture used the
existing format and normal mounted path; the private build only counted
work. These are row and encoded-payload counts, not physical I/O,
timings, or an OpenZFS comparison.

Start the mounted range-delta comparison at the dirty inode's
allocation handoff. Preserve logical ranges, flags, exact locators, and
snapshot protection while comparing the changed range against the
retained rows. Keep legacy encoding and cold hydration as controls.
A trial that only moves the full rebuild into serialization or recovery
has not reduced total work. Count those stages separately before using a
new selected format.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Base and private instrumentation | `9e53362badfcc9529cf8840e984f046e8bfea3c0`, `0a53489f154a131326c63ceebfe81512b4eb9536` |
| Linux executable | `0ab780458672576d6e64b5c96babe2ac3efc81861b3098a1a50b9bf341131fee` |
| Mounted fixture and runner | `3135eadb6ff40ff5c32e0f8ea91d459c48b32e5de92d8004e4c42484c16faecd`, `b9e32ecf44dff989f09f2e1084f83966b8cb5540900c13f0863859bf9a215afb` |
| Three mounted write and recovery runs | `81fb4561fd5ba0f7d6b94558279b796af6001cba6c32a75caee6cb6fa5980d89` |

#### Build committed allocation maps from ordered live rows

The ordinary allocator already supplies ranges in logical order. In the
legacy commit path, the constructor checks every pair for overlap, sorts
the rows, and searches the free-range list for each allocation. The trial
checks each row against the previous end and builds free gaps in order.
It feeds normalized rows to the existing tree builder and keeps the
legacy format, including its extent IDs and refcounts.

The ordered builder produced byte-identical map bodies in 12 mounted
syncs across four fixtures: dense 2 MiB and 32 MiB files, a sparse 32 MiB
file, and the same sparse layout with a 128 KiB unwritten reservation.
Each fixture ran with the trial off and on. Both arms preserved the live
file, guard file, snapshot, and allocated-block count after owner loss
and read-only import. The reservation reads as zeros and keeps its block
charge; the test did not convert the reservation. The extent-map crate
also passed 442 native tests, including wire and free-gap comparisons up
to the trial cap of 4,096 rows. The model checks ordered non-overlap; it
does not model wire encoding or recovery.

The ordered build removes redundant work within a full-map rebuild.
For the first dense 32 MiB overwrite, it replaces 561 pairwise overlap
checks with one ordered validation pass over 34 rows. It still rebuilds
all 34 rows, encodes the same 5,111-byte map object, and hydrates all 38
final live rows on reopen. The mounted wire comparison ran both builders
before selection, so it cannot establish a latency or throughput gain.
Keep the trial private. The next comparison needs to reuse unchanged
allocation ranges across publication, rather than make another full-map
pass cheaper. Count replay separately and keep the legacy output as the
control.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Base and private prototype | `c622a73ecbee5baf517c162e36f94174e43a35ff`, `3074bbfe224c3645fe10a26915f6b2046a09698d` |
| Linux mounted executable | `c61f74c7e8967c6874d7dcf4f8ca939c54483634fcd3a889da86fc3479e1c535` |
| Dense and sparse mounted comparisons | `e11abab449834c2a187a6ae695302f7137e3f1ee4a17e15f27f4fad16982404b` |
| Mounted unwritten reservation comparison | `7af974d5cac8436de85a45bb9f492251a721933b03834ff5d3593fc4a8a9c7c4` |
| Native extent-map suite | `b4ed7af2fec4b7f40d92e8f1bb82a95f4e505b5b775d4a5c5d4f30a64da5efe7` |
| Rocq ordered non-overlap model | `188ff29b8a0705f491438ebf47623e533fe60658944f3f1f58e1f9b5badb1bcf` |

#### Keep a narrow live allocation edit inside its tree

On the dense 32 MiB fixture, a mounted 4 KiB overwrite installed three
allocation rows and finalized one without rebuilding the live tree.
The legacy edit collected all 32 predecessor rows, then the legacy
finalization rebuilt the 34-row result to update one value. The trial
uses the same allocator, with no change to receipt or disk formats.

The local replacement accepts a write contained in one B-tree row.
Its leftmost result keeps the old key. It inserts the replacement and
any surviving fragments without changing the other rows. It falls
back if the edit crosses a row boundary, would coalesce with another
row, or needs a representation change. A separate bounded finalization
changes only the selected pending values using the same checksum and
birth as the control.

At write admission, both arms still held two strong references to the
allocator. `Arc::make_mut` therefore cloned the allocator, including
its per-inode maps, before the local edit. At finalization the allocator
had one strong reference. Publication still rebuilt and encoded all
34 rows for the first 4 KiB overwrite. Read-only import hydrated all
38 live rows after the third overwrite. The row counts describe those
stages separately; they do not measure end-to-end speed.

The eight mounted runs used dense and sparse files, including one with
an unwritten reservation. The trial took the local path on six of its
12 writes and nine finalizations. It compared each local edit's encoded
rows against the legacy result. Both arms recovered the exact live
file, guard, snapshot, and allocated-block count after owner loss.
The 442 extent-map tests included a comparison across tree nodes and
refusal outside the trial's bounds. The abstract model checks contained
replacement keys and charged bytes, not the Rust tree or replay.

Keep this trial private. Any next candidate must avoid cloning unrelated
maps at write admission without losing the rollback predecessor or the
reader's view. It must also bound the retained allocation work at
publication; saving a live-tree rebuild alone does not meet that gate.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Base and private prototype | `ac92d1027958aff71e917c820739bfa5eed853bd`, `69ce950ade33a3417cad5c8083fc944c2098c99f` |
| Linux mounted executable | `c50587537997866323bb30c6159fa4aa6391de8ba8f3764f05985b124c7abb0d` |
| Mounted fixture and runner | `27c55d0e2d3df5aab17df594864f5bd7d55162a90f5d389dc5286c9fce369bb1`, `e2512d7abdc74842e86ed7f0355f374779e600ea6a40d9ab349dd0aadd670cb9` |
| Eight mounted write and recovery runs | `bc06af9ac37dbdae6c1fb0b1b372d31037ce9b95ffb9172efc1624a93eb6f918` |
| Native extent-map suite | `73e3033680615054040164e1f1a21ecbec743cfcd5d50897fd5d2a1231ab375f` |
| Rocq replacement model | `e48860f73316a42d574e923cda848bcb6d474abd18fef10499e88630d5a78335` |

#### Share unchanged inode maps across write admission

On a disposable singleton with ten populated inode maps, a mounted
4 KiB overwrite reused nine map instances containing 257 rows. The
control cloned all ten maps. Both arms retained the rollback predecessor
and an immutable allocator handle while the write updated the target
inode. The trial shares unchanged maps by reference and copies the
written inode's map on mutation. It still copies the top-level inode
index; it does not bound work within the written inode.

The strict FUSE comparison used two fixtures: a target and a guard, and
the same pair plus eight fragmented peer files. In all four runs an
injected pre-stage error invoked the existing rollback. The caller saw
`EIO`; the exact predecessor allocator, selected root, and append
frontier stayed intact. The harness retried the write on the same
mount and checked the file, guard, peers, block counts, and old snapshot
after owner loss and read-only import. The receipt selectors were
unchanged by read-only recovery.

The retained handle checks the allocation view used by mounted
namespace readers. The test did not park or route a concurrent FUSE
read. It also kept the legacy extent-map bytes, publication order, and
replay path, so it does not qualify a throughput improvement. The
native extent-map suite passed 442 tests, including a detached edit and
retry that preserved the old view.

Keep the prototype private. Adopt this boundary only if supported
reader lifetimes and an untraced comparison justify the remaining
index copy and inode-level copy. A design that bounds work on a large
written inode still needs to retain unchanged range pages through
publication and replay.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Base and private prototype | `e1b0ee062ff66de397411e62d15768764de73c7d`, `e83ef3636c25cbb9a6cd7ee60869bcd95e807990` |
| Mounted Linux executable | `689fe2f26c6bdc0df4a4925e8b6573694341d7ddf0f8665f6d57e1fdabe83ad5` |
| Mounted fixture and runner | `3ed0873db11b9512f04d69b6d85462494a3d9a029d195baf995a0000f7599e80`, `5f7fc99b8127f77349ef3be599d1c4763d07538bb83b78eff639b865c3fbbac6` |
| Four mounted rollback and recovery runs | `38a90a3bdc994dc41e9ecae951f24c7c05de52abddd663253a5f84df1084abbb` |
| Native extent-map suite | `ac0eb5dc1c531515b906e5fa9dcc4a1d53f48be248859db5432e36b26db6f7b9` |
| Rocq map replacement model | `e48860f73316a42d574e923cda848bcb6d474abd18fef10499e88630d5a78335` |

#### Revalidate a retained direct read after a write

A mounted 128 KiB direct read reached the existing asynchronous
retained-read path. The probe held its reply after member reads and
verification, before it reacquired the Pool owner. A 4 KiB overwrite
and `fsync()` completed on that mount while the read was still held.
The completion check distinguished two cases:

| Write while the read waits | Result on release |
| --- | --- |
| Overlap in the same inode | The write withdrew the retained open view. The read returned the new 4 KiB plus the unchanged remainder from the live file. |
| Another inode | The retained open view still matched. The read returned the verified bytes without fetching the live file again. |

A no-write control returned the original bytes. A negative control
skipped the check only for an armed read on disposable media. It
returned the stale bytes for the overlapping overwrite, and the fixture
detected the difference. All four runs recovered the exact live files
and old snapshot after owner loss and read-only import. The abstract
Rocq model checks reply selection when the binding changes.

The fixture used a writable singleton mount with `noatime`, a per-handle
`O_DIRECT` read, kernel writeback disabled, and configured Pool and host
worker limits. It used the existing Pool-local read executor. The hold
began **after** the raw member lease ended; this does not establish write
progress while a read pins member space, read progress during a held
publication, or shared execution across Pools. Preserve the completion
check when moving this path to a shared host executor. Test active pins
with the real host-wide lanes before widening the route.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Base and private instrumentation | `2f99126baa6c4a06c875c5af577967316b54500b`, `b7dbb1256050c37f3ff7d70bece9453bae500386` |
| Mounted Linux executable | `3914d28d36510e0fd4854617cc77bfa3876f4264e5c7253c3b53a4275880a3bb` |
| Mounted fixture and runner | `5790b3773fb25250a0ea38039eec0b5c6dfb6ad97e474559bca6254bdf6080bf`, `7423aa57ca7dd9d6ae811a15be85d673c2b7b47ee6702fc1f545cf0422fbcc1a` |
| Four mounted read and recovery runs | `a2526d22fb187b42ff2a046432cdb28f70c4142c3bb21488c8df26adfd0cf945` |
| Rocq reply selection model | `e70ed2b02bbb05140ba7ad843b0286e87e58d01206b3dd29392066a9b0b9e012` |

#### Publish an ordinary overwrite while a read pins its payload

The follow-up moved the hold to a prepared direct read that still owned
its raw generation lease. The fixture waited until the reader selected
the exact payload and receipt, then held it before payload I/O. Both an
overlapping 4 KiB overwrite and a write to another inode completed
`fsync()` before the fixture released the reader.

The predecessor payload still verified after release. An overlapping
write withdrew its open binding, so the read returned the updated file.
In both disjoint-write runs the read kept its binding and returned the
verified predecessor. All six runs, including two no-write controls,
recovered the exact live files and original snapshot after owner loss.
An exploratory no-write control returned exact bytes via the live path
after losing the binding; a held lease does not guarantee that the
owner keeps the open view registered.

This used the existing Pool-local executor and ordinary append space.
It did not force reclaim or any reuse of the pinned range. Keep the
raw lease through verification and the owner recheck at completion.
The next test must force reuse pressure while the pin is held, and
verify release and recovery on the shared host lanes before expanding
this path.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Private pre-payload hold | `2c600ba2e8f5ed3ade8663238c5b9c27be6f425b` |
| Mounted Linux executable | `fd063a1ad8d95c60327026382f3992aa5fa30c299b6c528136ba84ae7672901f` |
| Mounted fixture and runner | `8b3fc92acb65667868c36af0a50308aa004ff3ba1c9af4c09e5f08b77de4137f`, `fc4280ec57e1d9df0055d97e05a06c68fad2445efbcf0b0326172111ada8d442` |
| Two three-case runs, identical results | `3017e20eaae7e8aa7ebd1d7c7ed06d99da8218328515568c719febb54050b33a` |

#### Reuse the ordinary allocation index for retirement candidates

The ordinary receipt-producing rewrite already records the successor's
allocation keys. The candidate builds that index in the dataset's key
namespace and uses it to find predecessor frames that leave the live
layout. This removes the separate index by logical chunk position and
avoids rebuilding the allocation index to scope its keys. The old
manifest key is handled separately. A removed key is a reclaim candidate,
not a refund or permission to release its physical birth. The existing
snapshot, receipt and Pool reclaim checks remain in force.

The scoped-key test covers a retained frame, a replaced frame, and a
frame replaced by a hole in both root and named dataset key namespaces.
The baseline and candidate passed the same disposable Linux FUSE fixture
with a retained snapshot. Both required a reclaim read grant of six reads
and 2,504 bytes. The fixture refused checksum damage and a one-byte-short
grant, kept the dirty overwrite available for retry, and checked exact
cold reopen. Eleven focused library tests also passed. The checked Rocq
model describes dependency membership and last use, not media behavior.

Keep the candidate off `master`. Equal reclaim grants do not establish
end-to-end non-regression for heap allocations, copies, CPU, or latency.
The legacy format and mixed-span writable-open guard stay unchanged.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Baseline | `b3280dbc41` |
| Candidate on `experiment/ordinary-frame-rewrite-index` | `b19b09654c296290a0bcf48119b0bcbe26bd88ce` |
| Candidate Linux test executable | `3bb0838f7b13a1251c2aa9b01b619be072f45d04cd0b1eb0adc1b0eec01d9eb5` |
| Baseline FUSE log | `8a8b0d759982ebdd8df5f290ceb0838cb92c16dbe51dac4cc527318fece84f2d` |
| Candidate FUSE log | `9d3594441df7a86d2944ac25cb5a647de2e8fa6d6977ca5690c04159da127879` |
| Rocq check log | `c580bef1009ac5f3642c9b55fc1dc586b1d30c3ac10134c520d37535683786b5` |

#### Keep the rewrite index off the normal write path

This run measured **cache-disabled fallback**. The private mount layout
inadvertently disabled cache retention. Use the corrected comparison below
to assess the ordinary cache-admitted path.

The candidate did not establish a repeatable mounted write improvement.
Three runs per shape and carrier used fresh 128 MiB regular-file members
on the same disposable Linux guest. Each run seeded a dense 2 MiB file and
an independent peer, retained a snapshot, then timed 16 buffered overwrites
with one `fsync` after each write. TideFS used ordinary FUSE writeback with
128 KiB chunks. OpenZFS 2.4.1 used 128 KiB records, `ashift=12`, and no
compression. The carriers ran in rotating order. All 27 runs verified the
exact live bytes, peer file and snapshot after export and read-only reopen.

| Overwrite | TideFS baseline median / sample p95 | TideFS candidate median / sample p95 | OpenZFS median / sample p95 |
| --- | ---: | ---: | ---: |
| Aligned 4 KiB | 249.68 / 489.83 ms | 144.76 / 435.60 ms | 4.51 / 62.03 ms |
| 4 KiB across a 128 KiB boundary | 300.71 / 545.25 ms | 256.15 / 614.89 ms | 6.56 / 88.78 ms |
| Contiguous 1 MiB | 234.23 / 648.30 ms | 268.19 / 607.18 ms | 59.87 / 227.40 ms |

Each tail number is an order statistic of 48 observations. The candidate
lost at least one paired batch in every shape; its 1 MiB median was 14%
higher. These runs do not isolate the cost of the new index. The TideFS
owner's median bytes submitted to write syscalls differed by less than
0.1% between binaries in each shape. The owner counters do not measure
physical media I/O, heap allocations or copies. Nor does this sample
qualify performance on production devices or under sustained pressure.

Keep the candidate off `master`. Moving the retirement lookup into the
allocation index did not close the gap to the OpenZFS control. Keep the
legacy writer unchanged while testing whether bounded work on the affected
range and its exact retained dependencies removes work from the sync path.
Require no 1 MiB regression as well as a repeatable small-write benefit.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Baseline CLI | `cadf816ec7aaffd42921cefc4944ee3ff4a5f5537ec25c0cd0132b2d10f17833` |
| Candidate CLI from a clean target directory | `364d392becfb1d38cfe7612d55fddc3486378ff925231bda54a7d5ee3eaf29c2` |
| Mounted samples | `caf9d6328c405dc7eb31014c094ac5ae5a5eb61e23b7921c3c3123c84792c9bb` |
| Fixture | `ea58d7716d3b76d3bf733ac8fc9ff27087f6aaa63ebfcba1eebe5ec423dd6e0e` |
| Disposable runner | `ee05e0333d7f4d2409b2317fc8020354105f73b9e64561535830146ed408b087` |

#### Keep the cache policy on the same mount during comparison

The earlier runner placed `/run/tidefs` on a separate tmpfs from `/run`.
The cache governor rejects that mount crossing and disables retention.
The two TideFS binaries therefore compared the cache-disabled fallback.
The fallback is valid, but its results do not describe the ordinary
cache-admitted path.

A trace of the unchanged writer at `b5f5038710` isolated the effect on
fresh disposable members. The fallback's capacity admission issued 67
positioned reads requesting 2,119,118 bytes per sync in each of nine
samples. Those requests included all sixteen 128 KiB predecessor frames.
With `/run/tidefs` as a directory on the same private `/run` tmpfs, the
cache warning and all 67 reads from that call path disappeared. Both arms
reopened with exact live, peer and snapshot bytes. Keep the existing
cache refusal and strict fallback; do not remove integrity checks to
fix a benchmark setup.

In the cache-admitted trace, the aligned and cross-boundary overwrites
still had one and two large predecessor reads in patch preparation,
respectively. The full 1 MiB overwrite needed no predecessor payload in
that phase. All shapes retained the staged-batch readback and the
dirty-file manifest check. The trace identifies issued syscalls and
callers; it does not measure storage-device reads or prove any remaining
barrier redundant.

With the corrected runner, the same pinned binaries completed 27 more
runs. Each run checked the live and peer files and retained snapshot
across reopen. The runner also checked for the cache admission warning.
The workload, rotation, and sample sizes match the previous comparison.

| Overwrite + `fsync` | TideFS baseline median / sample p95 | TideFS candidate median / sample p95 | OpenZFS median / sample p95 |
| --- | ---: | ---: | ---: |
| Aligned 4 KiB | 47.54 / 98.16 ms | 38.96 / 210.47 ms | 5.40 / 57.74 ms |
| 4 KiB across a 128 KiB boundary | 36.17 / 250.26 ms | 33.93 / 130.15 ms | 5.77 / 143.70 ms |
| Contiguous 1 MiB | 148.39 / 373.63 ms | 88.87 / 283.26 ms | 22.83 / 87.16 ms |

The 1 MiB direction reversed with the corrected setup. The candidate
lost two of three aligned 4 KiB pairs by run median and had a higher
aligned sample tail. Neither this run nor the fallback run isolates the
cost of the index or measures heap allocations and copies. Keep the
candidate off `master`. Price the remaining patch preparation, staged
readback and ordered publication separately on a cache-admitted run.
Retain a labeled cache-disabled control for correctness and bounded work.

| Evidence | SHA-256 |
| --- | --- |
| Unchanged CLI used for member traces | `39b3027f34ba96b9b779016c7861e4bf114210deaeaa94f90b9197ff07487187` |
| Cache-disabled trace | `fdedacf4bb4797baa2e1b9c892fe25a2caad812408425628ccaca16899dbe493` |
| Cache-admitted trace | `3868d87d5a7de9605d8f850c83cfe7e073ed21d23331d9b38861fe57981e3646` |
| Corrected mounted comparison | `427028dfc75d8d45dd120ff6cb296485ca7259c7264083b7d540ab88f858a866` |
| Corrected fixture | `c431fdfb1d20326cf198225943c1e240eb35f86c516fa001f5c801986ff8c7f1` |
| Corrected runner | `373054f4756caefab3888383b27adc2eeae2d43350c3979cefc560f998bc8d20` |

#### Count the durability calls on ordinary overwrite sync

A cache-admitted Linux FUSE trace at `795d80e5cd` found three ordered
member sync calls in all 36 small overwrites and 15 of 18 contiguous
1 MiB overwrites. These are calls on a disposable file-backed raw
singleton, not a count of physical device flushes. Tracing libc alone
misses the two checkpoint calls: `RawPositionedIo::SingleAttempt` uses
`rustix` to issue `fdatasync` directly on Linux. A diagnostic-only build
timed that wrapper. The first run used member call stacks to identify
the two direct calls; the repeat collected stacks only for libc syncs.
All nine repeat runs verified exact live, peer, and snapshot bytes after
clean export and read-only import. No product behavior changed.

1. `sync_prepublication_batch` seals the data, content manifest, and
   their placement receipts. The Pool then verifies the staged batch
   against the submitted bytes and receipts.
2. `sync_raw_checkpoint_with_receipt_witness` seals the filesystem
   checkpoint prefix and the disjoint selector witness. The Pool checks
   the tail, witness, and prefix before selection.
3. `activate_prepared` rechecks the predecessor and witness. It writes
   both ordinary selector copies, syncs them, and checks their readback.
   The owner then completes the live file sync. The trace did not
   observe another member sync after selection in these samples.

| Overwrite | Samples on this route | Data barrier, median | Data barrier return to checkpoint barrier entry, median | Checkpoint barrier, median | Selector barrier, median |
| --- | ---: | ---: | ---: | ---: | ---: |
| Aligned 4 KiB | 18 | 14.33 ms | 42.16 ms | 11.15 ms | 5.04 ms |
| Cross-boundary 4 KiB | 18 | 11.40 ms | 16.64 ms | 10.02 ms | 3.29 ms |
| Contiguous 1 MiB | 15 | 21.94 ms | 55.29 ms | 9.48 ms | 6.30 ms |

The sixth 1 MiB overwrite in each repeat crossed an append span. Its
content seal issued two additional syncs from the span selector path.
Keep those three samples separate. All times are elapsed on an
instrumented guest. Time between barriers includes readback, state and
checkpoint construction, and delays the trace cannot attribute. It is
not a CPU profile or a matched OpenZFS result.

The dirty-file manifest check requested 1,902 bytes in three reads and
spent 13–32 microseconds inside those read syscalls in the earlier
cache-admitted trace. The staged batch already verifies its exact
parent bytes, but the signer also checks filesystem identity and the
successor dependency rows. The trace does not justify replacing the
signer's current receipt read or its semantic checks.

Use these counts as a baseline for the existing mapped-checkpoint work.
The [bounded fresh-file trial](#share-a-prepare-barrier-only-when-the-whole-file-commit-fits)
does not qualify ordinary overwrites. A combined overwrite must account
for all data and metadata before the first append, verify the whole
prepared prefix, and retain ordered selector publication and exact
recovery. Keep large files and span transitions on a measured fallback.
Separately measure signed transaction and reclaim assembly between
barriers before selecting another foreground optimization. Include an
untraced control. Neither fewer calls nor lower wall time qualifies a
change that drops the retained-damage refusal or cannot finish recovery.

| Evidence | SHA-256 |
| --- | --- |
| Diagnostic CLI | `47efd9298b3afa5043d8bdd6b0e52c4abb9688c29857f1c7f52b86912bd56267` |
| Diagnostic source diff | `79b97bbc752cab5a7e7d07d78cced4dd9f0df169cab930e1ce8b9afcc50480de` |
| Barrier and member call stacks, 9 syncs | `9051136b1f5b34ffe8653c58acc594127ba1c3216bb838521708386d3a41407a` |
| Sync-only call stacks, 54 syncs | `bcb2218fa02f21d656035c206d14217243d8b0b03ffba2ed7ff1ab4143737e6b` |
| Repeat fixture | `e5dc5fd13d5a006cce346e1746d0960bbdff0f62675082cfa65e73bb4ddbd9b6` |

#### Separate owner CPU time from elapsed sync time

On the same disposable Linux carrier, a private build timed ordinary
cache-admitted overwrites with monotonic and thread CPU clocks. Each of
the two probes ran 54 syncs with clocks enabled and 54 with clocks
disabled, alternating which arm went first. All 36 runs recovered the
exact live file, peer file and snapshot after clean export and read-only
import. The clocks-off arms used the same diagnostic binaries, with the
spans disabled. Paired elapsed medians varied by severalfold in both
directions. Use the thread CPU measurements to rank work in this fixture;
do not use elapsed timings to claim a speedup or to explain the earlier
long waits.

| Phase, median owner-thread CPU in the second probe | Aligned 4 KiB | Cross-boundary 4 KiB | Contiguous 1 MiB |
| --- | ---: | ---: | ---: |
| Detached patch encoding on the calling thread | 1.46 ms | 2.75 ms | Not taken |
| Pool content batch before its barrier | 1.22 ms | 2.26 ms | 11.72 ms |
| Prepare and sign filesystem transaction | 0.22 ms | 0.26 ms | 0.22 ms |
| Verify the selected reclaim pages | 1.40 ms | 1.77 ms | 2.35 ms |
| Encode the successor reclaim queue | 0.03 ms | 0.03 ms | 0.04 ms |

Each entry is a median of 18 samples for that shape. The spans measure
CPU on the calling thread, not total worker CPU. The pre-barrier content
span includes Pool admission, receipt preparation, framing and append
submission; it does not isolate a particular checksum implementation.
One reclaim parent span reported CPU 497 ns above elapsed wall time and
was excluded from the parent summary. No row above uses that sample.
The adapter and Pool lock-acquisition spans on the final sync were each
under 0.01 ms at the median in this uncontended workload. The trace does
not explain contention under concurrent mounts.

Queue encoding is small next to reading and verifying the selected
queue. Keep the [foreground damage refusal](#preserve-file-sync-damage-refusal)
and the existing mapped reclaim work separate. The largest measured
CPU phase was large-file content preparation inside the Pool batch.
Before changing that path, account for the exact passes over submitted
bytes and distinguish redundant work from the distinct frame and receipt
integrity domains. A change must preserve the admitted bytes, strict
post-barrier readback, failure and recovery behavior, and the bound on
scratch space. Retest small writes and append-span transitions as controls.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Runtime source pin | `e0582200110456a7fd4c6b33a5c7a5575e367eea` |
| First diagnostic CLI | `dcdd959b276bc01dd8b87677bbf9f1833afa8c720c484588a8dffefe1d7d84b9` |
| First paired sample | `f1ddff217f5e4f7fac6f09632b12a6b5b714fd99f1960d2991f19ff50d532f9d` |
| Second diagnostic CLI | `697bcdf7b0028cd358fd5d6f68312b91ecc163c1c1e0e711ad5a53a22ab679e4` |
| Second diagnostic source diff | `a63206fc6184b30f2ec0c6d2a5afcb81895871ab9e19fa8bb349ea869b8e66fd` |
| Second paired sample | `8266e33a111dc582c2b875357d9579b52f821eee5386bccd671bc989bf7a4a31` |

#### Keep the write digest domains distinct

The plain singleton write path runs five digest passes over each new
encoded leaf before the data barrier. `prepare_prepublication_batch`
already computes the compact checksum once for both the filesystem
manifest and the plain Store record header. The replicated target also
reuses the Pool receipt's logical payload digest. Neither is a second
hash of the same input under the same domain.

| Result | Input and ownership |
| --- | --- |
| Compact checksum | The Pool hashes the encoded chunk in the payload-checksum domain. The manifest and the plain Store header carry the same result. |
| Placement digest | The Pool hashes the logical object in the unkeyed domain. A replicated target carries the same result; an erasure shard would need its own digest. |
| Store trailer payload digest | The Store hashes the stored payload under a prefix that binds format, record kind, sequence, length, checksum and key. |
| Store trailer record digest | The Store hashes the stored payload again, with that prefix, the payload digest, header and footer. This binds the record framing. |
| Live read verification digest | The Store hashes the submitted logical bytes in the separate `ReadVerify` domain. Preserve the digest and its original input even when a test fault changes the effective bytes sent to the member. |

A diagnostic follow-up split the pre-barrier batch on the same
cache-admitted Linux singleton. In each measured 1 MiB overwrite, the
Pool prepared eight new leaves and one content manifest. The Store
framed those nine objects and their nine placement receipts. Median
owner-thread CPU per overwrite for the measured phases was:

| Phase | CPU |
| --- | ---: |
| Pool input checks and compact checksums | 1.69 ms |
| Pool placement plan | 0.06 ms |
| Placement digests | 1.77 ms |
| Both Store trailer digests, including receipt frames | 6.12 ms |
| Copy encoded records into the append buffer | 0.20 ms |
| Live read verification digests | 1.68 ms |

Each row aggregates its calls before the data barrier, then takes the
median across the 18 samples of that shape. The live-read row excludes
two samples with a thread-CPU interval larger than its corresponding
elapsed interval. These are nested measurements, not additive totals
for the callback. The 54 trace-on and 54 trace-off syncs used one
instrumented binary. All 18 runs verified the exact live file, peer
file, and retained snapshot after clean export and read-only import.
The paired elapsed results were noisy and do not establish an overhead
estimate, a speedup, or performance against OpenZFS.

Use the existing [frame preparation boundary](#host-execution-and-ownership)
for the next trial. The first handoff can compute digests that depend
only on immutable submitted bytes. The larger framing cost needs a
second handoff after the Store assigns the exact sequence and header
fields. Keep both in the same bounded primitive service; do not create
a per-mount executor or let a preparation worker reserve a range, post
member I/O, or select a root. Compare the exact frame bytes before and
after the change. Reject stale, changed, or canceled work before post,
retain buffer credit until collection, and preserve independent strict
readback of the actual member. Check corruption before readback, refusal
on substituted input, ordinary span transitions, and exact recovery.
Charge any extra copy or owner-side recomputation and compare the real
mounted writer, with two Pool processes and an untraced control. Moving
CPU off the owner helps only if the resulting handoff enables useful
progress or improves measured latency.

| Evidence | SHA-256 |
| --- | --- |
| Diagnostic CLI | `ff9468a9f4b4435ed3e39de30a2a393412f459bae82f07fb0a0c5090d5a5d7d5` |
| Diagnostic source diff from `e058220011` | `a16b404b4fbf95f9028567221512317c8525008285214f44d4d2a95a64f4aaa6` |
| Paired samples | `431d68fa4b8de1a59d32eb3dc6ef9c0119007ac9d32632ef061351fff8e248e7` |

#### Placement digest workers did not qualify for ordinary overwrites

A private build used the existing checksum worker lane to prepare
placement digests for a batch of fresh, immutable objects on the
ordinary raw singleton write path. The Pool waited for the ordered
results before append and still assigned receipts, verified readback,
and selected the root. The lane executes inside the owner process.
The configured Linux host slots cap worker admission across processes;
they do not form a shared WRITE executor.

Six mounted 1 MiB overwrites each sent nine objects to the workers.
All six 128 KiB overwrites stayed inline. A separate 1 MiB test held
one of two configured host slots: the other slot could not admit the
minimum worker width, so all four batches completed inline. All four
batches in the released control used workers. Exact live, guard, and
snapshot bytes survived clean export and read-only reopen in both arms.

The untraced comparison used an 8 MiB seeded file, 128 KiB chunk or
record size, and one `fsync` per overwrite. Each cell has 30 samples
across three rotated runs on fresh disposable file members.

| Overwrite size | Inline median / p95 | Worker-enabled median / p95 | OpenZFS median / p95 |
| --- | ---: | ---: | ---: |
| 128 KiB | 131.03 / 223.47 ms | 85.28 / 292.90 ms | 9.99 / 283.92 ms |
| 1 MiB | 187.53 / 464.16 ms | 90.75 / 375.69 ms | 25.51 / 157.77 ms |

The 128 KiB comparison varied even though neither arm posted work.
At 1 MiB, the workers lost the first round and won the next two.
OpenZFS had the lower median in each round. Guest CPU steal ranged
from 32.9% to 47.1%, so the pooled medians cannot establish a repeatable
gain. Keep the candidate private. This trial checks clean reopen and
budget refusal, not worker loss, owner loss, or bounded replay.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Private digest preparation tip | `f7df3e37b770ed549e02c5b7dd55cd88ab7f1eed` |
| Mounted routing | `886ff508acf936792bc5a3db54e5443164902e71dfd75f0ef1eb86869e46febe` |
| Untraced rotated runs | `75a6c0a5858a887526c099fa3cfed4ca852bdcf2aca7e8957aac45a5b6c8acdf` |
| Mounted worker refusal and release | `2a6023266c1198914bc0274c9cc37ad09c41f2660b38e4f4e93376cf2375c31b` |

#### Exact batch readback did not qualify for ordinary overwrites

A private build compared a fresh post-barrier read against the exact
raw prefix the Pool owner had just submitted. The in-memory witness
covered the complete frames, receipts, and zero stop header in one
bounded append span. For an exact match, the owner reused the write-time
framing and skipped recomputing its digests. Record indexing, per-object
receipt checks, barriers, and root selection stayed on the existing
path. Recovery had no witness and kept its existing digest verification.

Six mounted 128 KiB overwrites each compared 135,258 bytes. Six mounted
1 MiB overwrites each compared 1,058,089 bytes. Both shapes recovered
the exact live file, guard, and snapshot after clean export. In a separate
mounted test, a one-byte mismatch injected into the readback buffer
returned `EIO` without changing the selected root. After terminating
the owner, read-only import recovered the predecessor and guard exactly.
The injection changed the read result, not member media, and did not
simulate power loss.

The untraced comparison used an 8 MiB seeded file, 128 KiB chunks or
records, one `fsync` per overwrite, and 30 samples per cell across
three rotated rounds with fresh disposable file members.

| Overwrite size | Digest readback median / p95 | Exact readback median / p95 | OpenZFS median / p95 |
| --- | ---: | ---: | ---: |
| 128 KiB | 63.20 / 202.27 ms | 99.20 / 357.92 ms | 8.93 / 75.91 ms |
| 1 MiB | 185.88 / 407.81 ms | 132.76 / 259.43 ms | 24.65 / 269.34 ms |

Exact readback lost all three 128 KiB rounds against the control. It won
two of three at 1 MiB. OpenZFS had the lower median in every round, and
guest CPU steal ranged from 30.4% to 45.8%. Keep the runtime private.
No bound on replay work or independent foreground progress follows
from this test.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Private exact readback tip | `4f32d8900018d32c02b9bdeaa047d4e09ed8e831` |
| Mounted routing | `ef04d1176fe58e8d62c67a7aac0c9c815e03ede87cf8562ae388455649f62517` |
| Untraced rotated runs | `1f3b3d0cefe16992d876c9efe1723efd066f94160eb3a352f684031e65b85c40` |
| Mounted readback mismatch and predecessor reopen | `4b142e49a3d598507f77f1062d04028ada8bde2882f1525ecc6a2818ffaeef91` |

#### Keep one-leaf digest preparation off the normal write path

The trial moved two digest calculations out of the Pool owner turn for
an existing detached patch image with one qualifying leaf. It carried
the original encoded buffer and both digests in one immutable value.
The Pool used them only for the same submitted slice on the qualified
raw singleton. Receipt assignment, record framing, barriers, and
independent readback stayed with the existing Pool path. This trial
still runs the preparation on the callback thread. It neither routes
ordinary work to a shared host worker nor changes who can publish a root.

Three focused Linux tests passed. The new test checked that the buffer
kept its original allocation, a different same-length input used fresh
digests, and a failed strict readback fenced the writer without changing
the selected root. The Rocq model checks exact-byte correspondence and
rejects a changed readback; it does not prove the implementation or media
ordering. The mounted test was a clean export and read-only reopen, not
an owner cut or power-loss test.

The matched Linux comparison repeated the cache-admitted buffered
fixture on a disposable file-backed singleton. Each arm ran 16 writes
per run, with one `fsync` after each write. All 27 runs verified exact
live file, peer file, and retained snapshot bytes after reopen.

| Overwrite + `fsync` | TideFS baseline median / sample p95 | TideFS candidate median / sample p95 | OpenZFS median / sample p95 |
| --- | ---: | ---: | ---: |
| Aligned 4 KiB | 139.42 / 255.97 ms | 76.67 / 283.49 ms | 4.94 / 74.74 ms |
| 4 KiB across a 128 KiB boundary | 146.52 / 295.23 ms | 94.53 / 316.72 ms | 4.21 / 56.17 ms |
| Contiguous 1 MiB | 154.52 / 449.19 ms | 194.52 / 443.22 ms | 43.76 / 206.08 ms |

Both small-write sample tails worsened. The 1 MiB control, outside the
new handoff, lost two of its three paired run medians. That control does
not isolate the effect of the change, and the timing run did not count
admitted handoffs or measure end-to-end allocations and copies. Keep the
prototype off `master`. Moving two hashes leaves the larger Store trailer
work and all three durability stages in place. Do not treat this trial as
qualification for a shared primitive service or repeat the same one-leaf
optimization as the next architectural step.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Baseline source | `d373a356e8a7ab198c115988c12dfabe1a226b02` |
| Trial implementation and model | `f72ff095608b983999dc411e6af14a30e3fbb8b4` |
| Focused Linux tests | `dd45d3973b1e55e9c8ad2d00469f4ef54e999429` |
| Baseline CLI | `df8cc2e53f7f8cc4ca77c2b6b6087c9e05c7bfd4b2116e14bd26ec11d930a353` |
| Trial CLI | `7067b8f603e436dcac522b129bd6ce7d83007f2cad7171611e1c3e58940bf586` |
| Paired samples | `46e88456104703431e4ae1d1fbdc949e7e6cfe01277e83a8c97ccf40d21deed7` |
| Focused Linux test log | `8cd50d468a8e7830d39d9ca461a377d1bb5b852534a6714a891548825918dda2` |
| Rocq log | `e48860f73316a42d574e923cda848bcb6d474abd18fef10499e88630d5a78335` |

#### Prepare a record without reserving the append frontier

A Store-only trial tested a read-only quote for one ordinary record on a
plain raw singleton. The worker borrows the existing immutable payload.
It prepares the header, footer, and integrity trailer without a member
handle or a reservation. The Store uses that result only when the actual
append still has the same offset, full header, and payload slice. If
another write advances the frontier or the effective bytes change, the
Store encodes the actual record in the existing append turn. Space checks,
selector repair, barriers, and independent readback stay in that path.

Four focused Linux tests passed against a disposable regular-file raw
member. The new test held the framing worker while an unrelated write
advanced the same stream. Both reuse and stale fallback produced the
serial encoder's exact record bytes. A different same-length payload
also forced fresh framing. The test reopened the earlier records and
checked their exact contents. In a separate final case the test changed
one persisted payload byte after the data barrier. Strict readback failed
even though the prepared frame had matched at append. The Rocq model
checks byte equivalence and readback independence given its input
assumptions; it does not model replay or the Linux scheduler.

Keep this trial off `master`. It has no mounted caller, no shared host
executor, and no performance evidence. To test the mounted path, capture
the tentative cursor while pinning an existing dirty image and bind the
quote to the encoded bytes after releasing the owner. Pass a matching
result through ordinary Pool preflight without hashing the same compact
checksum again. Never wait for framing after reserving the append
frontier. Receipt-generation high-water extension and span rollover can
move that frontier even without a competing writer. Test both transitions
and count accepted and stale work under same-mount and cross-Pool load
before comparing latency, allocations, and copies. A stale result that
repeats costly work can erase the gain.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Source base | `7a6d621b3b417619d653f3d2bc7e9bf5c0b659f2` |
| Store trial and model | `ff89440fe17e5af2c7688e3bffb114de0b663a05` |
| Focused Linux tests | `ecfad17be8b24201f2992b3486b2f6aa480ab422` |
| Linux test executable | `dbf3bc9a09808c3b90fff98a6df300a0afc28e1dee0780952102dc465136a80b` |
| Linux test log | `923ca055d4a916869a47a0d35b301a8b05f945e9fc8b8b3f5003b3dc7410138b` |
| Rocq log | `e48860f73316a42d574e923cda848bcb6d474abd18fef10499e88630d5a78335` |

#### Return to FUSE dispatch before waiting for a frame

The mounted trial used the unreserved frame for one encoded leaf in an
existing detached file image. It moved the leaf's existing byte buffer
into the result. The ordinary Pool batch checked the exact input and
assigned receipts. The Store kept its final header and cursor checks,
append, durability barrier, and independent member readback.

The Store reused the frame for all 12 traced aligned 4 KiB overwrites.
The 12 cross-boundary overwrites and 12 whole 1 MiB overwrites used
ordinary framing. All 12 runs, including the trace-off controls with the
same executable, recovered the exact file, peer file, and snapshot after
clean export and read-only reopen. Four focused Store tests also passed,
including stale cursor fallback and refusal after damage to the member.

Holding one completed frame exposed a separate limit. The unrelated
writer did not finish during the 500 ms hold on the same mount. Both
writes finished after release and reopened with exact contents. The held
frame was still current; this test did not force mounted stale fallback.
The ordinary `tidefs-fuser` receive loop dispatches one request at a time.
The `fsync` callback calls the preflush synchronously, so releasing the
Pool lock during framing does not return the callback to dispatch.

Keep the prototype off `master`. The next test must let the ordinary
receive loop move on while one request retains its reply and waits for
preparation. Keep the final revalidation and durability decisions with
one Pool owner. A bounded shared handoff must preserve the inode boundary
and release request, byte, and worker credits on terminal completion or
withdrawal. Test a disjoint write completing before release on the same
mount, then test capacity across Pool processes. Do not qualify the
framing change on callback timing. This trial did not cover generation
refill, span rollover, owner loss, end-to-end allocation and copy counts,
or an equal-contract comparison with OpenZFS.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Source base | `db4534826f6cb116d2b7b4e91150b0496f4da97b` |
| Mounted trial | `5121445786379543d2e4a68dde2b5d47f23124e8` |
| Route CLI | `370c521474695f6548ecb9283f225f6911a87f61ac813c555bd00da1a8260e05` |
| Route samples | `0203792333133ad47171d740da549333d58261fcf35c570baf6261bbe1a3757d` |
| Held-frame CLI | `efe4d702bf22bc2095177007ec7eac8399e89e73560990e50e9629ca56f64d3f` |
| Held-frame fixture-only source diff | `fb4821fbde4e38694377d370add0db5d424647b6371d4f0b2d4bc3d071db24cc` |
| Held-frame results | `6ff4666cd4d5e259ecf9b3852c109ebd04bef5521365fe1e84769550d03eb24a` |
| Focused Linux tests | `894dc25a8b882beb9b8233d55a6f0ba14ca54601d34a095a3db3653e51bbe120` |

#### Park the ordinary sync reply before preflush

A mounted probe returned from the ordinary Linux FUSE `fsync` callback
with one reply pending. The receive loop polled for kernel requests and
completion readiness. The probe held no dirty snapshot, append range, or
Pool lock. On wake it resolved the same handle again and went through
the existing preflush, durability barrier, and reply path. It used a
private test FIFO for readiness. It did not route preparation to a worker.

| Mounted Linux case | Observation |
| --- | --- |
| Release readiness | A disjoint write and its `fsync` finished on the same mount while the original reply stayed pending. The original sync finished after release. Both files and the snapshot reopened byte-exact. |
| Close readiness without a result | The disjoint writer finished first. The held `fsync` returned `EIO`. An explicit retry succeeded, and both files and the snapshot reopened byte-exact. |
| Kill the Pool owner before release | The original sync did not acknowledge. A read-only reopen recovered the disjoint writer's exact bytes and the complete unacknowledged overwrite. This cut did not check snapshot bytes. |

A successful peer sync can preserve bytes from a request that has not
acknowledged. The process cut does not establish which operation made
those bytes durable or what survives power loss. All three rows used
paired no-hold controls with the same executable on disposable regular-file
members. The native receiver also passed 1,756 Linux tests, with one
mount-only fixture excluded from that unit run.

Keep the probe off `master`. Replace its FIFO with terminal evidence from
bounded shared preparation on the original immutable bytes. Charge request
and byte credit until terminal collection, even if the kernel reply is
withdrawn. Reject stale handle and dirty-range identity before consuming
work. Keep the existing Pool publisher and barriers. Repeat the disjoint
write test with a real worker hold, then exercise cross-Pool capacity,
interruption and export. The fixture establishes no performance claim.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Source base | `eebde8638d876969a49d9daea60af9459137e107` |
| Receiver and poll model | `55df1161e97a86f85f42322d985e1aaade0b7ca9` |
| Mounted probe and reply model | `72c664257c6b9cbd8f1475da661f5ac3940a112d` |
| Mounted CLI | `09f82513fa2383fd966e0beb58a29a9f5993b54ecba3a3e44b0b61fcc0a28d0d` |
| Release results | `39ba7602b4c208b9ae6c2deaac426075afd71c8822e4b6be6b030099c258cc66` |
| Readiness-loss results | `6f645789e9b2c0a12f5cbb865e22d7ab041373ff985a4d78a827572901f869f8` |
| Owner-cut results | `e21af17821975d162b4ecd07d6185228ec96611d97791e46b2cabd163fe79709` |
| Receiver tests | `f781b7c50d71066eece107754ed4682342663673eb85c44830161fbbe613fd8e` |

#### Encode the leaf directly into sealed memory

The Linux trial used the filesystem's existing chunk encoder with a
caller-supplied destination. It wrote one plain leaf directly into a
memory-backed file without an intermediate encoded `Vec`. The producer
unmapped its writable view and sealed the file. A separate process mapped
it read-only and ran the existing Store encoder for the header, footer,
and integrity trailer. It received a sequence and epoch but no member
handle or offset. It returned 224 bytes of framing fields and no payload.

For plain inputs of 4,096, 131,053 and 131,072 bytes, all 224 fields
matched the bytes from the ordinary serial append on a disposable raw
singleton. The Pool's own append took the same sealed slice and did its
normal independent verification. A fresh read-only Pool recovered the
exact payload and placement receipt in each case. The worker refused
unsealed or wrong-length input, and changing the quoted sequence changed
its result. Four Linux encoding tests passed, including transformed wire
format controls.

The fixture used one allocation and a new process per probe. It does not
establish reusable slots, shared execution limits, mounted progress, or
allocation and copy totals for the mounted path. It leaves the existing
Store staging copy in place. The next trial should take the exact sealed
allocation from ordinary file preparation through bounded worker custody
to the parked FUSE reply. Revalidate the dirty image and live record
header before spending returned fields. Keep independent readback and one
Pool publisher. Do not retain both a heap-encoded leaf and a mapped copy.
Measure the end-to-end allocation and copy costs before opting in a
normal mount.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Source base | `d7b38b6a6c938fbed1402231e88be832791b9647` |
| Encoding experiment and model | `c439d67f805b43d3f8f059188294a2a1221b152e` |
| Linux fixture | `20d597da939bf2ebe3c7304580d5bf1d655772cb` |
| Linux executable | `2f1b233f899d3e3bc0908ea740e0edc0ed94facd3ba586e0cb7fbbd52ec7fab1` |
| Raw singleton results | `c90971fb04f2c492299852f4ad5bd7bf86bb2e384f3402cd3eb92561eef09745` |
| Encoding test log | `17aef393215e92dbdf21b9af5f07c583f939ca5540baac10f40adff391a8c2c5` |
| Rocq log | `e48860f73316a42d574e923cda848bcb6d474abd18fef10499e88630d5a78335` |

#### Keep shared framing credit until the provider releases it

Two independent raw Pool fixture processes used one persistent Linux
frame service. Each request sent 64 bytes of identity and geometry and
two descriptors: one sealed leaf and one credit file. It sent no payload
bytes or member handle. The service returned one 288-byte packet with
the request identity and 224 framing bytes. The requesting process could
poll the socket and collect without blocking.

With the sole worker held, a posted request from the second Pool waited.
With two workers, the second Pool finished its exact frame comparisons
and read-only reopens before release. Killing the first requester left
its slot charged while the worker still mapped the leaf. Killing a
requester before a worker dequeued its job also left its slot charged.
The kernel queue retained the transferred open file description, and a
fresh request could not claim the slot until the service drained it.
Killing the provider produced no success for the held frame. The peer
had already finished and reopened its exact data and receipts. Both
repetitions passed in all five cases.

The fixture used ordinary serial appends as the byte oracle; it never
installed the worker's output. The same-user endpoint and two fixed slots
are test controls, not the production admission policy. No ordinary
mount, `fsync` acknowledgement, demand scaling, or performance claim
is covered by these rows. The next test must replace the parked FUSE
reply's fixture wake with this kind of nonblocking completion. Bind it
to the original dirty image and let the Pool revalidate the append quote
before consuming the frame. Repeat the same-mount progress test while a
real worker holds the request, and keep the independent member readback.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Source base | `9df2e2ccaadefeecba3200a6fc2f3b44d3e0b7ca` |
| Service, model and fixture | `75273c4d7d2a7c6a9b5f6e53ea324d8cd7a2bcd3` |
| Linux executable | `4b66693065784a8a8872c8b41ae3d2a15be47921a07b0784cd1155768f06caeb` |
| Linux runner | `90bdc1f65a858c1bafbddc0bb58573573c6458e30a70d134d93ca5b332c720fb` |
| Ten Linux results | `f136a912f2850a5007d66293e91bca09f0663a7768e51e1b40564ddfa486388f` |
| Rocq log | `87696c04fea9fc5d85183a5c6b8c26d7ef7026cd2285f9c336d37ad7c4114cd2` |

#### Join shared framing on an ordinary mounted sync

A private Linux trial routed `fsync` for one complete, nonzero 128 KiB
leaf overwrite on an ordinary buffered mount to the shared frame service.
The adapter retained the original reply and pinned dirty image. It wrote
the final encoded leaf into sealed memory and passed a descriptor, not a
second copy of the encoded payload. The worker had no member descriptor
or append reservation. The receiver returned to dispatch while it waited.
On completion, the owner checked the live handle, dirty image, and append
quote. Only the ordinary Pool publisher could append, verify the member
readback, and finish the file's durability barrier.

| Mounted Linux case | Observation |
| --- | --- |
| Same mount, peer sync | The disjoint writer completed `fsync` while the first worker was held. That Pool-wide sync had already settled the first dirty image, so the owner discarded the returned frame and ran the live sync path. A later overwrite used a worker frame in the live Store append. |
| Same mount, peer close | The peer's ordinary close advanced the append cursor without settling the first dirty image. The Store rejected the old quote, framed the exact bytes serially, and synced them. |
| Two distinct Pool processes | With one worker, the peer waited while its credit was held. With two workers, it completed `fsync` before release. Both owners used worker frames for their overwrites, then reopened their exact files and snapshots. |
| Kill the service | The peer on the same mount had synced. The held `fsync` returned `EIO`. An explicit retry succeeded, and both files and the snapshot reopened byte-exact. |
| Interrupt the caller | The original syscall returned `EINTR` before release. The slot stayed charged and the owner discarded the late result. An explicit retry and exact file and snapshot reopen succeeded. |
| Kill the first Pool owner | The held sync did not acknowledge. Its slot stayed charged until worker release. Read-only import recovered the first Pool's exact predecessor. The peer's file and snapshot reopened byte-exact. |

Keep the runtime off `master`. The owner currently rehashes the sealed
payload before accepting the worker's fields, and the ordinary member
readback still verifies the persisted bytes. This preserves the checked
path but duplicates framing work. Neither the per-leaf memory and socket
costs nor end-to-end allocation and copy totals are qualified. The trial
covers an optional write-side primitive, not general foreground read or
write dispatch, demand scaling, graceful export while held, or a power
cut. The [matched timing runs](#keep-per-leaf-framing-transport-off-the-ordinary-write-path)
measure the handoff against the unchanged writer and OpenZFS.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Source base | `0ecc1525975a02f660720d71cd85f3b43c37d0ce` |
| Private runtime and fixtures | `9ed2bcecaa172ad36ad8707d54641b870c9e7e2a` |
| Mounted CLI | `8db67e05296f9ef18970a69faa2010c9be93168c3a7eb5bcdf1f6b74306526f9` |
| Frame service | `4b66693065784a8a8872c8b41ae3d2a15be47921a07b0784cd1155768f06caeb` |
| Same-mount progress | `5bd3d60d1558ac7572691a759ddb1c37745f1fecf4f0e3502210a6ab1c92c1af` |
| Stale append quote | `24d00f4ad70db583bab5a0d8eca9619a890ac6a48ae79f39d6881e1dced1052b` |
| Two mounted Pool owners | `5c4d55e4e0757a84f62cd3ef4ac35ad73fac2ad94be6c13d9d5fac6106b276f3` |
| Service loss | `38cbded19645fabcea88e7a93dd24eeeddf5a5ccbd3c7d8536646d1b062c5a86` |
| Interrupt and late discard | `7d938745a47870fb42c15e7abcd7f6c9437fc0feb7b75a4155d4edc5c352b8d5` |
| Pool owner cut | `c26bb687c7a9798ce848884f39fb5a73708e39998d8aaf7a1b07c4edfe284ed2` |
| Five Store tests, including corrupt worker fields | `e83ce8bbf5f41da78eb70cb04029f335caf52ec584e2356280fb9a9b0a397f6f` |
| Linux FUSE tests: 1,756 passed, one mount-only test ignored | `c8b4392beb5b2d5e226ec8760420fb10781578c84646b9241da272c589349b2e` |
| Adapter sync tests: 68 passed; block-volume image test returned `EINVAL` on both revisions | Candidate `a30a533da1a5bea5ed3dedf75c31873d6ec6bf6ff9134bd8e16de6357411e34f`; stock `88aad410e68392237e7f07241587ee02de69039c635a7a745b8d58d286418342` |
| Rocq models | `b36f3ee7b0d653aec94c680bb8ed02afe2ec998c70d1489545bac5473ca1f102` |

#### Keep per-leaf framing transport off the ordinary write path

The shared frame worker did not improve median run time for synchronous
128 KiB overwrites. Keep it off `master`. Retain the mounted evidence
that the FUSE receiver can keep serving requests while independent work
uses a shared pool. The worker does not need to own the wire frame to
preserve that property.

The Linux comparison used four runs per configuration, rotating the
order. Each caller overwrote the same 16 aligned leaves in a pre-existing
2 MiB file and called `fsync` after each write. The concurrent runs used
two independent mounted Pools with one caller each. Each Pool used a
fresh 128 MiB regular-file member. TideFS used ordinary FUSE writeback
with 128 KiB leaves. OpenZFS used a 128 KiB record size, `ashift=12`, and
`sync=standard`. Both used no atime updates, no compression, and a
retained pre-write snapshot. All 32 timing runs passed the byte checks
on the live file, guard, and retained file version after export and
read-only reopen or exported snapshot extraction.

| Mounts | Carrier | Median run span | Per-operation median / p95 | Process minor faults, median per run |
| --- | --- | ---: | ---: | ---: |
| 1 | Stock TideFS | 1,183 ms | 31.18 / 266.32 ms | 282 |
| 1 | Experiment, service off | 1,043 ms | 49.28 / 197.39 ms | 270 |
| 1 | Experiment, service on | 1,215 ms | 37.20 / 193.28 ms | 876 |
| 1 | OpenZFS | 584 ms | 8.82 / 177.70 ms | — |
| 2 | Stock TideFS | 1,091 ms | 46.58 / 175.19 ms | 557 |
| 2 | Experiment, service off | 718 ms | 33.73 / 156.23 ms | 548 |
| 2 | Experiment, service on | 1,174 ms | 54.20 / 175.33 ms | 1,749 |
| 2 | OpenZFS | 281 ms | 10.70 / 86.75 ms | — |

Run span covers the first submit to the last completion. Per-operation
latency includes `pwrite` and `fsync`. The service-on and service-off
arms used the same executable. The fixture used neither tracing nor
worker holds in the timing runs. Separate traced runs confirmed that
all 48 eligible appends used their worker frames with no stale quotes.
The worker lost two of four run-span pairs against service-off with one
mount and three of four with two. The guest had substantial timing
variation. Use these results to reject a speedup claim, not to predict
an exact regression on physical storage. The OpenZFS comparison matches
the caller workload, not the engines' on-disk integrity formats or
process accounting. Minor faults count owner and service processes;
they do not measure heap allocations, copy bytes, or physical I/O.

The diagnostic build timed 16 qualified operations on one mount and
32 across two. Median owner-thread CPU per operation was 0.49–1.79 ms to
create, populate, seal, and remap the leaf, 0.11–0.15 ms to post it, and
0.56–0.71 ms to check returned fields against the same bytes. In these
runs the owner also spent 14–16 ms of thread CPU on the hosted preflush
and still ran the ordinary final sync. The first span includes the
encoding into the mapped allocation. The others measure isolated
substeps, not the total handoff. The traced and untraced arms use
different binaries; the phase results rank costs and do not apportion
the run-span difference.

The current wire format computes a compact checksum, a payload digest,
and a record digest over the body and its frame. The trial does this
work at the service and again before append in the owner. The Pool's
independent post-barrier readback is a third check on the bytes it will
select. Keep that readback. A seal binds the allocation; it does not
prove the worker computed the right fields. The next design should hand
off larger, immutable work before sequence and offset are chosen, and
select one owner-side consumer for the checked result. Move replay and
publication work off the repeated full-file path where the existing
exact evidence permits it. Before promotion, show that the matched
ordinary workload uses less owner CPU and improves median and tail
latency without increasing allocations or copies per acknowledged write.
Repeat byte-exact reopen, damaged-tail refusal, and cut tests on that
same route. The hosted frame trial did not cover those promotion gates.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Stock TideFS source | `0ecc1525975a02f660720d71cd85f3b43c37d0ce` |
| Stock executable | `99d4aca21fc177bc599a2fff69640a326b333f110f2c771509bb2729ee08e4f6` |
| Experimental TideFS source | `9ed2bcecaa172ad36ad8707d54641b870c9e7e2a` |
| Experimental executable | `8db67e05296f9ef18970a69faa2010c9be93168c3a7eb5bcdf1f6b74306526f9` |
| Frame service executable | `4b66693065784a8a8872c8b41ae3d2a15be47921a07b0784cd1155768f06caeb` |
| QA guest | Linux `7.0.0-44-generic`; OpenZFS module `2.4.1-1ubuntu5.1`, tools `2.2.2-0ubuntu9.5` |
| Matched workload | `f6a5f182677245d240e5aaaa0ecc24a0ae380790f9e43a19e72c903674e18183` |
| Traced routing control | `9b8d8d36d608c4824b952789ba66fd9d145ced2fadb0e5b38a5380bb9a495cd4` |
| Untraced timing rows | `75cb23941eb02079ddd0da3a970fc15cbafa14c08d4d1aec62542cf262fe05f6` |
| Phase instrumentation and workloads | `d333e0429826ed8c1b116526f7381ef2d0f98283` |
| Phase diagnostic mounted CLI | `1d2aa1005dfdf4dc08fbe7ef36771d833222412b16e3f5c0ec2c974fd54b4ce1` |
| Phase diagnostic service | `1bac060377302dc835a0d6801fe4cd30658026ff026f2556343fec773328a4f3` |
| Phase observations | `8fd6292488995ad64ae2099b484dd9254dff3eb4b3e8f29950710adbfa5c12d6` |

#### Read the selected predecessor once during mounted sync

The ordinary intent-free singleton path read the selected typed
filesystem root to choose a transaction number and then read it again
to stage the successor manifest. The trial used the fresh, authenticated
root from staging for both decisions. It carried no root observation
across commits. It kept the vacant-key retry, manifest page checks,
retained-data checks, and post-selection readback. The trial kept the
existing path for intent folding, snapshot publication, and other layouts.

On disposable Linux, eight mounted overwrites in each arm used two
predecessor reads per commit with the trial disabled and one with it
enabled. A separate pair damaged a byte in the selected filesystem root
after the application wrote its replacement bytes. Both `fsync` calls
returned `EIO` without changing the three selector records. A fresh
read-only import refused the damaged root. Restoring that byte recovered
the exact predecessor file and guard after the owner kill. A separate
filesystem regression test checked refusal for a missing or damaged late
manifest page. These are process and media-damage tests, not power cuts.

The untraced runs used ordinary writeback, 16 aligned 128 KiB overwrites
and an `fsync` after each write. Each run started with a fresh file member,
a populated file and a retained snapshot. Concurrent runs used two
independent Pools. OpenZFS used a 128 KiB record size, `ashift=12`, and
`sync=standard`. Both filesystems disabled atime updates and compression.
All 18 timed runs verified the live file, guard and retained file version
through export and read-only reopen or exported snapshot extraction.

| Mounts | TideFS control | TideFS one-read trial | OpenZFS |
| --- | ---: | ---: | ---: |
| 1 | 1,683 ms | 2,210 ms | 303 ms |
| 2 | 1,011 ms | 1,104 ms | 372 ms |

Each cell is the median span from first write to last sync completion
across three runs. TideFS used the same executable in both arms. The
trial removed a read in the traced path but did not improve the median
run span in either untraced comparison. The run-to-run spread was large.
Keep the trial off `master`; do not infer a production slowdown from
this sample. Look for publication work that scales with the whole
closure rather than the dirty range. Preserve the fresh predecessor
check and independent post-selection verification in any replacement.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Base and runtime trial | `71ee168d2779e7d63f3ef370985c37aaa42c0efc`, `b0f0f518abc89ee603962a1258cffdd50a1472ef` |
| Proof and Linux fixtures | `84159252ec970b08a618979cbe5958b02af787ca` |
| CLI tested in both arms | `c132600da46f745a3a2cec41a8d6709cdbb9b43c647d006dcc7cedb342ad5aa0` |
| Linux and OpenZFS | Kernel `7.0.0-44-generic`; OpenZFS module `2.4.1-1ubuntu5.1`, tools `2.2.2-0ubuntu9.5` |
| Mounted read counts | `737ee6f81a44d462f699db0adc38bd5808900047e8df1099a0c63addd332d739` |
| Matched untraced runs | `0a2310eb130223fe998a163dcdcff6044207c7ebedf92530fbecf537707bd4aa` |
| Mounted selected-root damage | `3321de363d5120bbe916441352cbd46966138f054d99a7d2c3511aa8276e8eeb` |
| Five focused Linux tests | `d6d1b001a4890235998e27ec1a89832be8da222656a76b95cbea7ebdd6cce1a7` |
| Rocq checked-root model | `e70ed2b02bbb05140ba7ad843b0286e87e58d01206b3dd29392066a9b0b9e012` |

#### Measure allocation work against retained file size

A fixed 128 KiB buffered overwrite on the ordinary raw singleton mount
built a prospective allocation map for the entire file. When the Pool
owns the capacity boundary and no policy observer needs the projection,
the capacity check discards that map. The trial skipped it for one
complete aligned non-growing overwrite. Finite content ceilings, policy
observation, and unqualified writes kept the original planner.

| Retained file | Prospective rows, control / trial | Prospective-map step, traced median | Median untraced run span, control / trial / OpenZFS |
| --- | ---: | ---: | ---: |
| 2 MiB | 16 / 0 | 17.2 / 1.1 µs | 127.3 / 128.2 / 32.0 ms |
| 32 MiB | 256 / 0 | 247.7 / 1.5 µs | 162.4 / 182.9 / 32.7 ms |

The traced columns summarize eight overwrites on each file size and arm.
The span covers only building the projection or substituting an empty
map. It excludes later destruction, predecessor validation, and physical
admission. The untraced columns summarize three rotated runs of 12
aligned overwrites, each followed by `fsync`. Both TideFS arms ran the
same executable. Each run used a fresh 512 MiB file member, a retained
snapshot, and no compression or atime updates. TideFS used ordinary
FUSE writeback with 128 KiB leaves. OpenZFS used a 128 KiB record size,
`ashift=12`, and `sync=standard`. All 18 timing runs verified the live
file, guard, and retained file version after export and read-only reopen
or exported snapshot extraction.

Both TideFS arms also refused a byte-damaged retained leaf on a fresh
writable mount. The application overwrote a different leaf. `fsync`
returned `EIO` and left the selector records unchanged. After the owner
cut and restoration of the damaged byte, a read-only mount recovered the
exact predecessor file and guard. This tests live refusal and process
loss on disposable media, not physical power loss.

The prospective map scales with file rows, but removing it did not
improve the full run at either size. Keep the trial off `master`.
The legacy writer still reads and validates the predecessor manifest,
constructs the successor's flat manifest, and builds whole-file
allocation and retirement views after receipt. The planning trace
cannot divide the remaining size-dependent cost among those stages.
The next useful change must reduce the retained rows an ordinary edit
walks or copies, not just remove an unused temporary. Keep the exact
legacy output as a control. Check retained data before selection and
keep physical retirement tied to exact frame identity and snapshot
protection. The [range contract](#use-one-range-contract-in-the-ordinary-writer)
sets that boundary without opening mixed-layout roots for writes.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Base | `025b4fba90a33fc704392be65c7f9e180490282b` |
| Runtime trial | `b6535b3f7e96ad8b65db36e965db14f23adb3bbf` |
| Model and fixtures | `e9edeb249596b624b5617f18cb072933712be8ba` |
| Linux executable | `f934d9b23335736073e90ab8d96e2bdac2ba659810714f926bd314a962901b12` |
| QA guest | Linux `7.0.0-44-generic`; OpenZFS module `2.4.1-1ubuntu5.1`, tools `2.2.2-0ubuntu9.5` |
| Mounted planning trace | `00d4bcebc9562c6d5726a2dfd4c90126af0d5c7604e9ab73d9f8c9bb266065a4` |
| Untraced matched samples | `7194ebc70458501a02c26e1ea97a0ecebc92dba2f6bb50eedc1a2113610fc8a5` |
| Retained-leaf refusal | `bdbf4b23d33c2b595268f51f98085709032556bf340c43acada5c37f3f32ec0a` |
| Five focused Linux tests | `90a13332e34e3844f63693e74f45214fdfc1a92b54d8987b55e73615d174d32c` |

#### Borrow retained rows for a detached overwrite

For an ordinary, non-growing, one-row detached patch to the root
filesystem, the trial locates the replaced index in the authenticated
legacy manifest and borrows the rows on either side. The existing Pool
placement callback inserts the new row between those spans, using the
checksum and receipt generation for the exact submitted leaf. A zero
over a hole can omit the replacement row. The original touched row stays
excluded, even when it was an explicit hole. The same encoder produces the
flat manifest. Other patch shapes keep the tree path.

| Retained file | Temporary tree rows, control / trial | Retained-row selection, traced median |
| --- | ---: | ---: |
| 2 MiB | 15 / 0 | 5.36 / 2.08 µs |
| 32 MiB | 255 / 0 | 18.97 / 1.83 µs |

Each traced cell covers eight fixed 128 KiB overwrites. This timer ends
before Pool placement and flat manifest assembly. The split removes the
intermediate tree; the final manifest still copies and encodes the
retained rows. A focused test compares exact bytes with the tree path
across every subset of six rows, explicit holes, a short final row, and
new or omitted replacements. A Rocq model checks the ordered replacement
rule, not the Rust implementation or receipt validation.

| Retained file | First series: control / trial / OpenZFS | Repeat: control / trial / OpenZFS |
| --- | ---: | ---: |
| 2 MiB | 926 / 725 / 185 ms | 665 / 450 / 153 ms |
| 32 MiB | 1,584 / 810 / 182 ms | 1,141 / 1,069 / 478 ms |

Each cell reports the median span of three rotated runs of 12 aligned
128 KiB overwrites, each followed by `fsync`. Both TideFS arms ran the
same executable. Each fresh 512 MiB file member held a retained snapshot.
TideFS used ordinary FUSE writeback. OpenZFS used a 128 KiB record size,
`ashift=12`, and `sync=standard`. Both filesystems disabled compression
and atime updates. All 36 timed runs verified the live file, guard, and
retained file version after export and read-only reopen or exported
snapshot extraction.

The trial median was lower in both series, but the differences varied
much more than the isolated microsecond-scale saving. One control run at
32 MiB took 586 ms where the paired trial took 1,339 ms. These samples do
not establish a repeatable end-to-end gain attributable to the split.
Keep the runtime trial off `master`.

Both TideFS arms returned `EIO` for an untouched damaged retained leaf,
before the merge, without changing the selectors. Restoring the damaged
byte after the owner kill recovered the predecessor and guard exactly.
In a separate mounted pair, both paths edited the 32 MiB file after
cold reopen, verified the retained version, then deleted its snapshot.
The next read-only import recovered the exact edited file and guard.
That pair checks logical snapshot deletion and continued protection of
shared leaves; it does not claim physical append credit or power-cut
coverage.

The range writer now has a tested seam for borrowing legacy rows. To
make commit cost depend on the dirty range, change what the selected
root names: a flat parent must still serialize inherited rows, and its
allocation and retirement consumers still build whole-file views.
Preserve exact frame identities and damage checks when replacing either
view. Keep mixed writable admission guarded until the same contract
works through replay and retention.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Base and runtime trial | `c010dcb4b4a6c5e63ccfcfdbea70d300b0473dc3`, `ac67c3695041aed90670bd48aa677d7bdc58aa56` |
| Tests, model, and fixtures | `a24888ee25226675060d66f249164229b9da66ea` |
| Linux executable | `7081127a317c07e1fd57564ade1d965b7bd4948175d1ec3bf75d7f2ddd5025d9` |
| QA guest | Linux `7.0.0-44-generic`; OpenZFS module `2.4.1-1ubuntu5.1`, tools `2.2.2-0ubuntu9.5` |
| Mounted retained-row trace | `da510a3cbbe56acbe898df3594cf4c8fe52e1c253dd2ab6bc4557e293e1c16da` |
| Untraced matched samples, first and repeat | `f3fe0e8bc1a19e4e687efcf9ac7070cef95277d2bfa4eb9b5ec8696055bab17d`, `95ea9df163ccb5a8c9f9c730037545570a817496d23f2a3c48371a23f84f1045` |
| Retained-leaf refusal | `be849386f48af76fc1e63ebf5169a5363a6a9893629254a10b0c2b931496ca52` |
| Cold edit and snapshot deletion | `5a230363ff5413dccaa25b0b46367394220985b18b27cfd001f38d5823b637b4` |
| Five focused Linux tests and Rocq model | `0305ac7c70e0bf54e2da26cbc492ba3ae4b189973cd40ecbf1d2bd079ea5f79c`, `188ff29b8a0705f491438ebf47623e533fe60658944f3f1f58e1f9b5badb1bcf` |

#### Separate file path copying from retained-data verification

A disposable singleton fixture replaced one 128 KiB frame through the
existing Pool-selected dataset-root API. The synthetic file root names
fixed 4 MiB mapping leaves. It authenticates each present leaf by digest;
that leaf names exact frame keys, receipt generations, and payload
digests. An absent leaf denotes holes without renumbering later slots.
The fixture replaces one mapping leaf and the file root. It does not
write the mixed-span format or register a product filesystem decoder.

| File shape | Path metadata payload | Legacy flat payload at the same row count | Off-path mapping leaves read by strict check | Retained frame bodies read |
| --- | ---: | ---: | ---: | ---: |
| Dense 8 MiB | 3,424 B | 2,612 B | 1 | 63 |
| Dense 32 MiB | 3,424 B | 10,292 B | 7 | 255 |
| Sparse 32 MiB, two data frames | 3,424 B | 132 B | 1 | 1 |

The metadata column counts one new leaf and one file root. The flat
column comes from the current legacy encoder's wire-length formula.
Neither counts the replacement data, receipts, Pool-root publication,
barriers, or recovery. A fixed-size path costs less than the flat payload
only on the larger dense case. An inline small mapping remains important
for small or sparse files. This is not a mounted or OpenZFS timing result.

A cold Pool open after staging found the exact predecessor. After root
selection, a cold read-only Pool open found the exact successor. The old
root reference still read the predecessor bytes and holes. This was an
explicit old-root read, not snapshot admission or reclaim. Both ordinary
filesystem open modes refused the experimental root without changing the
selectors. No new writable format shipped.

The damage test separates two claims. Corrupting a disjoint retained
frame left the touched mapping path intact. The strict check read the
retained body, refused the proposal, and left the three selector records
unchanged. Restoring the damaged byte let the fixture select and cold-open
both exact views. This is a staged/open boundary test, not a power cut.

An authenticated path proves which bytes an unchanged slot names. It
cannot prove that a body the owner did not read is healthy now. A cached
receipt or a subtree digest cannot distinguish the two media states in
this test. If the commit must refuse new silent damage anywhere in the
inherited file, keep and count the strict retained-body reads. Do not
move them to reopen or scrub and report the resulting `fsync` as an
equal-contract speedup. Any narrower reuse contract needs to state what
can invalidate a previous observation, which faults remain observable
at commit, and what cold recovery must verify before granting writes.

The next implementation decision is the scope of that proof. Price the
current check of retained data separately from flat manifest assembly.
Use a fresh cold owner, then test whether the same owner can reuse exact
verified dependencies under readback, relocation, repair, and reopen
without returning success on the damage case. Keep one Pool publisher
and track when a shared frame can retire. Only compare mounted `fsync`
against OpenZFS once both arms perform the agreed work.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Base and private fixture | `9e93a38bf62adfc8b55af4106e7a83ecea26fa42`, `f4289f08a8c8c49304aec9382f63726b9c735a71` |
| Exact Linux test executable | `c18b73e61705e420d9168edf1b7657166f9b18b4c7f63dca819b88fafa174df7` |
| Linux fixture and existing late-manifest refusal test | `1cddf1df76e1d4d30f2d184c9b38415253908afcfc74c7d85bc62e95f5a93693` |
| Rocq path preservation and admission model | `e48860f73316a42d574e923cda848bcb6d474abd18fef10499e88630d5a78335` |

#### Distinguish mounted evidence reuse from a fresh retained-body read

Ordinary mounted `fsync` on a raw singleton does not always re-read
retained frames. The checkpoint writer compares each retained chunk's
signed predecessor row, full content reference, and current raw payload
and receipt locations with evidence held by the same Pool owner. A
matching entry can skip the body read. The location check consults the
live inventory; it does not read the member. New plain chunks can reuse
the strict readback from their just-sealed batch. A dedup redirect does
not enter the retained evidence cache through this check.

| Dense file | First sync: retained body checks | Next sync: same-owner evidence hits | First sync after owner restart: retained body checks |
| --- | ---: | ---: | ---: |
| 2 MiB | 15 | 15 | 15 |
| 32 MiB | 255 | 255 | 255 |

Each operation replaced the first aligned 128 KiB frame through ordinary
FUSE writeback. Each publication consumed one just-sealed receipt. The
first sync and the sync after restart submitted 1,966,080 or 33,423,360
logical bytes to the traced retained-body checks. The warm sync made no
fresh retained-body calls at this site. These counts exclude preflush,
metadata, Pool receipt and readback traffic, and cold-open recovery. They
are not whole-`fsync` read totals. The clean cases reopened with the live
file, retained snapshot and guard byte-exact.

On separate 2 MiB fixtures, the test flipped a byte in the last frame
between `pwrite` and `fsync`. It never read that range through the mount
before injecting damage. The warm owner had checked that frame during
the preceding sync. The corruption changed neither its key nor the
in-memory birth evidence.

| Owner state | `fsync` of the first frame | Selector records | Live read of damaged range | Damaged cold read-only import |
| --- | --- | --- | --- | --- |
| First overwrite after mount | `EIO` before the traced publication check | Unchanged | `EIO` | Refused |
| After one successful overwrite and sync | Success; reused 15 retained observations | Advanced | `EIO` | Refused |

The pair reproduced with tracing disabled. After killing the disposable
owner and restoring the one damaged byte, a read-only reopen recovered
the exact last acknowledged file and guard in both cases. Neither arm
repaired damaged data. The test did not simulate a physical power cut.

A successful warm sync therefore establishes the new selection and its
write, but does not certify fresh health of every inherited body. The
read path and tested cold recovery retain strict checks. Treat this as
the observed behavior of the qualified path, not a decision to extend
that policy to newly reachable data, cold recovery, repair or reclaim.
In particular, the offline path-copy fixture's all-retained check is
stronger than the observed warm behavior. Report warm and cold costs
separately. For the next file-range experiment, pin the same checks for
fresh and retained data, stale or reborn placement, and cold reopen.
Count any work moved into import or scrub before comparing `fsync` with
OpenZFS. This census changes no production code or integrity policy.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Base and private trace | `772b6b178679dd0d4480acfd8d6fedb6c2788f85`, `6edb24ec01c9fadc93b950c15a6968f5151fbde7` |
| Private mounted fixtures | `a8411cfd65ad6aefdf373ceffb743581faabb00e` |
| Linux executable (trace off and on) | `59ad5cd14191fe3fa6936ea4df364808862dd8206f79541a96c14b13ac8eb60f` |
| Mounted first, warm, and reopened counts | `48f41a528b7abb633171e44062c6ee03aa580bf4122c02242f8283acfe16921d` |
| Mounted damage and read-only recovery, traced | `d9a13f96fa2bb0e423e126db558b92b900930cea86a766c790bff7e354eacfc8` |
| Mounted damage and read-only recovery, trace off | `807f606ceb8fb120bc151f38cc75d631d06c6bb5699de79e7bf3a347ee613c05` |

#### Withdraw retained placement evidence at the Pool boundary

The file mapping needs to know whether a previously checked dependency
still names the same placement. The raw append frontier cannot answer
that question: an inventory checkpoint can relocate a frame without
changing its record birth or consuming another sequence. The topology
epoch cannot answer it either: a repair can install a new receipt for
the same bytes and key within the same topology.

The disposable singleton trial compared an owner-local placement stamp.
It advanced a revision when the Store changed or removed an occupied
index entry or installed a replacement inventory. The stamp bound the
current owner, Pool, member and topology. The trial declined fenced,
read-only, and unsettled owners. It excluded the canonical root pair
from the revision increment; the caller would still need to authenticate
the selected root and path independently. No production path uses it.

| Linux fixture transition | Result |
| --- | --- |
| Vacant dependency and root selected through one shared preparation | Retained placement and stamp unchanged |
| Same-key repair with identical payload digest | Different receipt generation; old stamp refused |
| Real inventory-install copy | Same record sequence and append frontier, different location; old stamp refused |
| Replacement under an unrelated key | Retained placement unchanged; old stamp refused |
| Owner reopened or publication fenced | Old stamp refused |
| Byte damaged in place outside the Pool owner | Stamp unchanged; a strict read refused the body |

The serial route also invalidated the stamp twice while the retained
frame and its receipt stayed put. A vacant append replaced the receipt
high-water record after reopen. A later serial root selection changed
another indexed record outside the excluded pair. The trace did not
identify that record's role. Classifying both as harmless without tracing
their authority would weaken the test. The two existing checkpoint tests
also passed: a corrupt relocation source fenced writes, and readback
refused a damaged staged copy.

Keep the whole-member stamp out of the ordinary writer. It showed
withdrawal at selected placement transitions, but can discard useful
evidence on unrelated maintenance or normal serial operations. It cannot
detect silent media damage. Prefer scoped evidence attached to an exact
selected dependency, with withdrawal tied to changes that can replace
or hide that dependency. Do not use any placement witness to admit a
newly reachable body, settle ambiguous publication, or skip a strict
cold read. Measure the scope's false withdrawals, lookup cost, and
recovery work before comparing mounted results with OpenZFS. This trial
has no mounted speed or format qualification.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Base and private test-only trial | `7b34ad98ef5fe42209ba5512bf733d50647ba7fd`, `9da9a0cb19e7ee38b13bf64bff7a743da80e1bd6` |
| Linux test executable | `8f8de59cf55fe8696f3b409d3e0149a3e6713e81b3b53bed33e9a151444265a2` |
| Three focused Linux tests and withdrawal trace | `69dbdd2cda22c783ee02d5e3f90089d572f6a1bcdf1552ad44d2562331c32f97` |
| Rocq stamp model | `e70ed2b02bbb05140ba7ad843b0286e87e58d01206b3dd29392066a9b0b9e012` |

#### Compare an exact pair before adding placement watches

A singleton trial watched one payload key and its placement receipt.
Unlike the whole-member stamp, the watch stayed current during a serial
vacant append after reopen, serial root selection, and a rewrite of an
unrelated key. An indexed comparison made the same decisions without
registering a watch. It compared both record locations under one Store
index read lock and checked configured checksums under the Pool owner.

| Transition on disposable Linux media | Watched pair | One index view under the same owner |
| --- | --- | --- |
| Serial append, root selection, and unrelated rewrite | Kept | Kept |
| Repair with the same bytes and a new receipt generation | Refused | Refused |
| Move only the payload, then move only the receipt in a separate checkpoint | Refused each move | Refused each move |
| Logical deletion or conflicting configured checksum | Refused | Refused |
| Publication fenced | Refused | Refused |
| Replace the single watch with one for another key | Refused | Kept |
| Silent member-byte change with no index change | Kept | Kept |

Both checkpoint copies changed an offset without consuming an append
sequence. On import, the old watch refused and a strict read recovered
the exact receipt generation and digest. The indexed pair also differed
in that fixture; that is not a general reopen guard. A caller of the
indexed comparison must bind evidence to its original admitted owner.
A strict read refused the damaged body, as did a new watch capture.

Start with the exact comparison. It needs no registration or mutation
hooks and avoids an extra watch-table lifetime. It still costs two lookups
per pair. This trial did not measure that cost under an ordinary mount,
or show that a large retained subtree can be validated in constant time.
The model also shows a difference that matters to future designs: a watch
can remember a temporary mismatch even if the pair later compares equal.
Before relying on an exact comparison, bind it to a verified retained edge
of the selected predecessor and establish that the exact pair cannot
regain authority through an intervening transition within that owner.
Keep strict verification for new reachability, cold import, and unresolved
authority. Do not extend the experiment to the allocator or reclaim path.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Base and private test-only trial | `2e4afadae6d6ddea2f8d92681b2183c7fe037de5`, `25e95099c451cd8b1f425ce4801b780f5304a70c` |
| Linux test executable | `801cee329a8b6a67311ae1e7402c7c1d1f0b8b388ac89e5ee7b6882caf575c8a` |
| Three focused Linux tests, including two relocation fault controls | `78ac49d18fd9e8c825839b94ba953791b359acca8487a04b857b956feff1ed1a` |
| Rocq pair model | `e48860f73316a42d574e923cda848bcb6d474abd18fef10499e88630d5a78335` |

#### Check owner-bound pairs in ordinary mounted publication

The ordinary buffered patch still walks every retained row when it
changes a file. The mounted trial used the existing file format and
checked the same rows against the authenticated predecessor manifest.
Each reusable row had to match the full previously verified chunk
reference, the same admitted Pool and raw inventory, and the same
payload and receipt locations under one Store index read lock. The
trial refused unsettled placement, compared the configured checksums,
and used the existing strict read on a miss. New plain chunks used
the existing just-sealed path. Redirects did not seed retained evidence.

| One aligned 128 KiB overwrite | Cold retained body reads | Warm retained pair matches | Warm retained body reads | First sync after reopen reads |
| --- | ---: | ---: | ---: | ---: |
| 2 MiB file | 15 | 15 | 0 | 15 |
| 32 MiB file | 255 | 255 | 0 | 255 |

The baseline and the trial used the same executable with the trial
switch off or on. Both performed the same number of retained-body
reads. Both recovered the expected live file, untouched guard file, and
snapshot. The logged pair counts and logical byte lengths are not I/O
measurements. The trial neither reduced the retained row count nor
qualified a latency or throughput improvement.

On the damaged 2 MiB fixture, the first sync returned `EIO` without
changing the selected root. The warm sync selected a new root in both
variants. A fresh read of the damaged chunk returned `EIO`, and cold
read-only import refused until the test restored the byte. Reopening
then recovered the exact expected bytes. The placement comparison does
not replace media verification.

A separate lower-layer test failed canonical receipt verification after
staging the new pair. The retained pair's locations still compared
equal, but the live fence refused reuse. Reopen recovered the exact old
selected receipt, and evidence carrying the previous owner token still
refused even with all other fields copied from a valid current witness.
Rollback and relocation fault controls passed as well. This does not
establish every intermediate transition can safely restore identical
locations. Keep the inventory fence and the strict fallback; do not
extrapolate the mounted result to power-loss cuts or other carriers.

Keep this opt-in experiment off the product path. The next comparison
must change the work done by the selected range consumer: copy the
changed path while an authenticated retained subtree avoids a per-leaf
walk, or show where strict validation still forces that walk. Compare
ordinary mounted writes with matched OpenZFS only after preserving the
same select, recovery, and integrity guarantees.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Base and private mounted prototype | `c0d6eb6dab4064446f7f342357724b8b7fd978fe`, `48878a71b9ca330e5049634279b5c3ef39e3296c` |
| Mounted Linux executable | `4d2719afcfe31204b45ce0346d36f285278bf6fc656f15bd976fe5888aea9a95` |
| Candidate and baseline mounted routes | `e13fa3c81a212835aab26cb8d450991987b993035dca3b8446c413538054ab03`, `48f41a528b7abb633171e44062c6ee03aa580bf4122c02242f8283acfe16921d` |
| Candidate and baseline damage checks | `12948bf16c4658a9402c49db675f35cfdf5305ad7c1890cfd65cb9d387170882`, `d9a13f96fa2bb0e423e126db558b92b900930cea86a766c790bff7e354eacfc8` |
| Four raw Pool fault controls | `1ef3d4c474e4d4ccb2cc01839cc8e7a6818e33e13abbe064eff90173be1fec32` |
| Rocq decision model | `e70ed2b02bbb05140ba7ad843b0286e87e58d01206b3dd29392066a9b0b9e012` |

#### Copy the changed page and count the flat output separately

Copying the touched page reduced the rows copied in the in-memory
update. It did not reduce the work required by the existing on-disk
format. A private trial ran on the ordinary buffered patch path. It
kept one file view in the live owner and matched the exact prior
manifest placement before reusing its pages. It copied one page and
kept the other pages by reference. A miss rebuilt the view from the
strictly loaded legacy manifest. The same Pool publisher still
sealed the new body and encoded the existing flat manifest.

| Dense file, one 128 KiB overwrite | Cold or reopened input rows expanded | Warm rows copied in touched page | Output rows flattened | Warm retained references checked | Cold or reopened retained bodies read |
| --- | ---: | ---: | ---: | ---: | ---: |
| 2 MiB | 16 | 16 | 16 | 15 | 15 |
| 32 MiB | 256 | 32 | 256 | 255 | 255 |

A warm hit rebuilt no input rows before copying the touched page.
It still flattened the whole output and performed the same per-row
publication checks as the baseline. Warm checks reused prior retained
body evidence; they did not reread those bodies at that hook. Both
variants recovered the live file, untouched guard, and seed snapshot
exactly. Counts describe the named stages, not total work or device I/O.

The full walk has more than one caller. Admission builds a prospective
allocation map from the old rows. The legacy encoder writes each row.
The rewrite derives allocation and retirement state from flat layouts.
The signed transaction manifest enumerates the result's dependencies.
Cold recovery verifies the selected graph. The trial changed none of
these contracts and did not add persistent range pages.

In the 32 MiB fixture, changing one byte in page seven while writing
page zero still returned `EIO` on the first sync with no selector
change. The warm sync selected in both variants. A fresh read returned
`EIO`, and read-only import refused until the byte was restored. The
exact restored result matched the selection in each case. The tests
cut the affected owner to recover; they did not simulate power loss
between member barriers.

Keep this opt-in experiment off the product path. Test a selected
range root that keeps unchanged references without flattening them
for publication. The same trial must account for the exact allocation
and lifetime delta, preserve snapshot ownership, and trace the cold
recovery work rather than counting it as a warm win. There is no
latency, throughput, or matched OpenZFS result for the in-memory trial.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Base and private prototype | `ff25319070c380cea4c2af0cebb8400ce2a9ada1`, `648e574b06c48c497c2d251e923f6fe4ec1352d7` |
| Mounted Linux executable | `674c8626ece8a853a273781b81e92784aee99a97a51f79cf720d8fa66a79d5c0` |
| Candidate and baseline route comparisons | `fc578caebf7a67f2d701a790ae4bb035547ef36e250910d37623879e1e796a1f`, `83730bdd114437813bcb6f88cd1083e451f063b77ae85d0ba213c5709f734348` |
| Candidate and baseline off-path damage checks | `3743087220e5686ea2470f184e61717b02bcee2ff69e06d76c7f0fc529206198`, `841b4487506af2fc5b4ec3b74cb72a914df45382ea53dbd3b6c76ef249ebf82f` |
| Rocq page and flat-row model | `e48860f73316a42d574e923cda848bcb6d474abd18fef10499e88630d5a78335` |

#### Keep the replaced frame until snapshot removal is selected

A disposable Linux test selected a range root through the existing Pool
publisher without encoding a flat file manifest. One 128 KiB overwrite in
a dense 32 MiB file wrote one new mapping page and one new range root.
The two objects held 3,424 bytes of mapping payload. Seven sibling pages
kept their exact references. The strict input check still read all 255
retained bodies. The mapping count excludes the new data frame, receipts,
framing, and Pool publication.

The live mapping gained one frame and lost one frame, but that was not a
physical free. A typed catalog snapshot still selected the old frame. A
cold reopen after staging the new page recovered the predecessor. After
publication, reopen recovered the successor and the snapshot's complete
old file. Dropping an unpublished snapshot removal did not release the
hold; reopening after a selected removal did.

The test-only retention walker read the selected pages again before
calling the Pool's existing exact deletion path. An unreadable selected
page blocked deletion without advancing the append frontier or changing
the selection. After restoring that page, deletion and cold reopen left
the replaced frame absent and the successor bytes intact. The test did
not retire the old mapping page or test a product reclaim queue.

| Boundary | Observation |
| --- | --- |
| Replacement data and map page staged | Predecessor selected; snapshot held |
| New range root selected | Exact new live file; exact old snapshot; old frame still held |
| Snapshot removal staged only | Hold survives reopen |
| Snapshot removal selected, selected page unreadable | Retirement refused |
| Page restored, exact retirement completed | Old frame absent on cold reopen; new file exact |

Keep the prototype off the product path. The root is a synthetic semantic
filesystem root; the stock filesystem refused both read-only and writable
open without changing the selection. The fixture used the real typed Pool
catalog and snapshot references, but did not change ordinary filesystem
replay, allocation accounting, or reclaim. The next consumer must preserve
that distinction: a bounded live mapping delta can nominate a frame, but
only verified absence from the complete selected graph authorizes its
retirement. This test does not qualify mounted performance or a power cut.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Base and private test-only trial | `9ecf52e00322817af58d534de13e5f3ff60705a9`, `18d13ea23956e9c4307c3b4aa7f6f3ddf0d895a5` |
| Linux test executable | `623b335d5cc5ba6c69638cffd1fa1b4b67b73b0900d65f8722a0858896d45e49` |
| Two focused Linux tests | `b0e3266e9db9e24085004f10e352dd5b1214e501cdbd855ac7118937a5db6279` |
| Rocq decision model | `e70ed2b02bbb05140ba7ad843b0286e87e58d01206b3dd29392066a9b0b9e012` |

#### Bind the file range directory to the signed transaction

The offline Linux fixture selected a normal signed filesystem commit
whose manifest carried two content entries for an 8 MiB file: the
versioned file pointer and a digest-named range directory. It carried
no separate rows for the 64 leaf frames. The directory named two
immutable pages. Each page bound the logical position and expected
receipt generation and digest of its data. A second signed overwrite
reused one page and staged one replacement page, a new directory, and
a new pointer. Those three objects contained 2,032 bytes of mapping
payload, excluding the new data, full transaction metadata, receipts,
and member framing.

Read-only filesystem recovery authenticated the selected transaction,
followed the range graph, and recovered the exact live file and the
original snapshot. The retention walker protected the indirect page
and frame keys. It excluded the superseded page and frame from the
live root and kept the original frame through the retained snapshot.
An incomplete walk deferred instead of returning partial reachability.

Corrupting the pointer, directory, shared page, or off-path frame
caused both recovery and the retention walk to refuse. A valid Pool
receipt for different bytes did not authorize replacing the selected
page. A separate rewrite removed the directory's wire tag. The walker
recognized the directory from its signed key and refused instead of
treating it as ordinary content with no child references. These checks
left the selected root unchanged.

The trial is confined to the Linux test build and uses a narrow dense
layout. The normal decoder refused it, and writable recovery also
refused with the test decoder enabled. The signer and cold recovery
still checked all 64 frames. The test did not route ordinary mounted
writes through the format, update the allocator, run the product
reclaim queue, or establish a performance improvement. The next step
is to check the replaced path and exact newly reachable dependencies
without rescanning all retained data during a warm publication. Keep
strict verification on cold recovery and bound the work of the
retention walker before qualifying writable use.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Base and private test-only trial | `31800b97c8bc8aed2cadb99a31b867aafcfa8ed7`, `5148b3f5764cee125a23ed4ba11039a4cb43a784` |
| Linux test executable | `fa2c341e34a6eef5c69ceec12570a065a5566195bb1b5fd4d43a08b512c48936` |
| Signed recovery and retention test | `6044a718a0ab68b2ae5b85b47f20d78a7a861a954d29ef5d3c85317f7497d483` |
| Rocq reachability model | `e70ed2b02bbb05140ba7ad843b0286e87e58d01206b3dd29392066a9b0b9e012` |

#### Check a decoded digest through signed range recovery

A disposable offline Linux trial added a full-grain BLAKE3 digest to
each signed range row. The fixture computed it from the original
128 KiB input before encoding. The updated row still carried the exact
stored-frame checksum and receipt generation and digest. The test
confirmed that the overwritten grain was an LZ4 frame of 573 bytes.

The signer refused a staged graph with the correct stored frame and
receipt but a wrong decoded digest. The fixture gave the altered page,
directory and pointer valid, distinct keys. No selector changed. When
the test replaced the digest check with a length-only check, the
refusal assertion failed. The digest check therefore adds evidence
that the existing stored-frame checks cannot supply.

Both healthy selections reopened with exact live and snapshot bytes.
The second selection reused the unchanged page. Its replacement page,
directory and pointer grew from 2,032 to 3,056 bytes compared with the
plain range-directory trial. That count excludes the data, receipts,
other transaction metadata and member framing. Recovery and retention
kept the same damage and credit refusals.

The test decoder runs inline and walks all 64 grains. The trial does
not change the product format or test a shared codec worker. The next
cut should verify a single selected row's output from the codec lane,
including a same-length wrong result and a late result after withdrawal,
without adding any decode to ordinary publication or retention.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Private Linux test-only trial | `34256ad9bb7a0515c0efbd77d70b23c60733e343` |
| Linux test executable with `data-policy` | `3f0a4cf4cc7739d83b2c8ffe2e5fd693715efef02e0d5d9ffbf9efe5111d444f` |
| Recovery, retention and refusal | `07f1c91d7368dab63369bd4f43b5cde1990b9a02e5c1e3003718491cb4d61f5a` |
| Length-only control | `4c55a8d6acfdbfaec4d97c587d4186fa130ed88c9e96c88c15be1e570be9c651` |

#### Check a codec subprocess reply against the selected grain

An offline Linux test routed the selected LZ4 grain to a separate
process on the file-read path. The parent checked the stored frame and
its placement receipt before sending the frame. The child received no
member or import handle, selected mapping, or expected decoded digest.
The parent required the exact reply ticket, full decoded length, and
writer's selected digest before returning any file bytes.

The fixture rejected a same-length result with one byte changed, a
result with the wrong ticket, and a connection that closed without
returning a result. It compared all selector bytes after each refusal.
A fresh child returned exact file bytes twice on one connection. The
full signed-range test also checked the preceding recovery and snapshot
cases. Recovery, signing, and retention continued to decode inline.

The synchronous socket is a test control, not the shared codec service.
It uses a whole-file walk and copies the decoded grain over the socket.
The test did not cover withdrawal. The [one-slot follow-up](#discard-a-late-codec-reply-after-view-withdrawal)
covers that case offline. Neither test qualifies mounted progress,
scheduling across Pool processes, encode routing, or cost.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Private Linux test-only trial | `c8dfb4be09614b1380345c72a5043f1acf750345` |
| Linux test executable with `data-policy` | `07126750bdf3d9ddd33cdc32fe3cdf0a03f450dd3554ea2f4638123903f95d4c` |
| Signed file read and subprocess fault test | `fac0b8a4e76aae049c973bc8ac329c0e8a63f97019bee33c43013c0603ccf467` |

#### Discard a late codec reply after view withdrawal

On disposable Linux media, the reader checked the selected root's signed
manifest, then read the file's range pointer, directory, one page, and one
stored grain. It verified that grain's placement receipt and frame identity
before submission. With an unrelated grain damaged after recovery, this
lookup still found the selected frame while a whole-file read failed.
Recovery and retention still check the full graph.

The child finished decoding and held the reply. The harness withdrew the
loan and closed the read-only filesystem view. Polling while the child held
the reply returned pending, and neither retirement nor a second submission
could take the slot. After release, the owner drained the full reply and
returned no bytes. The slot stayed busy until explicit retirement. A cold
reopen selected the same root, and a new ticket on the same connection
returned the exact grain. The old ticket could neither withdraw, collect,
nor retire that request. The live file, snapshot, and all three selector
regions matched after the test. Removing the withdrawal check returned the
stale bytes and failed the discard assertion.

The test allows one outstanding request on the connection and uses one
fixed reply buffer. It copies over a socket and gives the child no shared
buffer or member access.
Here terminal collection means draining a complete ticketed reply from that
stream, not revoking a provider's writable descriptor. Withdrawal is driven
by the harness, not a Linux FUSE interrupt. A mounted trial must bind it to
the real request owner and show independent progress through the shared READ
pipeline before this seam can justify a runtime change. The [cost comparison](#price-the-checked-lz4-grain-handoff)
keeps this socket out of the mounted path.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Private Linux test-only trial | `da8af3538462c4ce439256a76cda3d0a9fab275d` |
| Linux test executable with `data-policy` | `dfaf85189faaf62b3505997baa942677f0f426febb5d7061a0f534ba4f48bf07` |
| Selected-grain and withdrawal test | `a0df374e94cad6a5307c792ae81a064962fcc1a1e6c7ef01c77a5ecbffa37ba9` |
| Withdrawal-check mutation | `8faaaed4900b952fa98817a1e016fbe893ef7ac26b1485c8d49d365c3f87ba31` |

#### Price the checked LZ4 grain handoff

Keep the copied socket as a custody test. In two offline Linux runs, its
median was about six times the median for checked inline decode of the
same 573-byte frame. Both paths checked the selected decoded digest and
compared the exact 128 KiB result. The socket reused one child and one
connection. The lookup arm reread and checked the pointer, directory,
page, frame, and their receipts with a previously authenticated manifest.
It did not decode. Both runs also passed the signed-range fault and recovery
checks.

Each arm took 768 warm samples per run, rotating the order of the three
arms across batches. Timing excluded process startup, cold recovery, and
manifest authentication. The guest reported 37.7% and 36.8% CPU steal over
the timed windows. This prices the test carrier under those conditions;
it does not measure isolated codec CPU time, mounted overlap, or capacity
against OpenZFS.

| Arm | Run 1 p50 / p95 (ms) | Run 2 p50 / p95 (ms) |
| --- | ---: | ---: |
| Warm selected lookup | 0.159 / 4.703 | 0.155 / 4.931 |
| Checked inline decode | 0.199 / 5.455 | 0.201 / 1.549 |
| Checked socket exchange | 1.272 / 27.102 | 1.175 / 20.520 |

In the [pinned mounted trial](../../validation/performance/hosted-singleton/HOSTED-RAW-PREFIX.md#read-a-plain-chunk-on-an-lz4-mount-during-the-held-pair),
the adapter can post a clean READ but the detached path admits plain
frames only. `NativeCleanRead` holds the work and reply without registering
the original request unique for interrupt handling. The native interrupt
callback handles the parked sync and successor write, not that READ. A
[follow-up mounted trial](../../validation/performance/hosted-singleton/HOSTED-RAW-PREFIX.md#interrupt-a-mounted-read-before-its-provider-retires)
matched the kernel interrupt to the exact parked READ. The test separated
reply withdrawal from provider retirement and observed same-mount and
peer-Pool progress on the other worker. The [payload and queue cut](../../validation/performance/hosted-singleton/HOSTED-RAW-PREFIX.md#cut-at-the-payload-and-fill-the-deferred-queue)
confirmed terminal drain at the data stage and found the intake cutoff:
three deferred followers still allowed the interrupt through; four stopped
kernel reads while the owner turn was held. Do not trade the receive cap
for an unbounded queue or let younger ordinary requests overtake the
older deferred work. The [pending interrupt probe](../../validation/performance/hosted-singleton/HOSTED-RAW-PREFIX.md#trace-the-pending-interrupt-at-full-intake)
confirmed that the kernel offers the exact interrupt through the same
readiness as ordinary frames. See [the intake contract below](#keep-read-loans-out-of-the-exclusive-owner-turn).
Preserve the [deadline result](../../validation/performance/hosted-singleton/HOSTED-RAW-PREFIX.md#fence-an-interrupted-payload-read-that-outlives-its-deadline)
when changing intake: terminal status let the pending `fsync` publish;
expiration fenced it. The provider retained the import claim after owner
death until the held operation dropped its descriptors. For compressed
reads, compare a worker that already holds verified input with the inline
control before adding another interprocess handoff.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Private mounted source audit | `81169acc580826160de4ab308ca2701cf6126b54` |
| Private offline cost test | `1550baf7eb4b171352f1c7de46abe7bc5f07f355` |
| Linux test executable with `data-policy` | `e902a27c90b4710f5dc1beef846b96280876fe7fcad5229f1c269fd3eda38532` |
| Run 1 | `67000d6f1d1641076d5edc0541bc278233bbae860d43e4a84a9c19013239e542` |
| Run 2 | `7ee54168854bce80c4dd07eedc62a688a78fe6aa0988bc1a114912b926f988f1` |

#### Keep READ loans out of the exclusive owner turn

A posted immutable READ owns a bounded worker credit, exact view and raw
placement pin. It does not need the exclusive Pool turn for its entire
lifetime. Preserve that turn for mutation and ordered root selection.
The current native adapter conflates the two: `holds_native_owner_turn`
is true whenever a READ slot is occupied. `Session::run_loop` then copies
up to four blocked frames and disables device intake until that turn
ends. That also stops interrupts for work the owner already accepted.

The [Ubuntu device implementation](https://git.launchpad.net/~ubuntu-kernel/ubuntu/+source/linux/+git/noble/tree/fs/fuse/dev.c?id=f8a33f0611396cdbc56531d1da30b903c527f928)
orders a queued interrupt ahead of ordinary work but exposes a single
readiness signal for both. It requires a device read buffer large enough
for the negotiated maximum WRITE. A reserve of one frame only buys one
read; a stream of ordinary frames can fill any finite reserve before a
signal arrives. A second reader, `POLLPRI`, or reducing the read buffer
to the size of an interrupt does not give the legacy device a control
lane. `EAGAIN` sent for an interrupt retries that interrupt. It is not a
retry contract for the ordinary request the adapter might receive.

The [exact-repeat trial](../../validation/performance/hosted-singleton/HOSTED-RAW-PREFIX.md#share-one-immutable-read-across-exact-repeats)
absorbed four followers into one READ loan without copying a deferred
frame or lending another member descriptor. A sixth read stayed in the
ordinary queue. No younger read joined across an older `fsync`. This
handles the identical-range case; the blanket owner turn remains. The
[resident `GETATTR` trial](../../validation/performance/hosted-singleton/HOSTED-RAW-PREFIX.md#answer-resident-getattr-during-a-parked-read)
showed that a different operation can drain without taking another
worker credit. It declined a dirty inode and kept later clean requests
behind that refusal. Keep that distinction between a bounded projection
and an operation that may refill or touch media. The
[retirement trial](../../validation/performance/hosted-singleton/HOSTED-RAW-PREFIX.md#retry-the-oldest-deferred-read-on-worker-retirement)
reused a freed reader for the oldest deferred READ. It kept the FIFO
and loan bounds, including the stop behind an older `fsync`. This removes
one cause of idle capacity within the existing held turn; it does not
make the turn safe for general concurrent admission.

**Next trial.** Separate the READ loan from the exclusive owner turn.
Keep one native receiver and the existing shared READ and WRITE pools.
Give the owner a bounded, ordered intake for conflicts rather than a
blanket hold for every posted read. In the first trial, an operation can
pass a READ only if its effects preserve that READ's selected view and
raw placement. Keep an older exclusive request ahead of younger
conflicting operations. Raw reuse or a conflicting publication waits
for retirement; if retirement is uncertain, fence before releasing the
pin. Do not promise that every `fsync` can publish past a borrowed view.
Keep the checked deadline result for conflicting `fsync`. A mere deadline
or a FUSE reply does not return the provider's descriptors or import
claim.

If a request targets an already-received, unstarted frame, cancel its
reply once without applying the operation, after checking the exact
session and unique. Check the original operation's interrupt rules
first; don't infer that all opcodes take an `EINTR` reply. Settle a
repeated interrupt without repeating the original reply. Keep any
unmatched retry bounded: immediate `EAGAIN` for an original trapped in
the local FIFO can put the same interrupt back ahead of the work that
would resolve it. The
[queued READ cut](../../validation/performance/hosted-singleton/HOSTED-RAW-PREFIX.md#cancel-one-unstarted-read-without-releasing-a-loan)
verified exact cancellation when one slot remained free. Both active
loans and the order of the surviving frames were unchanged. This does
not give an interrupt a way past a full queue.

Retain deliberate backpressure for an ordinary request that cannot fit
or safely progress. Do not discard one or make a successful read depend
on callers retrying `EAGAIN`. A bounded, lossless legacy receiver cannot
promise early interrupt service under arbitrary ordinary overload if no
ordinary frame can drain and the transport cannot peek by class. Report
that residual boundary and its deadline behavior explicitly. An
unconditional guarantee would need a separate transport contract.

**Acceptance.** On the same mounted fixture, fill the old four-frame
boundary with ordinary work, signal the held payload read, and require
one exact `EINTR` before release, with no early loan retirement. Add a
fifth ordinary frame before the signal; show the declared admission or
backpressure outcome, with no frame loss, duplicate effect, or
unbounded copy. Follow with an older conflicting `fsync` and younger
work. Trace FIFO order for conflicts, the remaining deadline fence,
peer-Pool progress, unchanged selectors on failure, and exact recovery
and scrub in both outcomes. Measure actual peak owned frames and bytes
and time to interrupt and publication. Keep the fixture's one-event
poll override out of the candidate and out of any performance run.

#### Limit successor verification under an exclusive Pool owner

An offline Linux trial verified all 64 predecessor frames under one
exclusive Pool owner. After that capture, the signed successor check
requested only the replacement frame and no retained frame. The trial
copied one page, kept the other page's exact record pair, and sealed
vacant objects through the funded raw-singleton replacement API. The
owner could not run reclaim, relocation, repair, or a competing write
between the capture and selection. The fixture retained neither a cache
across transactions nor a proof that surviving media remained healthy.

Damage to the last off-path frame before capture refused the operation
without an append or selector change. Short staging, final-read, and
commit grants left the predecessor selected. The Pool refused the
wrong attempt, reuse after selection, and a staged proof passed to a
reopened owner. Cold recovery still returned the exact live file and
original snapshot and refused damaged selected dependencies. Writable
filesystem recovery stayed closed.

The 64-frame capture is part of this operation's cost. The one-frame
count describes the signed graph check after capture; it does not count
Pool staging readback, metadata, or selector reads. There is no mounted
performance result. To remove the full walk from a normal write, carry
verified placement identities from a mounted, authenticated predecessor
and withdraw them before any overlapping mutation. Qualify that lifetime
with conflicting writes, reclamation and owner succession before
changing the writable format or widening the carrier.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Base and private test-only trial | `e973170d06b47b38fd44308d2fad68f93731b6ba`, `19ba513542409bac065d241bb7b3c5cfb335e240` |
| Linux test executable | `951157848ad4478baaf7045096cba021d7e54fc5befd65615a4d6b9f9cca1297` |
| Signed successor and refusal test | `a7de6d4ac8cd0f11fb67c225851da4d0441d942672f7cb1391619d796be94056` |
| Rocq reachability and append model | `f0532d0e8a885018e887fe9f2fc1415078fabe8f12825919a931ee3c625a3996` |

#### Recheck a changed receipt during ordinary mounted writes

Two clients wrote disjoint 128 KiB ranges of the same mounted file.
Both writes returned before either client called `fsync`. One checkpoint
sealed both writes while reusing the verified placement observations for
the unchanged frames. This tests the lifetime of those observations in a
normal FUSE write path. It does not show simultaneous execution inside
the Pool owner.

The private fixture then used that same owner to append an identical
placement receipt in a different record slot. The payload slot, receipt
generation, and inventory epoch stayed the same. The next checkpoint
strictly reread that one retained frame and reused the others. A later
checkpoint reused the renewed observation. Both the existing verifier and
the exact pair trial behaved the same. Read-only import after a process
kill returned the exact live file, untouched guard, and original snapshot.

| Verification requests | 2 MiB file | 32 MiB file |
| --- | ---: | ---: |
| Strict retained frame reads on first overwrite after import | 15 | 255 |
| Retained observations reused when both writes sealed | 14 | 254 |
| Strict retained frame reads when its receipt slot moved | 1 | 1 |
| Retained observations reused after the strict reread | 15 | 255 |

The ordinary path still visits each retained reference in the flat
signed manifest. These counts do not measure throughput or remove that
linear work. The receipt rewrite was a fault injection, not a supported
repair operation. The trial does not qualify reclamation, relocation,
or reuse across owners, and it does not put the signed range format on
the writable mount. To reduce the retained-reference visits, the range
consumer needs custody for a whole unchanged subtree with withdrawal
before any conflicting mutation. Another per-frame cache would leave
the measured scaling cost in place.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Base and private mounted trial | `571cc80b1ef110ddc0040dcf65642edf5ef6723e`, `d91744244536f7b6e97b94ab3528717d1f7f7275` |
| Linux CLI executable and fixture | `8e656336c90f71237a7a27b83a34177e50c21226283850e6c7f9a79ad0b57881`, `47f12f529499b402dff4a956ada7c49a375afb486b78ccf4601d697b1addeccd` |
| 2 MiB exact pair and existing verifier | `c533723d9ab99d40e64ee31f9cf1c0d750f24d480cb8ec1404dac402bbde1009`, `ec232f1545710f4cab578f49404bc0f7e3c7441a4f9a2b64ec8180342c078d5a` |
| 32 MiB exact pair and existing verifier | `0f1589270d1fceb26da1683facd14acb8e81d884f6d206d48120b11b088c74d0`, `4ba96bafe20a7aa01415b466c894be8998dc95736522125358c7e04d1b987c0f` |
| Rocq placement decision model | `87696c04fea9fc5d85183a5c6b8c26d7ef7026cd2285f9c336d37ad7c4114cd2` |

#### Reuse one verified range page across signed successors

A private Linux trial registered one off-path page from the selected
signed graph. Registration strictly read its 32 data frames and recorded
66 names: the page, its frames, and their placement receipts. Two
successive overwrites under the same Pool owner reused that registration.
Each still checked 32 predecessor frames on the changed page and one new
frame. Neither read any of the 32 retained bodies on the unchanged page.
These are graph verifier requests, not total member I/O.

An unrelated append left the registration current. It made three
membership probes, including the receipt ceiling update. A receipt-only
rewrite made one probe and withdrew the registration even though the
logical receipt and payload stayed the same. The old token refused the
next attempt before append. Strict verification registered a new token;
the old one stayed invalid. The second successful overwrite used the
same renewed token as the first and made 22 mutation-side probes across
its staging and selection. Reopen discarded the token. Strict cold
recovery still returned the exact live file and original snapshot.

The fixture supports one watched page under a writable raw singleton
Pool owner; the filesystem decoder still refuses writable recovery.
Individual location changes probe only the name they touch. Wholesale
index replacement clears the watch. This is placement evidence, not
proof that untouched bytes are still readable. The trial does not qualify
production repair, reclaim, overlapping filesystem allocation changes,
or the cost of indexing many watched pages. Measure that cost and test
withdrawal through real maintenance before relying on subtree custody
in the mounted writer. No OpenZFS or mounted performance result follows.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Base and private range-page trial | `25850aff54b011d99ec2ce670057a19cea0ef281`, `b706d4a0049a91a6adcdca42256e500849acbca1` |
| Linux test executable | `9c0ed62cfa82d417bcf296a440e49410b9968e974474f2d786ffa0fc79fd8a32` |
| Signed successor and withdrawal test | `c275b09575b0402ed3c02fd905e237bfa9a09779b10fe7043f0a7089fbbd614a` |
| Rocq reachability and withdrawal model | `99a6704258822ca71cbc86001bd22c279bfa19b98dd2513510b2a59528c8e97f` |

#### Bound the cost of withdrawing range-page evidence

A private Linux trial indexed registrations by dependency name so an
append did not have to inspect all 64 registered pages. An unrelated
object append made two membership lookups and withdrew none. Repair
through the Pool republished the same payload with a new receipt. All
four registrations sharing that dependency expired; their removal
unlinked 16 memberships. Unrelated registrations stayed current.

After the Pool drained its post-repair state, native retirement of an
unreferenced fixture object expired one registration. A declined
retirement left it current. Compaction exposed a separate authority
change: the Pool could select a new inventory without replacing any
live index locations. The trial clears registrations when that
inventory is selected, even if those locations do not change. Cold
reopen verified the same selected filesystem root, the repaired bytes
and receipt, and absence of the retired object.

The trial refused a 65th registration, a fifth registration sharing a
name, and a registration that would take membership from 990 to 1,056
against a limit of 1,024. Explicit release restored credit without
reviving the old token. These are fixture limits and request counts,
not product limits or a throughput comparison.

The larger fanout test uses raw objects outside the selected filesystem
so retirement is legal. A separate signed filesystem test still used
one registration across two successors and recovered exact file and
snapshot bytes. This does not qualify multipage mounted allocation,
shared-worker progress, or repair on all topologies. Before relying on
registrations in the mounted writer, compare their memory and renewal
cost with carrying exact selected allocation lifetimes. In particular,
a global inventory change can force revalidation of every registered
page even when a write changes only one page.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Base and private trial | `5e95bb1a1d7a689b04204e9ebced72871c9138a6`, `f065cb01f1ddd17ce7fb624c5ed5a8b00507b4bd` |
| Linux test executable | `0cd668c122496e9f326da17d5bb0f5eda8668ab91ef28fa4044e5ea863e9d596` |
| Native maintenance and signed successor tests | `96d1b103e689ab6e79ff05a8f23b6e0e7f008ee9e6bb7d79078dd845ece67d4c` |
| Rocq reachability and reverse-membership model | `7c97b18da34e49eb514d1cad5901f51c328894ece2ffd401a7bec2d34c3040ac` |

#### Carry placement evidence only through a verified no-move inventory

Paired offline Linux tests compacted the same 8 MiB signed file fixture
between two overwrites. Both published 15,863 bytes of raw inventory
metadata and compared 264 replay-index entries. The canonical receipt
selection, signed filesystem root, and the sampled payload and receipt
locations stayed the same. The native checkpoint verified its predecessor
and installed the inventory under the same mutable Pool owner.

| Filesystem graph requests after compaction | Strict renewal | No-move carry |
| --- | ---: | ---: |
| Unchanged-page bodies reread to establish custody | 32 | 0 |
| Changed-page predecessor bodies | 32 | 32 |
| New body | 1 | 1 |
| Total | 65 | 33 |

The carry advances existing registrations only at the successful native
selection seam, with no copies, completed retirements, or omitted live
keys. Out-of-band damage to an unchanged body did not change its placement
evidence; a strict read refused the damaged body. After restoring the
body, both variants selected the overwrite and recovered the exact file
and original snapshot on read-only reopen. Reopen discarded custody in
both cases. Writable filesystem recovery remained closed.

This avoids a second graph read, not the native inventory work. The
request count excludes compaction, Pool staging readback, and metadata
reads. No mounted speedup follows. Neither the same logical allocation
birth nor the same receipt generation authorizes carrying evidence across
relocation. The next trial checks both boundaries; mounted allocation
and replay still need validation before writable use.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Base and private trial | `bc404e02016f9ff6ae48d41823d3d3fda69276c0`, `77241661167903c60eb67b1633cc3a0cea2df80d` |
| Linux test executable | `7a50f25b26c46842420c016fed8e3366643f9b1b15277110ac63292d9cfdc7e8` |
| Native inventory and signed successor tests | `eb9db1cf801d424426edf246778b75b8ab5d79c9f5e01cdc7e1d3e95d34a6939` |
| Rocq indexed-evidence model | `f990327820c7e0de2c2185fa0c21ec662d961c689506a2b21b1afe9a2f285d04` |

#### Refuse old placement evidence after a move or a split selector

In the signed overwrite fixture, moving a live off-path payload and its
receipt changed two indexed offsets without changing either record's
sequence, the receipt, or the payload. The test chose deterministic free
space for the move. The native inventory installer copied and verified
both frames before selecting the new inventory. This exercises the real
installation path, not the production repack planner's choice of records.

The old registration could not stage the next overwrite. Strict renewal
reread 32 unchanged-page bodies, then the overwrite took 32 changed-page
reads and one new-body read. Read-only reopen recovered the new live file
and original snapshot at their exact contents, including the moved pair.

A separate test stopped after the first inventory selector had synced and
verified. Only one inventory selector changed; the filesystem root and
its receipt selectors did not. The live owner required reopen and refused
the next overwrite without advancing the append frontier. Read-only reopen
read the last acknowledged file and original snapshot without repairing
the split pair. This was an injected return after one sync, not a power
cut; it does not qualify every ordering, topology, or mounted write path.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Base and private trial | `933450891a7cd5be3597268c9972551b64cb6657`, `253dbd31cf64e10f1d03c5fe71c5f50b84d642a3` |
| Linux test executable | `8b2bb67d897af7895d7ae536f26616988f2eeaf3fb978f18c9b9495d42b8336f` |
| Five native custody and recovery tests | `1727fbc96d233d750e0b16b4df2273dd7a9da85768bd08dcb6a8353aa6a7a0ee` |
| Rocq model, including the two-selector live requirement | `003974cb4fe114d51c7d2eed462e080514b2036c2028e95effd020fa8e9fb5fb` |

#### A granted file that still cannot finish

On a 96 MiB member, sync a 64 MiB sibling first, then allocate 16 MiB to a
second file and reopen. Write distinct nonzero data into the grant with direct
I/O and sync after every write. At 4 KiB per write the control stopped at
6,787,072 bytes. Its recovered inventory had 1,716 reclaim entries, each for a
distinct obsolete physical record of the same filesystem usage counter. A
separate trial that retried compaction had 3,200 such entries. Do not drop
those entries from reclaim; stop creating the replacements.

A trial put the filesystem counters in the transaction's authenticated
superblock and checked the reserved subtotal against the selected Pool grant.
There were no separate counter records or matching reclaim entries in the
new image. The 1 MiB control spent the entire grant. The 4 KiB run synced
13,049,856 bytes and still refused the next write, leaving 3,727,360 bytes
reserved. After killing the owner, a read-only mount verified the written
prefix, the zero suffix, the reservation and the entire sibling.

The recovered checkpoint had 17,600,512 bytes in 239 aligned staging gaps.
Only 549,664 bytes were available for raw data in its selected append window
after the recovery reserve and stop header. Even treating every retained
record as movable, no single disjoint staging gap could hold the checkpoint
and all copies needed to make a 7,512,064-byte window in one transition.
That window covers the remaining grant priced as 4 KiB records with their
receipts, plus the reserve and stop header; it does not fund all publication
work. The best single-gap placement fell short by 463,430 bytes. This is an
enumeration for one recovered image, not a general impossibility result.
Test multiple staging ranges or successive safe relocations against this case;
never count scattered gaps as spendable until the Pool can actually use them.

#### Smaller file records do not make the grant spendable

On `926b85415`, the [mounted reservation test](../../validation/fuse-reservation-spend/README.md)
spent all 16 MiB with a sync after each 1 MiB write. With a sync after each
4 KiB write, it returned `ENOSPC` with 4,710,400 bytes still reserved.

To isolate record size from the sibling's layout, sync the 64 MiB sibling
with 128 KiB records, export the 96 MiB member, and take three byte-identical
copies. On each copy, set `TIDEFS_CONTENT_CHUNK_SIZE` before creating and
reserving the target, then reopen and sync every 4 KiB write. Remove the
override for cold readback. All three copies recovered the exact sibling,
written prefix, zero tail and reservation after killing the mount owner.
None finished the grant.

| Target record | Bytes synced | Bytes still reserved | Largest observed target manifest (rows) | Manifest bytes |
| --- | ---: | ---: | ---: | ---: |
| 128 KiB | 10,887,168 | 5,890,048 | 84 | 3,412 |
| 32 KiB | 11,407,360 | 5,369,856 | 349 | 14,012 |
| 4 KiB | 8,269,824 | 8,507,392 | 2,019 | 80,812 |

The manifests are intact frames observed in each stopped member, not a count
of selected or reclaimable bytes. Each row costs 40 bytes. A smaller record
reduces the payload replaced by one write but can enlarge the manifest that
must be published with it. These runs don't establish an optimal record size
or isolate the cause of `ENOSPC`. Keep dense writes in large frames and test
a mapping that can publish a changed range without re-encoding unrelated rows.

#### Omitting the duplicate extent ID table did not fund the grant

On `0a13365ee`, create the 64 MiB sibling, reserve 16 MiB for the target
and export the member before writing the target. Spend the grant on two
byte-identical copies, syncing every 4 KiB write. The trial omitted the
allocator's ID table only when every ID, logical range and reference count
could be reconstructed from the ordered extents and no free was pending.
It did not change the file content map, admission threshold or Pool allocator.

| Writer | Bytes synced | Bytes still reserved at `ENOSPC` |
| --- | ---: | ---: |
| Unchanged | 11,812,864 | 4,964,352 |
| Derived ID table | 12,075,008 | 4,702,208 |

After killing each owner, a fresh read-only mount verified the written
prefix, zero suffix, remaining reservation and all 64 MiB of the sibling.
Both writers also spent the full grant in separate 1 MiB controls. The
compact representation was present in the trial image; saving the table
alone did not let the 4 KiB writer finish. This pair does not establish a
general capacity gain. Keep the existing format and test an update that
publishes only the changed file-mapping range and its path to the root.

#### Grouping allocation records by file offset did not fix the spend

On `5e1a520f8`, a trial grouped allocation records by their starting offset
in 128 KiB spans, with at most 32 rows per page. It did not change data
frames or Pool placement. Starting from byte-identical copies of a 96 MiB
member with the 64 MiB sibling and 16 MiB grant already synced, each 4 KiB
direct write was followed by `fsync`:

| Allocation layout | Bytes synced | Bytes still reserved at `ENOSPC` |
| --- | ---: | ---: |
| Unchanged | 12,460,032 | 4,317,184 |
| Logical allocation pages | 11,784,192 | 4,993,024 |

Both read-only mounts after owner `SIGKILL` verified the exact prefix, zero
tail, outstanding reservation and entire sibling. The trial pages were
present in the stopped member. On a freshly created member the trial also
stopped early with 4 KiB writes, while 1 MiB writes spent the full grant.
This pair is not a general performance comparison. Keep the existing
allocation format. A 4 KiB change still replaces a data frame of up to
128 KiB; the next comparison must change that payload cost as well as
bound the mapping update, without losing the unchanged frame slices.

#### Short frames preserved data but did not make the grant spendable

A singleton trial based on `34eb39875` kept 128 KiB frames for dense data.
An aligned 4 KiB overwrite selected a new short frame without rewriting the
unchanged slices. The file and transaction manifests still listed each live
frame individually. Reclaim and snapshot rollback preserved both file versions;
full and incremental filesystem receive also preserved the bytes and the
outstanding grant under the receiver's own root key. On a FUSE mount, six
synced overwrites of four distinct pages in a dense file and a reserved file
survived owner `SIGKILL`. Read-only import verified both files, hole boundaries
and 385,024 unspent bytes. The member contained the four expected short frames.

The [reservation-spend test](../../validation/fuse-reservation-spend/README.md)
then ran with a 64 MiB sibling and a 16 MiB grant on fresh 96 MiB members:

| Direct write and `fsync` size | Bytes synced | Still reserved on cold import | Result |
| --- | ---: | ---: | --- |
| 4 KiB | 7,663,616 | 9,113,600 | `ENOSPC` |
| 1 MiB | 16,777,216 | 0 | Full grant spent |

Both arms recovered the acknowledged prefix, zero tail and complete sibling.
The 4 KiB arm reached 1,871 pages; its stopped member contained a 74,892-byte
file manifest with 1,871 short-frame rows. That is one file's mapping, not a
measurement of all writes or a matched comparison with the preceding trial.
Keep this format off master. Bound both the file-mapping update and the
transaction's description of its dependencies before repeating the spend test;
smaller payloads alone do not satisfy the capacity contract.

#### Replacing a complete span reduced the mapping but did not fund the grant

On the last 4 KiB write into a 128 KiB span, a second trial read and verified
its other 31 short frames, then selected one native frame instead of 32 short
ones. In the filesystem test, reopening selected the one frame. After reclaim,
rolling back to the snapshot before that last write restored all 31 pages, the
hole in the middle and its reservation. Changing one source frame's placement
receipt made the fold fail without advancing the committed root.

Each pressure run started from a byte-identical copy of a 96 MiB member
with a synced 64 MiB sibling and a synced 16 MiB reservation. The writer
used direct writes and called `fsync` after each one.

| Mapping | Write size | Bytes synced | Still reserved on cold import |
| --- | ---: | ---: | ---: |
| Keep each short frame | 4 KiB | 7,688,192 | 9,089,024 |
| Replace complete spans | 4 KiB | 12,521,472 | 4,255,744 |
| Replace complete spans | 1 MiB | 16,777,216 | 0 |

Both 4 KiB runs returned `ENOSPC` on the next write. All three recovered
the synced prefix, zero tail and complete sibling on read-only import after
a FUSE owner kill. The stopped folding member contained a 4,532-byte file
manifest matching the acknowledged prefix: 95 native frames and 17 short
frames. That count describes a file mapping, not total metadata or workspace
needed to commit. Folding helps this sequential workload but does not bound
the cost of scattered edits, and it does not make the reservation spendable.

On a copy of the stopped member, the first 4 KiB retry failed in buffered
write admission, before it could publish a frame. The claim used the native
128 KiB grain and requested 137,122 bytes; the Pool reported 89,390 bytes
available for that claim after charging zero other claims. Reopening again
verified both files and exactly 4,255,744 bytes still reserved. For this
trial, admission must price the frame the writer will actually seal: a
short frame for an isolated edit, a native frame when completing a span.
A later write into the same buffer can change that plan and must fund the
replacement before acceptance. The next test must still pay for durable
publication and spend the *whole* grant; reducing a quote alone is not proof.

#### Pricing the short frame exposed exhausted raw append credit

Charging for a short frame instead of a native frame let the previously
refused 4 KiB write sync. After the owner was killed, read-only import
verified that extra page, the unchanged sibling and the reduced reservation.
In a separate buffered-write test, extending one dirty page into two either
acquired the larger claim or left the first page and its claim intact. Both
outcomes survived sync and reopen with the expected bytes and reservation.

From the same post-grant member as the preceding trial, 4 KiB writes synced
13,119,488 bytes before `ENOSPC`, leaving 3,657,728 reserved; 1 MiB writes
spent all 16,777,216 bytes. Both recovered on read-only import after owner
loss. On a copy of the new stopped member, the next page requested **9,786
bytes**, with no other claims charged. The Pool counted 19,102,349 bytes free
in aggregate, but its raw member reported **zero data append credit**. The
write was refused before buffering. No smaller positive frame quote could
make that retry fit.

Keep the experimental format off master. Test whether the Pool can turn
the remaining grant into placeable data *and* retain the workspace to select
and recover its successor. Preserve the metadata and recovery reserve. The
acceptance test is an immediate write through the mount and full conversion
of the grant, not a positive aggregate free-space counter or an extra user sync.

#### Scattered staging paid for one page, not two grants

The mounted `fuse-reservation-spend --split` case alternates synced writes
between two 8 MiB grants beside a synced 64 MiB sibling on one 96 MiB member.
At the first 4 KiB refusal, one captured layout had 117 predecessor-free gaps.
A legal 12,869,632-byte successor window could be cleared by copying 945,272
bytes of complete records into disjoint staging space. Counting the 258,048-byte
checkpoint, the plan used 25 gaps. These are measurements of one frontier,
not a bound on all possible placements.

A separate mounted trial selected a 12,877,824-byte window by relocating 224
records without spending the peer grant. The next 4 KiB write synced. That
one sync appended 185,629 bytes in 32 records, including a 131,340-byte data
record, a 23,492-byte filesystem plan and 16 placement receipts. The other
file's next write still got `ENOSPC`. Read-only import after owner loss
verified prefixes of 217,088 and 212,992 bytes, both zero tails, the sibling
and exactly 16,347,136 bytes still reserved.

Keep the scattered planner out of the product. A window that covers the
next claim is not backing for a sequence of conversions. Test a bounded
update to the changed data range and its mapping, with the space needed to
publish and recover that update charged separately from the other file's
remaining grant. Use both complete files, not a successful retry, as the gate.

#### Two grants: changing write size must still work

A singleton trial combined short data frames and native-span folding with
checkpoint placement that protects the other writer's remaining grant.
On byte-identical copies of the post-reservation member, the public writer
(`2668fc955`) synced 212,992 bytes per file; the trial synced all 8 MiB per
file. The [mounted test](../../validation/fuse-reservation-spend/README.md)
at `9c340fb1a` killed each owner before closing either writer or syncing the
directory. Read-only import verified both prefixes, zero tails, the original
64 MiB sibling, and the precise remaining reservation (zero for the trial).
In a separate matched run, the short-frame writer **without** demand-driven
placement synced 4,984,832 bytes per file before refusal.

Do not ship that combination as-is. On a freshly reserved pair, write and
sync 4 KiB to the first file. Write the next 8 KiB with `O_DIRECT` and sync
again. The public writer recovered all 12 KiB. The trial returned the full
8 KiB from the second write, then `EIO` from its `fsync`; only the first
4 KiB recovered. Its plan cannot replace mixed native and short frames for
that write shape. Price and implement the same changed ranges in admission,
publication and retirement. Exercise the size change before the native span
has folded, along with truncation, snapshots and receive; a run consisting
only of page-sized writes misses this regression.

#### Spend competing grants with native file records

Changing write sizes doesn't require mixing two frame formats. A sparse
file with no stored rows reads as zero at every offset. On its first
write that spends a reservation, choose a native record width of at most
16 KiB. Admission and publication use the same width; once the map has
rows, their positions keep their stored meaning. Finite content capacity
charges one native slot per occupied row, including a partial final row.
Charging eight 16 KiB rows as eight 128 KiB rows made a 128 KiB granted
write fail to sync under a 512 KiB limit.

When a granted write cannot fit the active member window, price a new
window for both the writer and the other files' outstanding reservations.
Moving retained data does not pay for the write: retry ordinary admission
after the move. The [model](../../proofs/local-root/NativeGrant.v) checks
empty-map reads, byte coordinates, record charges and the peer capacity
inequality. It does not prove that the allocator can find a window.

On identical copies of an existing two-grant member, the previous writer
synced 630,784 bytes in total with alternating 4 and 8 KiB writes. The
native-record writer synced all 16 MiB. Read-only import after owner loss
verified both 8 MiB files, the 64 MiB sibling and no unspent grant. This
is not a throughput or power-loss result.

### Select a bounded mapping update, not a new member inventory

The first [raw-member test](../PRODUCT_BACKLOG.md) holds A before its
positioned install, writes B to a separate range, and then syncs and reads
back B. A changed inventory can select B without A; reimport still ignores
A after its bytes are written. That establishes independent physical
installation and visibility on the current raw format, not a practical
per-file commit. The test funds its placements directly and rewrites a full
member inventory. It is not a mounted writer or an allocator.

An [exact reuse test](../../crates/tidefs-local-object-store/src/store.rs)
combines a late read pin with a scattered retirement plan. The plan frees
an old pair and moves four live records to fund a new append window. A
reader pins the old body after planning. Installation returns without
changing the member or unlocking Data credit, and the reader returns the
old bytes. After the reader releases its pin, a new checkpoint permits a
write at the old body's exact offset with a later birth. The old read
source cannot acquire a pin on that new window. Read-only reopen recovers
the replacement, relocated records, and prior replay write, with the old
pair absent. Three file-backed and three loop-device runs passed on Linux;
all 50 focused raw checkpoint tests passed. This exercises the current raw
Store, not mounted allocation, provider loss, or physical power failure.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Extended `raw_checkpoint_stages_descriptor_in_a_smaller_gap` test | `daa3551194423d5d773cd39adcd992a45ed2b08a` |
| Six file-backed and loop-device runs | `c07b5b6b74a5f7fdce028860a1e43e11aac789a9b74f91c245c2c269086108f3` |
| Linux raw checkpoint suite | `436433f8151f621858e47ce12e09756a1bdc3f14107b5e8327c091a0a8d79690` |
| Release test binary | `1be1eea13b6b38613def64e4624cfed2b3d1f6fe584657d553f4f01ef9c23ff7` |

For the mounted path, put the bounded changed mapping and allocation pages
behind the **existing canonical Pool root and its receipt**. The Pool
publisher selects both roots in the same commit, so recovery cannot see a
file mapping without its allocation or a freed extent still referenced
by a retained root. Keep the raw member inventory as an occasional checkpoint
of its own control records, not the foreground selector for data placement.
Recovery follows exact authenticated extent references; it never concludes
that a frame was selected just because it is valid or sits next to a
selected frame. A selected mapping with a missing or wrong extent refuses.

A completed body is not enough to call mounted `fsync` independent. The
current `sync_inode` and `fdatasync_inode` both reach `do_commit`, whose
`flush_all_write_buffers` can pull in an unrelated file. If A is parked,
B's publisher must either select a ready set that keeps A's predecessor
(and compatible namespace dependencies), or wait outside the owner when
B actually depends on A. Do not just skip A in the flush loop: the live
inode may already name A's unsealed version, and intent replay and dirty
tracking must retain that exact debt. An ordinary mounted test must see B
reach the member while A is held. A second test must cover independent B
sync and exact reopen while A remains unselected, then verify that sync-all
still includes A once it is ready.

One tested way to keep the current commit group correct is to stage the
body **before** accepting the write. A pending attempt owns bytes and a
range but leaves the live inode on its predecessor, so a sync of B need
not project away an already accepted mutation of A. Recheck the exact
predecessor, open handle and operation policy before admitting the stable
result; a competing write or truncate must not authorize the stale plan.
Use the existing inode, extent, intent and commit-group accounting at
acceptance. This does not make the selector asynchronous or excuse an
owner wait during credit reservation, receipt seal, or later publication.
[MountedWriteBeforeAdmission.v](../../proofs/local-root/MountedWriteBeforeAdmission.v)
checks the abstract acceptance rule. Measure same-inode ordering at both
boundaries. On the tested Linux FUSE path, a separate `open` and a read of
the predecessor completed, while `close`/flush, truncate and chmod did not
finish until the direct write returned. A filesystem-level test bypassed
that kernel ordering and confirmed that a stale stable body cannot enter
the filesystem. Keep such a test for other carriers and owner-controlled
changes that need not inherit FUSE's ordering. A stable token retains its
reserved range and admission credit until the original owner consumes or
discards it; its on-disk birth alone does not grant another owner the right
to publish it.

The receipt append can use the existing raw replay order without holding
the owner through device I/O. Reserve two consecutive record births and
the final stop header in the selected append window. Do not repair or
switch windows as part of this reservation. The host worker installs the
complete range, crosses the member barrier, and verifies its exact bytes.
The owner then checks the original ticket, member epoch, offset and next
record before moving the index and frontier. While this runs, allow reads
and disjoint body reservations from already durable credit; park another
receipt on the original ticket's completion. Do not let an ordinary
append, barrier or checkpoint step onto the reserved frontier. Idle
reclaim keeps its debt. A live busy frontier is different from a lost
completion, which requires reopen. This handoff does not select a new
filesystem root. [DetachedReceiptFrontier.v](../../proofs/local-root/DetachedReceiptFrontier.v)
models the retirement check, not the kernel, raw replay, or caller coverage.

When both body ranges are held, defer a qualified first-chunk write
before charging a new range or birth. The queued request holds one
bounded input and its reply credit, not a range or a worker. Watch the
current holders' release descriptors; on wake, recheck the predecessor,
writer authority, and available placement. A body that reached stable
storage can still occupy a slot until its receipt is applied or the
attempt is discarded. Do not equate release with permission to recycle
the physical address. Refuse overflow without falling into synchronous
append. [MountedBodyAdmission.v](../../proofs/local-root/MountedBodyAdmission.v)
models admission and refusal; fairness and the media lifetime are separate.

At FUSE ingress, park a file barrier before taking any dirty range or
changing its ownership. The parked reply holds the exact handle and the
completion of the current dependency, not an engine lock or a host worker.
Revalidate the handle and writer authority and take append exclusion on
resume. A wake is neither proof of durable data nor permission to reuse a
stale descriptor. An interrupt can discard a parked reply without
canceling the original append. [MountedBarrierWait.v](../../proofs/local-root/MountedBarrierWait.v)
models this distinction and the Pool reply count across notifier changes,
not kernel dispatch or durable sync. Charge each parked reply once to
the shared Pool owner. Replacing the notifier neither returns nor takes
credit; replying, canceling or tearing down the mount returns it. This
bounds outstanding replies across mounts and tickets, not across the
node. Move the actual barrier's media phases out of the dispatcher rather
than just parking around them.

Raw replay may index a complete locator before it sees the corresponding
receipt. That location is physical evidence, not read authority. The
ordinary Pool compatibility fallback must not dereference it, and the
strict Pool read can refuse an indexed locator without opening its body.
Keep exact-location reads separate for authenticated recovery and
inspection. Even if the complete pair survives a cut, it does not select
a file version without the canonical filesystem root. The mounted
process cuts exercised both boundaries on the plain raw singleton.

[DetachedBodyReference.v](../../proofs/local-root/DetachedBodyReference.v)
checks the exact-reference predicate under an already selected authority.
It does not prove that the filesystem selects the right ready set, that
the media honors a barrier, or that retained roots allow range reuse.

Raw import can repair or append control records before the runtime opens its
canonical mapping. One way to keep those writes safe is to recover a protected
body region from the selected member geometry and exclude it from control
placement before writable open. That geometry says where body allocation is
allowed, not which bytes inside it are free. Keep body allocation disabled
until the canonical root's exact allocation state, including retained roots,
has been verified. New pointer publication must not require rewriting the raw
inventory. Measure space stranded by the split and how it can be resized; a
fixed private region is not a production allocation policy.

The reservation and on-disk reference must use a distinct allocation birth
for the addressed body. Do not spend or skip the raw append sequence to
reserve one: the current replay scanner needs the exact next sequence even
after writes complete out of order. An allocation birth must remain unique
at that address across owner turnover, including retries of unselected
writes. Obtain it from an existing durable high-water mechanism or reserve
an exact namespace for it before issuing I/O. Use the existing member epoch
when writing control records. In a selected nonzero append epoch, an
inventory-only frame carries epoch zero, so it cannot close a replay gap.
That discriminator does not exist in the initial epoch-zero append window;
do not place such frames where that replay can reach them.

Admission withholds body intervals and the bytes/rows needed to publish or
fail safely before it drops the owner. Every live allocator, trim, and
checkpoint consumer must exclude each held interval, not just intervals
already present in a selected map. On terminal completion make the exact
post-barrier proof available to the publisher, not a mutable file or an
unqualified offset. Release a failed, unpublished interval only after the
provider is terminal and selection is known not to reference it. After
takeover rebuild reusable space from selected and retained roots, never
from successful writes or the allocator state of the dead process. These
properties are not provided by the raw-member test and are required before
switching ordinary mounted writes.

### Select a rebake replacement through the current Pool root

Start with one bounded, immutable, receipt-backed object on an ordinary
local Pool. Keep the same protection policy and roster. This first move is
not device evacuation, an EC conversion, or a cache promotion. Choose an
object with one live mapping and use a fresh destination key and allocation.
Keep the logical bytes, holes, EOF, namespace identity, and application-visible
metadata unchanged. Refuse unresolved deduplication or other live sharing.
Retained roots may still reference the source and prevent its retirement.

1. Pin the source mapping, receipt, and physical births under the owner.
   Reserve room on each required member for the destination, publication,
   and reconciliation if the move fails. Do not count the source as free.
   Prepare the replacement from that verified source. Check the exact
   destination at its reserved range after the member barrier.
2. Recheck owner epoch, policy, roster, source mapping, and outstanding
   dirty data under the publisher. Require the exact attempt and destination
   evidence, not just an equal payload. For a signed filesystem replacement,
   authenticate the candidate under current Pool receipts and check the
   [validation budget](#bound-signed-rebake-validation-separately) before
   selection. For the first serial trial, refuse any intervening root.
   Do not publish staged in-memory bytes, a copied allocator image, or
   retirement decisions made by the worker.
3. Select the new mapping through the existing Pool root and receipt.
   Preserve retained roots and leave unrelated pending work with the
   foreground owner. If selection is uncertain, resolve it from recovery
   before retrying or releasing either allocation. Selection does not
   advance an application acknowledgement or grant permission to reuse the
   source. Retire that exact birth separately after all recovery and
   retained roots, live readers, and providers release it.

[RebakeSelection.v](../../proofs/local-root/RebakeSelection.v) models the
publication candidate, not the commit or media barriers. It rejects a
changed source or authority, dirty source, and readback for a different
attempt or destination. It assumes the readback follows a valid barrier
and the owner has checked funding and policy eligibility. Once the source
mapping has been replaced, the same attempt no longer applies. The model
also checks a narrower patch against the current root that preserves unrelated
changes. Use it only when the owner tracks every relevant dependency.

Keep publication-time validation of the staged typed root. The protected
batch's readback proves what survived its barrier. It is not a substitute
for reading the exact replacement under current authority before selection:
the Linux raw-singleton regression retains the staged receipt while damaging
its payload. Publication refuses before any append, and read-only reopen
recovers the predecessor. Do not remove that reread based on receipt equality
alone. This check does not reread or certify every staged dependency at
publication.

A second raw-singleton diagnostic kept that typed root intact and damaged
its required signed transaction manifest. The format-neutral Pool publisher
selected the root, and Pool reopen found it, but signed filesystem recovery
refused the damaged manifest. The Pool interface cannot replace filesystem
semantic validation.

On small hosts, keep one bounded move and do not add a worker to qualify
it. Reserve the peak while both representations exist. For streaming or
checkpoint bursts, a whole-root check can waste every staged copy even
when the source is unchanged. Before adding concurrency, test whether the
narrower patch avoids that recopy without making foreground sync drain
maintenance work. Compare at the same protection and free-space outcome:
count both copies, refused attempts, publication, and retirement through
actual reuse, as well as foreground tail latency. A move whose source is
still pinned has not reclaimed space.

#### Install the sealed successor before replying to the mounted caller

Use the supervised live Pool owner for the first serial trial. Target the
exact Pool UUID, mounted dataset ID, and committed source mapping and
receipt. Do not route the trial through defrag, scrub repair, or a CLI that
opens a second writable Pool. Start with one clean writable filesystem
carrier; refuse a second writable attachment rather than drain its dirty
state. Retained snapshots and admitted reads of the old birth still count
against retirement. Use the same caller and durability sequence for the
later worker comparison.

The signed singleton fixture now derives the new chunk from the selected
predecessor. It uses a separate read grant for the signed envelope, live
inode row, layout, and selected receipt pair. The layout edit replaces
one materialized row and preserves the sparse map and file attributes.
The [row model](../../proofs/local-root/RebakeExactSource.v) assumes exact
source authentication and an encoder that preserves decoded bytes. It
checks that the move preserves logical data and holes, not that Rust
implements the model or that a durable root was selected.

The loop fixture now reads and encodes the source off-owner with one
worker permit and the same read grant. Each pair holds its own raw pin.
The permit stays with the worker until collection. Before the first
staging I/O, the owner checks the original capture and every observed
birth under the borrow that seals the copy. A changed birth refuses even
if the new record contains the same bytes. This keeps 19 reads off the
owner. A foreground append can complete during the source read, but this
test does not qualify foreground tail latency.

The Pool now encodes the layout with the chunk placement's planned
receipt generation, then checks the exact placement during append and
verifies both objects after the batch barrier. The same combined Data
admission protects foreground and selected file grants. A barrier or
readback failure must not turn into an exact-key retry on that owner.
The staging seal remains separate from root selection.

On the loop fixture this cuts one serialized device barrier, one append,
and five reads for the chunk and layout. Receipt-generation extensions
or raw window transitions can add work; the count is not a universal
bound. For a cheap drive this avoids one synchronous wait on this path.
For concurrent checkpoints the remaining owner-held publication and
flat signed graph are still limits. Qualify those with matched foreground
tail and recovery tests rather than making the staging batch wider.

The signed fixture now prepares existing inode and signed-key slots before
Pool publication. An extra reference to the inode map refuses without I/O
or view withdrawal, rather than copying the map. This covers the trusted
single-file fixture, not a released move admission. For a live caller,
prepare the bounded install before the selector can change. Bind it to the old and new typed
filesystem roots and include the exact inode, content mapping, transaction
indexes, and detached read-view changes. Validate it under the owner before
selection. Close admission to the old view, without waiting for already
admitted readers. After the Runtime's final seal, install the prepared state
under the same mounted owner and resume admission from the new mapping. Do
not rescan the dataset, clear unrelated transactions, or do more device I/O
to install it. If the owner cannot establish a bounded install before
selection, refuse. If the install cannot finish after selection, fence the
mounted owner until reopen rather than serving through mismatched roots or
returning a clean refusal.

The [rebake read-view scope](rebake-read-view-scope.md) keeps unrelated
existing views only during a proved append-only stage. Close Pool-wide
detached admission before the Runtime selector call. Reopening admission
after a healthy install does not restore withdrawn views.

For the first trial, issue one mount-incarnation ticket for an explicit new
admission. Bind it to the captured source and consume it before staging.
Keep the current ticket and its result in one owner slot; never recycle a
ticket within the incarnation. Expire an unused ticket without writing, but
do not replace an in-flight ticket or release its credit on disconnect. A
retry of the same ticket queries its state without staging. An expired or
foreign ticket cannot start work. If the connection drops before the client
gets a ticket, the client cannot have submitted it to start staging.

Return success only after the seal and mounted install. After reconnect,
strictly read the selected Pool root and authenticate the signed filesystem
root. Given the exact typed predecessor and successor references, report
which is selected. If neither matches or the exact successor is unknown,
report an unknown outcome, not an unexecuted move. A cold observation does
not establish that the old owner completed the seal, installed the live
state, or sent a reply. Reopen or a lost reply never authorizes a fresh
destination or transaction for the old attempt. A new move requires fresh
admission. Do not add a durable job log to the first carrier.

#### Admit one optional move without waiting for the mount

Use the existing foreground-mount supervisor to offer work and collect
terminal results, not a FUSE callback or a second writable Pool. The first
candidate is one file and one chunk on the writable primary filesystem of
an online raw singleton. Keep the same protection policy and placement
epoch. Exclude another writable carrier on that Pool until its admission
and shutdown are covered. Admit a nomination, not encoded caller input:
resolve the inode, signed row, receipt and source mapping from the live
owner. Limit the first candidate to the fixture's inline manifest
(8 inodes, 32 rows), plain record path and unchanged bytes, holes and
access. Do not use the test ticket file as a runtime interface.

The FUSE demand flag and `try_borrow_mut` in `MountedIdleReclaim` are
useful separate checks. Sample demand before trying the owner and again
after borrowing it. If busy, dirty, unsupported, or shutting down, defer
without waiting or forcing a flush. A clear flag is not an idle kernel
queue and does not cover detached requests; even a successful try-lock
cannot keep a late foreground request from waiting behind a stage already
issued. Keep only the indivisible seal or select/install under that borrow.
Recheck quiescence, demand, capture and observed record births before each
owner-held step, not between selection and install. If the owner is busy
when a result arrives, defer consumption of it in the same slot. Do not
queue another attempt behind it. If the demand sample is busy when the
owner becomes available, discard the result before staging or publishing.

[`capture_filesystem_root_replacement`](../../crates/tidefs-pool-runtime/src/lib.rs)
now uses the exact raw selection identity retained at strict import or
after successful root publication. It checks the current selector and
indexed pair in memory, without reading or encoding the Pool root or
walking the catalog. A replaced pair does not become authority, even
when it holds identical root bytes. Before staging, the Pool rereads
all three selector slots and verifies the exact receipt, root frame, and
receipt-generation marker. No history search is allowed. Final selection
still repeats its own checks. If this path cannot bind a settled selection, it refuses rather
than using ordinary recovery. The signed fixture now carries the bounded,
authenticated predecessor rows and observed births from the worker. After
sealing the chunk and layout, the same worker signs the one-inode delta
without member I/O or an append reservation. The owner rechecks the
original capture and the exact source and first-seal records before
staging the signed result. The snapshot records retain their exact bytes
under new transaction keys. Vacancy checks and independent successor
validation still run. The ordinary manifest encoder is unchanged; larger
or paged manifests still need a separate design.

Use one reusable preparation lane, charged to the existing Pool and node
extra-worker limits. `WorkerBudget::try_reserve_optional` checks the total
Pool use against the reduced limit in the same atomic operation that
admits one worker. On Linux, every Pool tries only the prefix of the same
host roster, excluding its final slot. A host refusal returns the Pool
debit. This requires both limits to be configured and at least two;
ordinary admission can still use the full limits. The reserved capacity
may already be busy, and this policy does not reserve device bandwidth.
It also does not preserve a foreground batch that needs two slots. In
the [mounted one-slot test](../../validation/local-read-progress/README.md#one-free-slot-does-not-preserve-a-two-worker-read),
both reads finished inline with one slot free. If the measured foreground
envelope needs that two-worker path, withhold two slots from optional use
at the Pool and host. On a two-slot host that means no optional worker,
not an extra thread or an unmeasured inline latency allowance. A smaller
foreground batch is a separate candidate: it must do useful work at that
width and pass the same mounted latency and exact-read checks.
Do not spawn a new thread for each offer or run inline when refused.
Keep the permit for each issued wave until its terminal collection.
Within the wave, keep each raw pin and buffer until its I/O completes;
keep returned buffers charged to the job until consumed or discarded.
The signed Linux fixture now runs both waves on one thread, uses the
optional permit with a configured two-slot host roster, and polls without
waiting for a result. A ready validation result retains its slot and
permit if the owner is busy. The next collection checks demand with the
owner held and discards the result if demand is visible. Selection tries
the owner, quiescence, and read-view locks without waiting and resamples
demand before it withdraws the view. A successful install unlinks the
one displaced cache entry under the owner, but keeps its bytes charged
until disposal outside that borrow. A refusal leaves the entry and its
charge unchanged. This is not a mounted supervisor: the FUSE flag does
not see kernel-queued or detached work, and the issued seal and selection
still hold the owner through member I/O. Shutdown first closes admission,
then discards ready results and joins cancelled work outside the Pool
borrow.
Cancellation cannot release a submitted request, undo a write, or break
selection apart from install. If drain cannot be confirmed, keep the
carrier fenced and do not clean-close or reopen it.

[MountedRebakeAdmission.v](../../proofs/local-root/MountedRebakeAdmission.v)
checks the one-slot cancellation and collection rule, the fresh selection
checks, and the optional capacity bound. It assumes terminal completion
and atomic worker admission; it does not prove either on a live mount.

The signed fixture assigns credit once, at capture, and keeps the same
live Pool owner through selection. Source copy and successor validation
share metadata, content, and control credit. Both staging seals spend one
staging balance. Neither can borrow from the final-read or commit
reserve, and selection cannot take a new balance. A failed selection
cannot issue again on the same attempt. Reopen tests observe the selected
root; they do not carry the old attempt into the new owner.

Staging checks that the current reservation covers every new receipt
and that the framed batch fits the current append span, including room
for its tail. It defers a generation extension or span seal to ordinary
work and still protects foreground space claims. The staging grant pays
for the exact predecessor and reused inputs before issue. The settled
raw index checks vacancy without I/O or a history search. A fresh stage
also debits one coalesced append, one tail read, one data barrier, and
one complete prefix readback before the append. A retry of an exact
existing stage debits only its reads and data barrier. Neither path does
recovery work or retries a failed transfer. Staging may leave unselected
records allocated. Discarding an attempt does not refund issued
I/O or free those records. A stale capture, changed birth, short grant or
cancellation finishes the attempt without automatic renewal; an uncertain
write takes the recovery path, not fallback. A later nomination requires
fresh policy admission, and the old placement still needs separate
retirement evidence.

The [signed loop-device diagnostic](../../validation/performance/hosted-singleton/REBAKE-SEAL-TIMING.md)
found that the data barrier, not the predecessor reads, dominated the
traced member syscall time in both seals. Keep the live predecessor
checks on the serial path. Moving the barrier to a worker while holding
the same append exclusion would still make a conflicting foreground
writer wait. Try independent staging only with a range that recovery can
identify and exclude from ordinary append. Until then, prefer deferring
singleton moves over adding a second queue for the same cursor.
The [single-seal experiment](../../validation/performance/hosted-singleton/REBAKE-COMBINED-STAGE.md)
kept the same cursor and saved one staging barrier, but lengthened the
longest seal in every measured pair. Keep the two-seal fixture. Revisit
one seal only if recoverable independent placement or a measured admission
bound protects foreground latency; a larger batch on the same cursor
is not independent work.

**Is this good enough?** The first mount experiment should compare no
rebake, serial preparation and one admitted worker with the same signed
checks and acknowledgment floors. Use identical foreground load on a
fresh member and report throughput, run p95/p99, owner-hold time, backing
queue contention, and attempted, deferred and completed moves separately.
A run that completes no move cannot qualify background throughput. Hold
one actual source read and show foreground progress; dirty the filesystem
or commit a different inode before seal and show refusal. Keep the
existing error and owner-cut checks, exact live and retained receipts,
and cold recovery. Use the repository's matched OpenZFS gate before
shipping. In the earlier mounted singleton trial, the median of run p95
`fsync` was 73.30 ms with existing idle reclaim versus 6.71 ms on
OpenZFS; the new chunk/layout batch changes neither path. Do not use an idle flag or fewer
staging syscalls to bridge that gap. On inexpensive drives, bound issued
work per backing queue before trying to overlap it; on wide checkpoint
runs, shorten the authoritative metadata delta before admitting more
moves. A skipped job protects foreground work but is not a solution to
starvation. Measure that separately before scaling beyond one owner.

#### Fence the mounted carrier, not just the Pool owner

Closing read admission under the owner prevents new reads of its old
mapping. It cannot intercept a kernel page-cache hit or a load through an
existing mapping. Allow cached pages to remain during a successful move
only because the first move preserves file bytes, holes, length, identity,
and access. Do not use this exception for a move that changes any of them.
A cache hit is not a reply to the rebake or proof that the mount installed
the successor.

If the live install fails after selection, mark the carrier unsafe before
releasing the owner. Stop new daemon admissions, including read-view
acquisition, and ask the supervisor to stop serving the exact FUSE session.
Let it do so outside the Pool borrow. Do not treat this as normal export:
that path can encounter busy descriptors or run a clean close against the
filesystem state that failed to install. Do not use a pathname alone to
identify the carrier to stop. If termination cannot be confirmed, keep
the carrier fenced; do not report recovery or start serving on it again.

Stopping the session is not a claim that the client lost access to pages
it already touched. It is also not terminal evidence for outstanding raw
reads or provider writes. Keep their original custody until they complete
or recovery establishes it is safe to proceed. Reopen with a fresh owner
only after the old session has stopped, outstanding member I/O is resolved,
and strict recovery has verified the selected signed root. Do not allow
daemon notification or lazy unmount alone to substitute for those checks.

In the private Linux FUSE fixture, a warmed 4 KiB buffered read and
read-only mapping still returned the exact bytes after the live install
failed, while fresh direct I/O returned `EIO`. The test then killed the
owner. The same buffered read returned `EIO` and an access to the
inherited mapping in a child raised `SIGBUS`, both before and after lazy
detach. Fresh read-only import recovered the exact successor and retained
snapshot. A process kill in this fixture is not a production shutdown
mechanism or a general guarantee about resident mappings.

Two follow-up runs used a retained Linux FUSE connection abort handle. The
test controller opened it while it could still verify the original mount,
then covered that mountpoint with an unrelated tmpfs. After the install
failed, aborting through the retained handle returned `ECONNABORTED` to a
pending direct FUSE read without disturbing the tmpfs. The daemon was
still alive, the member request was still held before its read syscall,
and the warmed buffered descriptor and mapping still returned exact
bytes. The test released the member request separately, stopped the
owner, and reopened the exact signed successor and retained snapshot.

For a Linux implementation, bind any abort handle during carrier startup,
not by resolving the mountpoint after failure. The supervisor must retain
the bound handle for that mount incarnation. If it cannot bind one with
its existing privileges, leave rebake disabled on that carrier. After an
abort, still wait for the session and member I/O to finish. Do not let the
ordinary session destructor unmount by pathname if that pathname now
names another mount; separate joining a stopped session from ordinary
unmount and clean close. The fixture did not implement that supervisor
lifecycle or test a write already submitted to the kernel.

A private Linux libfuse3 follow-up exercised the supervisor's join. The
controller still supplied the abort and covered the old mountpoint with
tmpfs. While the member read was held, the supervisor left the original
session in its inventory. Once the thread finished, it took and joined
that exact session outside the inventory lock, without unmounting by path,
performing a clean filesystem close, or exporting the Pool labels. The
tmpfs and member bytes were unchanged. The controller removed the stopped
mount separately before verifying the signed successor on reopen. A join
only collects that session: any independent provider operations still need
their own terminal evidence, and removing the stopped mount must not touch
a new mount at the same path.

**Is this good enough?** Keep the normal path free of a cache scan,
broadcast invalidation, or global lock. A failure is rare and may take the
affected carrier offline; healthy independent Pools must not wait on its
drain. Qualify the actual supervisor stop with warm buffered and mapped
reads, a held member request, and a replaced mount identity before enabling
it. Do not infer cheap-hardware or clustered performance from this test.

[MountedRebakeInstall.v](../../proofs/local-root/MountedRebakeInstall.v)
checks that the seal alone cannot acknowledge the move, install failure
fences daemon admission, and recovery observes selection without retrying
a write. It treats kernel-cache access independently from the owner fence
and requires a stopped carrier and resolved I/O before a verified reopen.
It assumes exact bindings and does not model filesystem cache code or media.

**Is this good enough?** A prebuilt delta keeps a small host from copying
the whole inode index or adding a journal flush for every move. Refuse an
install that would clone an unbounded shared map. At checkpoint scale,
measure owner hold time and foreground p95, and count deferred attempts;
one move per owner is a starting bound, not a throughput target. Before
enabling this path, test a real supervised mount with cuts before selection,
after selection before install, and after install before the reply. Verify
exact receipts, live and snapshot bytes, admitted-reader custody, and no
second append on a duplicate query. Compare with matched OpenZFS or Ceph
guarantees as described above; this boundary has no mounted performance
result.

#### Bound signed rebake validation separately

The protected batch caps **newly staged writes** at 32 objects and 2 MiB.
It does not charge old inode, directory, and extent-map bodies that the
signed successor still references against those limits. The current encoder
writes the new manifest, including inherited rows, but those rows name
bodies that need not be written again. A small staged batch is therefore
not permission to reload the entire successor under the Pool owner.

On the Linux raw singleton, five staged objects (2,802 bytes) produced a
signed successor with 43 inherited metadata bodies and a lower bound of
48 reads for a complete metadata reload. The diagnostic stopped before
selection and reopened the predecessor. These counts come from the
persisted, authenticated manifest, not from a production read limiter.
Reuse required the attached owner's committed write indexes; the cold
reload in this fixture did not reconstruct them. Refuse an optional move
that depends on missing reuse evidence rather than rewriting the entire
namespace or inferring the indexes from an unverified lookup.

The current semantic loader also reads unchanged file data. In two Linux
raw-singleton runs, changing one byte in an inherited chunk of an unrelated
file made the loader refuse the staged successor, even though its typed
root and the chunk's placement receipt were unchanged. The chunk's stored
body was 131,116 bytes, outside the staging batch. Restoring it made the
same loader pass. This isolates a required body, not the total cost of
validation or an argument for skipping its check.

For the first serial trial, admit a *complete* semantic reload only if
the whole operation fits its validation grant. Keep 32 object reads and
2 MiB of payload as starting ceilings for metadata: typed roots, including
the publisher's reread, superblocks, manifest pages, and inherited bodies.
Reserve separate read and byte ceilings for content layouts, chunks, and
any canonical body that a redirect would read. Refuse paths the trial
cannot admit before issue. Do not let either class spend the other's
credit. Bound scratch and decoded entries before allocating or walking
from a declared length. Track receipt and frame I/O separately: payload
ceilings alone do not bound transport wait. On refusal, keep the
predecessor selected and account for staged allocations until retirement.
Do not retry under the owner or make foreground sync wait for a
maintenance grant. In the serial trial, keep signed validation and
selection in the same owner decision. A detached trial must revalidate
its preparation as described below.

Put the payload admission check inside the strict Pool read, after its
first current-receipt observation and before body allocation or I/O. The
filesystem supplies the remaining operation budget, not an authority token.
`placement_receipt_for_key` is a best-available receipt lookup, not this
observation. Checking its length, then issuing an independent strict get,
would not bind the charged length to the record the get actually reads.
Charging the returned bytes would be too late.

The existing exact-record planner can read a staged typed root when the
stager supplies its digest and encoded length. The same planner refused a
retained chunk's 131,072-byte decoded length in the signed rebake fixture;
with the 131,116-byte encoded length it read the exact body. The fixture
obtained that length from an ordinary read, which cannot be the admission
step. A manifest entry provides a key, role, and checksum, not a length.
Keep the existing known-length read API for its callers. For signed rebake,
derive the encoded object length from the strict receipt inside the Pool
and check it against the same indexed record before issuing the read.
Do not add lengths to the signed format just to satisfy the planner.

For the trial, use only a complete, online raw singleton with a plain
record and one receipt slot. Use the same receipt and indexed record for
admission and the read. Check the receipt's exact target against the member
and bind the I/O to the indexed record's location and birth. Require that
the body precedes the receipt and that its indexed stored length matches
the receipt's logical length. Bound the receipt record before reading it;
charge its bytes and framing separately. At the raw reader, check the header
against the admitted record and size before reading the body. The existing
reader can combine the header and body for a small record; that path also
checks the compression tag only after reading the stored body. Do not use
it where the trial must refuse a bad header or transform before body I/O.
Refuse unsupported transforms, newer unreceipted bodies, or any case
requiring a history search. The ordinary strict reader can attempt
recovery in those cases; the optional bounded
path must not fall through to it. Do not expose a bare length as a permit
or add a second receipt lookup just to find it.

A test-only split reader on a staged signed root refused a 191-byte body
allowance after one receipt read. With enough allowance but damaged header
magic, it read the 96-byte header and no body. The restored control read
the 192-byte body once, rechecked the receipt, and consumed the allowance.
The next request still read a receipt before refusing. These are member
syscall observations, not a total-work bound or a power-cut result.

Keep the remaining counts and bytes in a single attempt budget shared by
the metadata reader, content reader, and publisher. Debit one read and its
admitted logical length immediately before submitting each body, including
repeated reads and zero-length bodies. Verify the exact payload and
re-observe the current receipt before returning bytes. Charge
receipt and header I/O separately, including that final observation. Refuse
an exhausted body-read count before probing the receipt. Before the first
member read, reserve control credit for the initial receipt, record framing,
and final receipt check. Quote submissions and requested bytes, not bytes
returned. If the read path cannot bound retries or split submissions within
that quote, refuse it; do not fall through to ordinary recovery.

A refusal before body submission does not spend body credit. For the
first serial trial, charge the full control reservation when the probe is
admitted, even if an early refusal leaves part of it unused. This avoids
recycling credit through a stream of failed probes. A short read, stale
receipt, failed check, cancellation, or discarded result does not refund
issued work. An optional retry requires a fresh maintenance grant after
the previous attempt drains; do not borrow foreground or recovery credit.

[RebakeControlCredit.v](../../proofs/local-root/RebakeControlCredit.v)
checks that the reservation covers each control phase, that the admitted
trace fits both control limits, and that failed probes cannot make the
admitted count unbounded. It assumes correct upper bounds for the chosen
read path; it does not derive syscall costs or bound wall-clock latency.
Use the indexed framed sizes to keep the quote tight: charging the maximum
receipt size on every probe would reject small moves unnecessarily. Keep
the quote and counters local to an attempt, not in a global admission lock.

The plain raw-singleton diagnostic made one positioned request for each
receipt, one for the body header, and one for the body and its trailing
frame. For a receipt frame of `R` bytes, reserve three control submissions
and `2R + header + footer + integrity trailer` control bytes before the
first request. Charge the receipt-derived body length separately. The
body and its trailing frame share one syscall, so count that submission
in the body class and its trailer bytes in the control class. Use exact
indexed sizes and checked arithmetic, and refuse a different frame
layout rather than falling back to an unbounded reader.

In the signed-root fixture, the split was 1,210 control bytes and 192
body bytes across four requests. Exhausted body count or insufficient
control bytes issued no member read. An injected interrupted or short
initial receipt read issued one request, did not retry, and kept its
control charge. This established the request envelope for one test-only
reader, not for the whole signed loader, kernel work, or elapsed latency.
Keep the existing recovery reader's behavior; use the bounded operation
only in an optional validation attempt that can refuse.

An issued-work debit is not a buffer lease. The provider holds its slot,
buffer and exact member reference until terminal release and result
collection, as in the [host executor custody rules](local-fuse-concurrency.md#host-executor-completion-custody).
Returning those resources does not return the attempt's read allowance.
The serial trial needs remaining counters in the owner, not a per-read
history or a new worker. If a wider candidate uses parallel preparation,
divide the allowance into bounded non-overlapping shares at admission. Do
not let workers each spend a copy of the remaining budget.

For a real candidate, trace member offsets: zero body reads on refusal,
no unbounded retry after a stale observation, and exact signed recovery
for the control. If a candidate submits asynchronously, hold and cancel
the last admitted read. An attempted extra read must remain over budget,
and the held buffer must stay unavailable until terminal release and
collection. Returning the buffer must not make the extra read admissible.

The Linux raw-singleton control illustrates why: an ordinary strict read
fetched the newer unreceipted 256 KiB body before returning the selected
4 KiB predecessor. The existing exact-record planner declined after receipt
I/O and touched neither payload. Keep both behaviors in their respective
paths; the planner result does not qualify the signed rebake validator.
This design adds no standalone Pool method without
a bounded publication caller. On a small host, reuse the current strict
observations rather than adding a separate receipt probe. At checkpoint
scale, keep this admission local to the Pool and defer work that needs a
broader scan. Measure foreground sync wait and total validation I/O at the
same recoverability floor; a fast early rejection is not a successful move.

[StrictReceiptObservation.v](../../proofs/local-root/StrictReceiptObservation.v)
checks the body issue decision and the fresh completion check separately.
It assumes that the Pool can bind the issued operation to the admitted
record and lengths; it does not check framing, allocation, or kernel I/O.

Do not adopt a filesystem-wide reload for larger Pools. The ordinary
filesystem publisher already matches a reused manifest entry by exact
role, key, and checksum under an authenticated predecessor. For a future
larger rebake, prepare a bounded dependency delta from that selected
predecessor outside the owner. Reverify changed metadata and destination
placements; inherit only unchanged edges whose exact receipt and birth
still belong to that predecessor. A manifest row match alone is not a
fresh payload read or evidence of current placement. Without bounded,
current evidence for the entire delta, defer the optional move; do not
fall back to an owner-held full scan. Scrub and recovery still check
retained state. Do not add a shared cross-Pool validation lock.

**Recheck prepared semantic evidence at the Pool owner.**

Split semantic preparation from permission to publish. The filesystem owns
the signed transaction and its bounded live install. The Pool owns exact
receipt reads and the current physical identities. Pool Runtime decides
the canonical root; the Pool writes and verifies the selector. A worker
returns a candidate to the original owner;
it never gets a mutable Pool, a writable range, or permission to select.
Keep the evidence private to that attempt. Do not promote the reclaim
evidence cache or a successful publication of an unrelated transaction to
proof that this signed successor is valid.

1. **Capture.** Bind the one-use mounted ticket to the import incarnation,
   Pool root and receipt, dataset, selected signed predecessor, source
   mapping and receipt, and policy and topology. Before releasing the
   owner, admit a bounded immutable view, the read grants described above,
   and a terminal completion slot. Do not claim a canonical append offset
   at this point. Let ordinary foreground appends proceed; a change to the
   captured root makes this first candidate stale. Admit only one attempt
   at a time. If foreground commits keep displacing it, wait for a
   maintenance window rather than recopying on each miss or excluding
   foreground writers.
2. **Prepare.** After the dependencies and candidate root have passed the
   staging barrier, use Pool-issued exact reads to verify the typed root,
   authenticated manifest and required edges. Build an ordered, exhaustive
   list of the objects the accepted validation plan actually checked.
   Record the dataset and keyspace, role, key, signed checksum or digest,
   and both payload and receipt identities for each checked dependency.
   Compare identities from the same observation that authorized the read,
   not a second lookup after it. Use the existing raw member lease and
   strict receipt checks; a lease does not verify bytes. Refuse an
   unsupported dependency, mismatched edge, or missing result. Do not
   accept a shorter list just because the resulting root authenticates.
   The signed validator, not a worker-supplied list, defines when traversal
   is complete. Keep duplicate logical edges distinct unless the validator
   proves they require exactly the same observation.
   Limit evidence storage to one fixed-size row per charged body read,
   including layout and manifest reads. Cap the decoded state and live
   install separately; they can be larger than their source records.
   Consume grants across all worker batches; a returned buffer does not
   replenish them. An expired or canceled completion cannot advance this
   attempt or release resources before terminal collection.
3. **Revalidate.** Reacquire the original owner and consume the completion
   only for the matching in-flight ticket. Check the original capture,
   current mounted quiescence, the bounded install delta, and every checked
   dependency's exact current identity. The singleton's
   `RawReceiptIdentity` compares both record births and locations as well
   as member and topology. A deleted, changed, or relocated record is a
   miss even if it has equal bytes; defer before selector I/O. Check only
   the bounded evidence list under the owner, not the entire manifest or a
   root-wide epoch alone. The existing `raw_receipt_identity` can scan pending
   deletions per key. Do not call it in a loop on an unbounded deletion map.
   For the singleton trial, defer on any pending deletion before checking
   the pairs; do not make a new deletion index just for rebake. After this
   check, keep custody through the ordered handoff. No checkpoint, repair,
   or deletion may replace a checked slot before selection. If that cannot
   be enforced, do not release the owner for publication. Park the read
   plan without a pin while it waits for an executor. On dispatch, resume
   only against the same physical generation or defer. Hold the pin
   through terminal I/O and collection, but not across a blocked write.
4. **Select and install.** Preserve the final typed-root reread and
   canonical predecessor check. Charge their existing mandatory work to
   the designated validation and commit grants respectively; the ordinary
   serial publisher is not the bounded executor. Under the Pool owner,
   quote the current append frontier and reserve publication separately.
   A matching raw identity proves unchanged selection, not fresh media;
   it cannot replace the typed-root reread or the signed loader's coverage.
   Keep the final evidence check and publication in the same owner decision.
   After the final seal, install the prepared mount delta and only then
   reply. After a modifying submission, keep its custody until terminal
   completion and use the existing uncertainty fence if its outcome is
   unknown. Do not return a no-I/O refusal after issue.

Start with complete validation for candidates that fit the existing caps.
Do not treat a role/key/checksum match as an exemption for an inherited
edge. A later delta validator must prove that unchanged branches belong to
an already verified exact predecessor and that the bounded changed and
inherited evidence covers every successor edge it relies on. If a checked
slot can become unreadable without changing its in-memory identity, an
identity comparison will not detect that damage. Preserve strict recovery
and scrub. Test damage to an inherited dependency before its charged read,
and damage to the typed root after validation but before its required
reread. Also test damage to a checked dependency after its read: if the
identity still matches, the handoff does not detect it and strict cold
recovery must refuse it. A deployment that requires detecting that damage
before selection must keep the corresponding fresh reads in its final
validation grant, or leave this lane disabled. Do not claim a fresh
whole-graph media scrub at selection.

A private Linux trial (`tidefs/tidefs@98c35b737`) exercised this handoff
through the current serial publisher on a file-backed member and a loop
device. The validator checked 11 payload and receipt pairs, including
an inherited chunk outside the staging batch. The exact grant charged
9 metadata reads (1,614 payload bytes), 3 content reads (262,364 payload
bytes), and 36 control reads (14,520 bytes), including the reserved
typed-root reread. One fewer content byte refused validation. Reissuing
the inherited chunk's receipt with identical bytes changed its physical
identity. The original evidence then refused selection without another
append; fresh evidence selected the successor, and read-only reopen
verified the file and retained snapshot. The serial publisher kept its
ordinary selector and final seal. Those operations are outside the
validation grant.

This trial ran under the owner, accepted only inline manifests and plain
singleton records, and refused content redirects. It did not qualify a
detached worker, a public evidence interface, or a mounted service. Rocq
checked `RebakeSemanticEvidence`, `RebakeValidationWaves`, and
`StrictReceiptObservation`; the tests exercise the actual member reads
and selector. No production path changed.

#### Reuse payload work, not a stale publication attempt

Verify immutable source and destination bytes before assigning the
successor's transaction keys. Keep only the bounded evidence for that
work: the import and dataset, exact selected typed source root and file
mapping, policy and topology, and exact receipt and payload identities
for each checked record. The destination also needs custody that keeps
it reachable to the worker while it is not selected. A key, checksum,
or logical receipt alone cannot establish that custody or prove fresh
media. Use one admitted job and keep the evidence in memory; do not
persist a second recovery authority or hold a whole Pool frontier to
keep the evidence valid.

A publication for another dataset can leave all that evidence current
but still change the selected Pool root. The old capture cannot select.
Check the source and the bounded placement evidence under the same
import before taking a fresh capture. If they still match, a new attempt
can reuse the payload work. Derive and sign new transaction metadata
under the fresh capture and keep the existing semantic checks, staged
root reread, and canonical predecessor check. Do not copy the signature,
transaction keys, or whole-graph completion from the old attempt. If the
source mapping or a physical slot changed, do not reuse its evidence.
Repricing the append does not repair either mismatch. The current Pool
API checks the capture and typed object but does not check filesystem
transaction semantics. The filesystem caller must bind the new signed
result to the new attempt before calling it.

For the first signed caller, permit at most one renewal when a stale
capture refuses cleanly before the canonical append. Use the existing
exact transaction stager. If the abandoned attempt occupies those
keys, choose the next legal identity under the fresh capture; do not
overwrite the old transaction or let the encoder skip ahead. Debit
both attempts against the original job grant, including abandoned
metadata and the new validation. The filesystem signature authenticates
the new transaction, not the Pool capture. Bind the signed result to
the capture in the attempt, and leave selection to the Pool. If the
outcome of a publication is uncertain, recover rather than renew.

A Linux raw-member fixture tested renewal with the existing signed
encoder, filesystem validator, and Pool publisher. A sibling commit
made the first capture stale. The fixture signed and validated a new
transaction without replacing the staged content, then recovered the
new filesystem, the prior snapshot, and the sibling root on cold open.
It ran the serial validator for each attempt; it does not qualify
detached execution, a cumulative retry grant, or online installation.

#### Keep one grant across renewal

Keep the remaining read and staging credit on the job, not the attempt.
Charge validation reads and append work from the first attempt even
when its capture goes stale. A renewal can change the transaction and
the placement quote; it cannot replenish the grant. Separately, count
abandoned staged records as occupied until the Pool verifies retirement
and exposes the space for reuse. Check the job grant and the Pool's live
append quote separately, without borrowing protected Data credit.

Take a renewal only when the owner establishes a clean stale-capture
refusal before the final typed-root read and canonical append. The
publisher's `false` result alone is not that evidence: it can also mean
that the replacement no longer has the expected receipt. Keep the
unspent final-read credit separate from both validations. A new
attempt must bind a new read to its exact root and receipt within that
credit; it cannot reuse the old read ticket or evidence. If the read
was issued or its disposition is unknown, do not renew in this lane.

Two traces of the signed serial fixture on Linux loop members put the
refusal boundary at the member. The stale capture returned `false`
without a member call. A current capture with the wrong staged receipt
also returned `false`, but only after reading the 416-byte root frame
between two reads of its 493-byte receipt frame. A damaged root under
the current capture issued the same three reads and returned a Store
error. None of the three refusal cases wrote or synced the member.
The exact receipt selected and reopened the successor, preserving the
prior snapshot. Its publication alone issued 23 reads (7,388 bytes),
four writes, and five syncs in each trace. These counts describe the
observed fixture, not a quote or a bound on the ordinary publisher.

A bounded caller must carry the reason and the issue state from the
same owner decision. Only a proven stale capture before issue can
transfer unused final-read credit to a new attempt. Charge an issued
read even if it finds damage or a receipt mismatch. Neither refusal
selects a successor. If a canonical write may have started, recover
the selection before attempting another write. Don't re-probe to
classify a `false` result. The stale check
stays local to the Pool: it saves needless reads on a small host and
doesn't queue work on a contended member at checkpoint scale. The
successful path still needs its own bounded I/O plan.

[RebakeRenewalBudget.v](../../proofs/local-root/RebakeRenewalBudget.v)
checks that two validation attempts and the final read fit one grant
and excludes renewal after an uncertain result or an issued final read.
The model assumes exact issue costs and the supplied disposition.

A separate Linux raw-member trial used the strict bounded reader for
both serial attempts. The combined content body charge was 524,728
bytes, and the two metadata staging batches were quoted at 9,254
framed object and receipt bytes. Those are not total member I/O:
initial immutable staging, authority reads and the canonical commit
remain separate. A staging quote short by one byte stopped before the
second batch. A content grant short by one byte stopped after that
batch, before the final content body. Neither refused attempt ran the
final root read or selected; the exact fit ran the final read once and
reopened the successor. This avoids an unbounded retry on a cheap
host, but repeating full validation still spends device time and does
not establish scalable performance under foreground contention.

The current flat signed manifest still authenticates the complete
ordered bytes. This approach can save content reads or a copy after a
miss, but does not make signing or authenticating that manifest
proportional to the change. Keep the small trial within its existing
caps. Do not scan the whole graph in the owner, enlarge the grant on a
retry, or disable foreground commits to make progress. When the evidence
or its custody no longer fits, defer and release it after terminal
collection. Persistent large-graph savings need a separately checked
authenticated index or another representation with an explicit migration.
[RebakePayloadReuse.v](../../proofs/local-root/RebakePayloadReuse.v)
checks that the evidence and publication capture differ, and that fresh
capture still requires signed transaction evidence and a final read.

**Is this good enough?** This can avoid repeating an admitted copy on a
cheap host after an unrelated commit. It also avoids making independent
datasets wait for that copy. Neither the existing flat manifest nor a
global retry loop is suitable for wide checkpoint workloads. Abandon a
repeatedly stale job rather than accumulate staged roots, and measure
abandoned staging and foreground latency against the matched gates.

**Discover complete validation in bounded waves.** The signed manifest
enumerates metadata, content layouts, and materialized chunks. It does not
encode each body's length, and a dedup redirect can name another body. Reuse
the existing decoders, namespace and content checks, and final comparison
against the authenticated manifest. Change how they get verified bytes,
not what they accept.

1. **Typed root.** Read and authenticate the staged root before trusting
   its counts. Withhold credit for the final typed-root reread before
   dispatch. Bind that quote to the staged receipt and its exact frames.
   At handoff, defer if the observation changed or the quote no longer fits.
2. **Manifest.** Read the superblock and manifest record. For a paged
   manifest, derive the logical length from the authenticated root: the
   current format uses `36 + 44 × entry_count` bytes. Check arithmetic,
   the decoded-entry cap, and assembly scratch before reading the marker.
   Charge the marker, pages, and superblock to metadata. Check the
   marker's reference count before materializing its directory, then
   check that the directory matches the signed length and format. The
   marker derives page names from the dataset, transaction and page
   index. It can name exact pages reused from older transactions; don't
   reject them solely because their transaction differs from the root.
   Read them through the same grant and authenticate the complete logical
   bytes in directory order before issuing any dependency named by a row.
   A valid page receipt, even for the right length and name, is not that
   authentication.
3. **Metadata.** Use the authenticated rows to check the minimum remaining
   read count by class before issuing bodies. Do not count the superblock
   again for its manifest row. Read the inode, directory, page, snapshot
   catalog, and extent-map rows in bounded batches. Materialize from these
   verified bytes only: a missing row must not trigger a raw-primary or
   historical lookup. This checks catalog rows, not retained snapshot trees.
4. **Content.** Follow the loaded file inodes to their content layouts, then
   each non-hole chunk. Check the expected key, role, and checksum against
   the signed rows. Bind the encoded bytes to the current receipt; for
   chunks also check the layout's receipt generation and decoded length.
   Holes issue no reads. The first detached trial refuses a dedup redirect
   before reading its target. A later trial may
   follow it only through the same content grant, checking the target's own
   receipt and fingerprint. The redirect's checksum is not the target's.
   Return an install delta only after the existing ordered comparison
   accounts for every signed row.

Reuse `validate_pool_transaction_metadata_entry_with` and the content
callback in `validate_transaction_manifest_matches_loaded_state_with_content`.
Route the manifest marker and pages through the same bounded reader. Give
materialization candidate bytes without a Store fallback. Do not use the
borrowed cold-import probe: it holds the owner and permits an ordinary read
on failure. Do not change the ordinary import or recovery contract.

Keep one non-replenishing issue ledger. The owner withholds final-root
credit and gives workers only what remains. Start with one incremental
maintenance job per Pool, not a worker pool inside each traversal. Each
wave draws from the remaining metadata, content, and control credit.
Release the physical read pin at terminal collection of each wave. A
changed generation on dispatch defers the attempt; it cannot switch to
a new source. The Pool checks control credit before the first receipt read,
then derives the body charge from that receipt and indexed record. Reserve
disjoint shares if rows run concurrently. Never refund issued work on
error or collection. Do not borrow the final-root credit for a dependency.
Release raw buffers when no remaining check needs them. Bound scratch
and decoded state separately. Recheck the returned physical pairs at
handoff without rereading the graph under the owner.

For the carrier trial, compare charged reads with actual member requests,
including both typed-root observations. Use a fitting signed successor and
the same successor with one less content byte, one less control submission,
and one less metadata read. Verify that a short metadata grant cannot spend
the reserved final read. Test an oversized manifest marker and a refused
redirect. No refusal may issue an unadmitted body or enter the selector.
The fitting control must reopen the exact successor and retain prior bytes.

[RebakeValidationWaves.v](../../proofs/local-root/RebakeValidationWaves.v)
checks that cumulative waves and the final-read reserve stay within the
original grant. It assumes exact per-issue costs; it does not derive
coverage, frame sizes, or device latency.

[RebakePagedAdmission.v](../../proofs/local-root/RebakePagedAdmission.v)
checks the logical length, admission arithmetic and final-read reserve.
The private detached trial's 32-row limit leaves at most 1,444 logical
bytes, well below the 512 KiB inline limit. Keep that trial inline.
A separate paged lane would need its own assembly, decoded-state and
member I/O limits. Its read count scales with the whole graph, not the
change. For large graphs, solve that cost with authenticated reuse
instead of a larger owner turn or skipping inherited pages.

#### Refuse an underfunded signed graph before reading dependencies

The inline validator counts required metadata and content reads after
authenticating the manifest. The superblock was already read. Every
other signed row requires one body read and at least two receipt reads.
If the remaining grant cannot cover those counts, stop before fetching
any dependency. This is a lower bound, not a quote: the reader still
charges the exact framed cost before issuing each pair. The final typed
root reserve is separate from all three counters.

In two Linux loop runs, the grant was short by one content read.
The worker issued nine member reads totaling
4,382 bytes for the root, superblock, and manifest, with no writes or
barriers during validation. No content credit was spent. Reopen verified
the predecessor and retained snapshot. A funded control selected and
reopened the successor; its validation window also included a foreground
append, so its I/O count is not a matched performance baseline. Ten
focused signed-rebake tests passed; the injected barrier case was not run.
This verifies the inline refusal and funded control, not paged traversal,
mounted scheduling, or a release performance claim.

| Artifact | Revision or SHA-256 |
| --- | --- |
| Loop test source | `tidefs/tidefs@cee442fb7` |
| Optimized test binary | `32d0ac9df5bdd31a6ac6dc4b59fb3c55ba5ebc956fd0ad6c1ecf853aa070f23f` |
| Linux test log | `22bbc092a25e837b161285f645d029a2ab331aaa828635610c78687d1aab9877` |
| Member traces | `5f9f96f634fef61ce78486a5a7231baad720008de2032b2b68b31e04e57df581` |

**Is this good enough?** For a cheap device, reuse exact read results for
semantic decode rather than issue a second body read solely to recompute
the same check. Use a short synchronous preparation when it fits the
owner hold budget; use the existing bounded executor when it does not, not
a new thread pool. On a wide system, partition grants and completion slots
per Pool. Check at most one pair of indexed slots per evidence row; do not
walk the namespace under the owner. Never make foreground `fsync` wait
for preparation or fund it from protected headroom. Avoid a sizing scan
and a second semantic pass on every candidate. A large flat manifest can
still exceed the attempt budget. Do not solve that with a wider owner
hold: scale by proving bounded authenticated reuse. The real-carrier gate
must distinguish a clean commit, a stale root, same-root physical
displacement, missing coverage, and pre-read damage. Check exact cold
recovery or no selector change as appropriate.
Measure owner hold, foreground p95, and all charged validation and
discarded staging through actual reuse before claiming parity. If the
candidate cannot meet those limits, disable the optional lane, not the
ordinary publisher or strict recovery.

[RebakeSemanticEvidence.v](../../proofs/local-root/RebakeSemanticEvidence.v)
checks that the handoff requires current capture, complete exact dependency
evidence, and the final typed-root reread. It does not derive evidence
from disk or implement the worker or publisher.

A private Linux fixture obtained the exact paired identities without a
second index lookup or another body read. A plan verified its original
receipt copy even after a byte-identical receipt acquired a new slot; the
owner's live identity comparison rejected the old pair. When the fixture
instead damaged the selected receipt in place before execution, its live
identity still matched and the worker's exact receipt reread refused it.
Keep these two checks separate. This fixture used the Pool member reader,
not the signed filesystem validator or canonical publisher.

A separate private Linux FUSE fixture carried one exact destination pair
through the signed mounted path. After the serial loader verified the
successor, the fixture rewrote only the staged destination's receipt slot.
The mounted owner rejected the old pair before calling the canonical
publisher. Starting the write count after the injection, the repeated
guarded handoff wrote zero sectors; disabling only the pair comparison
let the same injection proceed to selection and write 32 sectors. Fresh
read-only opens found the predecessor and successor respectively, with
identical file bytes and the original snapshot in both. The trial does
not replace the serial loader, move it off-owner, or establish complete
dependency coverage for a detached result.

**Existing validation and commit evidence.**

[PreparedMetadata.v](../../proofs/local-root/PreparedMetadata.v) separates
staging coverage from validation admission and checks that every issued read
fits the cumulative count and byte limits, even when its result is refused.
The model assumes exact issue costs; it does not prove framing, provider
release, I/O latency, or selective validation on the carrier.

A Linux singleton diagnostic ran the existing signed loader and the
publisher's typed-root reread under one ledger. The loader used eight
metadata reads (1,422 body bytes) and three content reads (262,364 body
bytes). One byte less content credit stopped validation. A grant that fit
validation exactly but left no metadata read for the final typed-root
check stopped publication. Neither refusal changed the selected root or
append frontiers. With one additional metadata read and 192 body bytes,
the signed successor selected and reopened. Both typed-root observations
were charged. The diagnostic covered the validation reads, not the
canonical Pool commit's own authority checks, append, and barriers.

For a production candidate, make the shared ledger an explicit argument at
the signed validation and typed-root verification boundaries. Do not copy
the diagnostic's thread-local hook or reset the budget between those steps.
Keep the canonical predecessor check and existing publication fence.

A later private Linux FUSE trial passed the grant explicitly. It reused
the signed comparison with bounded candidate bytes, checked the exact
payload and receipt slots, and spent the final-root reserve only inside
the publisher's typed-root check. The inline successor fit 9 metadata
bodies (1,624 bytes), 3 content bodies (262,364 bytes), and 36 control
requests (14,520 bytes). `strace` saw 44 positioned reads in preparation
and four in the final check. With one less content byte, the last chunk
issued only its first receipt read. With one fewer metadata read or
control request, the next object's receipt was not read. All refusals
left the staged member image unchanged and recovered the predecessor
after a process cut; the exact fit reopened the signed successor. These
are userspace request counts, not physical I/O or a bound on owner hold.
The trial held the owner, refused paged manifests and redirects, and did
not exercise those refusals or change the release reader or publisher.

A subsequent private FUSE trial captured a read-only raw source under the
owner and ran the same bounded signed walk on one worker admitted by the
existing worker budget. No Store or Pool borrow crossed to the worker.
While a read held the pin, a mounted attribute request and a separate
signed observation of the predecessor completed. The worker's exact fit
still took 44 positioned reads; the owner did not repeat the walk and
issued the four reserved final-root reads before selection. Independent
maintenance could run before handoff; its I/O is not part of this grant.

Canceling a debited read at the gate before submission kept the pin until
the worker completed the body and receipt reads. The worker discarded the
result without visiting the next object. The supervisor kept the job until
join, and a duplicate ticket did not start new work. Reissuing an identical
destination receipt after join caused the exact-slot comparison to refuse
before the final reread. Both refusals recovered the predecessor after a
process cut. This gate was in userspace: it does not establish cancellation
or buffer custody for a request already issued to a kernel provider, or
qualify a new release executor.

The follow-up moved the hold into Linux: only the destination body used a
suspended read-only device-mapper alias of the same loop member. In three
runs the controller observed the same `pread64` task, descriptor, buffer,
offset, and length before and after logical cancellation. A mounted
attribute request completed on the primary path while the syscall was
blocked. The job remained in flight and the exclusive pin stayed
unavailable. On resume, the original read returned in full, the worker
reread its receipt, then discarded the result. The pin was available
after collection. No further candidate read, selector write, or install
occurred. A fresh read-only import after a process cut selected the signed
predecessor and preserved the snapshot in all three runs.

Treat cancellation as a request to discard, not evidence that the kernel
released the buffer. A blocking worker is acceptable for this one-slot
fixture; it is not the shared completion loop. On inexpensive hosts, keep
one stalled request charged rather than allocating another worker to the
same Pool. On wide hosts, isolate reservations by backing queue and keep
the completion loop runnable. Neither choice guarantees progress on a
shared failed queue. This trial uses one loop member, one synchronous
syscall, and a private alias; it does not qualify a production backend,
physical-device isolation, or performance against OpenZFS or Ceph.

A two-inode FUSE test exercised the owner handoff after a real foreground
commit. With transaction 8 selected and transaction 9 staged for rebake,
a write and `fsync` on the other inode returned before the worker left its
read gate. The foreground allocator skipped the occupied transaction keys
and selected transaction 13. The worker still matched the candidate's
bytes and receipt slots. On both runs, the owner rejected the stale capture
before using the final-root reserve. The traced selection window had no
member I/O; independent member writes could occur before that window.
Cold import after `SIGKILL` selected transaction 13 with the acknowledged
foreground bytes, unchanged rebake file, and retained snapshot. The
no-write control completed the same walk and selected transaction 9.

Keep the owner comparison even when every candidate read succeeds: a write
to another inode can supersede the captured root without changing any of
the worker's verified slots. Do not retry on the fast path or reserve a
transaction number that makes foreground `fsync` wait for the worker.
The fixture bounded wasted validation, but it does not qualify whole-root
speculation on busy Pools. For the production path, validate immutable
payload and placement evidence off-owner before staging transaction-keyed
metadata. Bind publication to the authenticated predecessor still current
at the owner, and decline rather than replay the old manifest on a new root.
That keeps speculative work bounded on inexpensive hosts and avoids
repeated whole-root walks on wide hosts; latency under frequent commits and
the cost against equivalent OpenZFS or Ceph guarantees remain unmeasured.

Two traces of the existing raw-singleton publisher separated its typed-root
reread from the canonical Pool commit. After the reread, the commit made
19 member reads (6,732 bytes), four writes (1,788 bytes), and five sync
calls. Before the root write was marked started, the empty dependency
batch wrote a 96-byte zero terminator and read it back; the dependency
seal then synced the member. The successor append started at the same
offset. The terminator did not consume a record birth or extend the
receipt-generation reservation. The stale capture returned without member I/O.
The successful arm reopened the signed successor. These are syscall counts
for this fixture, not an upper bound or a count of physical flushes.

Reserve canonical commit work separately, before entering the planner;
`root_write_started` is not a no-I/O or no-mutation boundary. The grant
must cover predecessor checks, planning and reservation effects, the
selector, and final readback and barriers. Quote tail work separately from
append capacity: the member already excludes terminator space from its
available append bytes, but writing and checking that same range still
uses the device lane. An empty batch and an unchanged append frontier
are not evidence that the planner did no I/O. A receipt-generation
extension is a separate branch with its own authority writes; this trace
does not price it.

Start with a root-only commit on one converged raw member. If the next
receipt generation requires rollover, defer the optional commit and leave
rollover to ordinary authority maintenance. Under the owner, bind the
quote to the exact selected receipt, staged successor, placement epoch,
member append frontier, next receipt generation, and pending work that can
change either seal's cost. Use Pool-owned state for the quote. If a cost
requires reading the member, run a separately charged, read-only probe and
revalidate its evidence; never invoke the mutating planner to price itself.
If the quote is stale or a cost is unknown, defer without calling the
serial publisher as a fallback.

In one owner turn, reserve the selector slot, append space above protected
claims, and optional device work for the whole attempt. Debit read and
write counts and bytes, and barrier slots separately. Keep the reservation
bound to the selector and its exact ranges while I/O executes outside the
owner turn. Revalidate at the ordered handoff and keep the existing
uncertain-publication fence. A refusal before admission leaves the
existing selector and append state unchanged; it is not an abort of an
already issued commit.

Keep the fast admission decision in memory. An extra probe on every
attempt would add work on a small device and consume control slots during
a checkpoint burst. When evidence is missing, defer the optional move
rather than make foreground sync pay for a scan or an authority extension.

[RebakeCommitPreflight.v](../../proofs/local-root/RebakeCommitPreflight.v)
checks that successful admission preserves protected append space and
requires current authority, an idle selector, a reserved generation, and
enough device credit. It assumes an exact identity and a valid quote. It
does not establish carrier costs, ownership while I/O runs, or recovery.

A scratch Linux raw-singleton test placed a minimum-credit gate before
the existing serial publisher. In two traces, 95 bytes of tail-write
credit, zero dependency-seal slots, and a quote with a stale append
frontier each stopped before the mutating planner and issued no member
reads, writes, or syncs. An unrelated immutable append moved that frontier
without changing the selected receipt. The predecessor reopened after the
refusals; the current quote with 96 tail-write bytes and one seal slot
passed the gate, selected the successor, and reopened it. The gate priced
only those two requirements, not the full commit. It did not reserve
credit or hand off work outside the owner.

**Do not use the ordinary serial publisher as the bounded executor.**
Its append-capacity plan prices space, not device operations. Both full
Pool seals read receipt-generation authority and can flush deferred tails,
reclaim and pin state, or an ordinary Store commit group and its accounting.
An in-memory converged receipt ceiling does not replace the live authority
check. The clean Store predicate (`full_sync_only_barriers_raw_member`)
is useful for exclusion, but it does not price the Pool checks. It also
probes for sidecars by path, so it is not itself an in-memory admission test.
The Pool's singleton inventory check filters the pending-deletion map by
subject. Absence of a canonical deletion does not bound that scan.
The strict predecessor read can walk retained payload versions after a
mismatch. The ordinary `read_exact_at` and `write_all_at` calls can submit
more I/O after interruption or partial progress. The happy-path trace
does not bound any of these branches.

For the first bounded executor, keep the same durability order and reuse
the raw checkpoint prepare and selector semantics. Restrict admission to
a direct, sidecar-free singleton with current persisted labels, no
rollover, no pending seal or repair work, and an exact prepared range that
fits without rollover to another raw span. Use the clean Store predicate's
conditions as exclusions, not as permission to skip a barrier. Record
the bound member's sidecar mode at open; don't poll paths under the owner
to decide whether the commit fits. Use a bounded check for pending work;
the first lane can defer on any pending deletion rather than enumerate it.
Recheck the relevant state at handoff.
The existing shared-dependency publisher is not this executor: it refuses
an empty dependency batch and can still take a broad final sync.

Bind the predecessor's selected receipt and payload to exact physical
locations and lengths. If the bounded path cannot establish this binding,
defer; do not read payload history to discover it. A Linux singleton
diagnostic used the live slots to find a consecutive payload and receipt
at adjacent offsets. It checked the receipt against the selector and the
payload digest against the receipt. The clean pair took three reads
(1,436 bytes). With a newer 256 KiB payload in the live payload slot, the
diagnostic deferred without member I/O. The ordinary reader still returned
the selected predecessor after reading the newer payload. Do not treat
adjacency alone as authority or assume every valid selected pair is adjacent.

A follow-up Linux diagnostic read the two adjacent frames in one
1,436-byte request and verified both from memory. It refused before a
member read when the byte grant was one short, when the Store had a
deferred tail seal, or when the live payload no longer preceded the
selected receipt. A deliberately shortened 17-byte request stopped after
one submission. This was a read-only check under the serial owner, not a
test of buffer custody or of the write and selector budget. Keep the span
limit and the refusal policy even when coalescing saves only a few calls:
a checkpoint burst must not turn a small control read into a history scan.

Quote the receipt-generation high-water marker from its exact indexed
frame, alongside the selected predecessor pair. On a clean singleton,
check that the marker belongs to this Pool and still matches the loaded
reserved ceiling before reading the pair. Do not treat a cached ceiling
or the mere presence of the marker's slot as verification.

Two Linux loop runs derived both ranges without member I/O. The funded
read-only check verified the 288-byte marker frame and the 1,436-byte
predecessor pair in two positioned reads (1,724 bytes total). One fewer
byte, one fewer read slot, and a deferred tail each refused before any
member I/O. A corrupted marker failed after one read without reading the
pair or changing the selected root. The fixture restored the marker before
the unchanged publisher selected and reopened the successor.

This bounds one authority observation, not every authority check in
publication. Keep the receipt-generation fence on an integrity error;
do not treat it as stale capture. Any later authority check still needs
its own credit unless the Pool can establish that the exact evidence
remains valid at that boundary. In particular, this trial does not remove
the final seal or justify carrying a marker read across owner release.

From exact locations and the encoded successor size, quote the authority
reads, tail and record ranges, both selector copies and the witness,
their readbacks, and every required barrier. Count submissions as well
as requested bytes.
A short transfer or interruption may continue only against reserved
credit. Once writes can have reached the member, stop on exhaustion and
keep the existing outcome fence; do not retry as a fresh optional attempt.
Test the complete executor against a clean control, dirty seal work, a
displaced payload, and partial I/O at the selector. Keep ordinary recovery
free to walk history when needed.

#### Hand off one prepared successor

Keep the handoff inside the Pool's existing exact root replacement. The
filesystem supplies the authenticated successor and its staged receipt.
The Pool Runtime verifies that replacement and constructs the canonical
root; the Pool binds the member layout and owns the selector. Do not hand
the worker a mutable Pool or give the filesystem a second selector API.

Before issuing a write, reserve one ticket for the exact parent receipt,
member and append frontier, next receipt generation, encoded successor,
selector copies, and terminal completion. Prepare the canonical bytes
outside the owner turn from an immutable view with a byte cap. Recheck
the view and the quoted frontier before handing off the ticket. The
canonical root encodes the frontier before its own append, after any
dependency seal. If that seal could move the quoted frontier, defer the
optional attempt rather than re-encode or re-quote after touching media.

Keep the existing durability sequence. Quote the dependency seal,
including any terminator write and readback retained by the implementation.
Quote the framed successor and receipt plus the new tail, their prepare
barrier and exact readback, the selector and witness operations in their
durability order, then the selected-receipt check and final Pool seal.
Compute byte credit from the encoded record ranges and the selector
format, not from the trace. Count every issued transfer, and reserve
buffer and completion credit with the physical ranges. A clean lane
must not fall back to a broad seal or repair after admission.

#### Charge each physical submission

Reserve the aggregate grant under the Pool owner, then give the ticket
an ordered list of exact member commands. Each command binds its
offset and requested length, or the required sync kind. Debit its command
and byte credit before submission, not after reading the return count.
The provider can issue only the next command and must collect its terminal
result before issuing another. For the first lane, fail a short transfer
or interruption rather than calling helpers that can resubmit on their own.
An issued read still consumes credit if verification fails.

Track the first possible **member write**, not just the first canonical
root append. The ordinary path can write the 96-byte zero tail and sync
the member before `root_write_started` becomes true. Once a write might
have reached the member, preserve the issue state and require recovery
on failure; do not report a clean refusal or reuse the range. For a settled
singleton serial rebake, the Store checks all three predecessor slots and
seals the new witness with the successor records. It verifies the prepared
records and rereads the activation authority before writing both normal
copies, then seals them together and reads back all three slots. A read of
the other slot or a sync of the wrong kind cannot satisfy the ticket, even
if it costs the same.

Do not use the serial publisher's error class to infer that a bounded
attempt issued no writes. In the signed Linux singleton fixture, a
one-shot `EIO` injected before the first member `fsync` syscall came
after the successful tail write and readback. The earlier serial owner
returned a Store error without setting a reopen fence. Both raw selectors
and the append frontier stayed unchanged, but a same-owner retry wrote
the tail again. Serial replacement now records the first possible tail
write. With the same fault in two Linux loop-device runs, it required
reopen instead of retrying. Read-only reopen found the exact predecessor
and its retained snapshot. The bounded ticket must still charge the
tail write and retain its own issue state and recovery requirement.

Before the witness was added, the successful traces from the
[renewal boundary](#keep-one-grant-across-renewal) showed where the ordinary
path spent its I/O. Both Linux loop runs had the same counts, and two
`lseek` calls queried member length. The counts below are historical.
Resolve and bind geometry before issue in the bounded path.

| Observed span | Positioned reads (bytes) | Positioned writes (bytes) | Syncs |
| --- | ---: | ---: | ---: |
| Final typed-root observation | 3 (1,402) | 0 | 0 |
| After the typed-root observation through the dependency seal | 5 (1,453) | 1 (96) | 1 |
| After the seal through the selector predecessor check | 10 (3,512) | 1 (1,532) | 1 |
| From the first selector write through the final seal | 5 (1,021) | 2 (160) | 3 |

These are observed costs, not admissible constants. A live quote must
account for current authority reads and derive the sizes and addresses
from exact records. If pending Store work, label changes, generation
extension, or selector repair could add commands, defer before issue.
On a small host, one outstanding command lets the attempt reuse its
scratch and avoids spending optional credit on repair. At checkpoint
scale, reserve completion custody independently of the I/O allowance;
do not make foreground queue progress depend on optional work completing.
The opt-in Linux singleton Pool path now binds the indexed authority
frames and the exact append range under one owner. It charges the whole
commit before the first member read. It does not drain an open batch,
seek for geometry, roll a span, or renew the receipt ceiling. The
prepared and selected receipt reads and final marker read all count
against this grant. The typed-root reread still has its own credit.

The signed acceptance carrier checks that the final-read reserve fits,
then takes the Pool grant under a mutable owner borrow. Only then does it
debit and issue the final typed-root read through the borrowed Pool. A
shortfall in either reserve leaves both balances alone. If the read fails
after admission, neither reserve is refunded and the commit does not run.

This is a fixed synchronous sequence, not a transferable ticket. It
does not check an independent ordered command list at submission or
transfer range and completion custody. The ordinary serial caller,
mounted defaults, and performance gate remain in place.

Keep this terminal commit under the owner for the first lane. Moving
prepare to a worker could let more lookups acquire the owner, but writes
to the same append tail would still wait for prepare and selection.
Instead, move the signed walk off-owner first. Reuse one admitted worker
and pin the raw generation for one receipt/body/receipt check at a time.
The worker takes no append space and cannot select a root. The owner
rechecks the exact births after collection. A conflicting foreground
change makes the result stale; it does not have to wait for publication.

The signed acceptance supervisor charges one worker permit until the
original walk is joined, even if its result is ready or the request has
been cancelled. Cancellation stops between receipt pairs and discards
the result at collection. It does not shorten a submitted read. The
owner still checks the capture before either terminal reserve is debited.
This avoids accumulating completed results on small hosts. At larger
scale, multiplex completion without weakening that bound; do not make
the per-Pool owner join a worker while it holds the append frontier.

Use the mounted scheduler's request-demand signal before offering a
maintenance turn. The serial FUSE receiver sets it only during dispatch,
and the scheduler samples it before each service tick. This is a reason to
defer, not proof of idle hardware or an empty kernel queue. A tick already
admitted can finish. Recheck owner quiescence and reserve worker and I/O
credit separately; never spend mandatory repair credit on optional rebake.
The proposed [queued-request check](deferred-service-budget.md#defer-idle-work-when-a-mounted-request-is-readable)
can add a reason to defer without counting a quiet sample as idle service.

Do not treat the mounted sync gap as spare time for optional work. In the
paced singleton comparison, suppressing scheduled idle reclaim left
foreground `fsync` p95 essentially unchanged. No idle checkpoint ran.
Keep the existing idle lane and attribute the foreground path first.
Under capacity pressure, measure an actual checkpoint separately before
choosing a policy that would defer it or add competing rebake work.

The mounted trace locates the paced workload's step-up in the reclaim
drain after root selection, not in the root selection itself. The first
drain spends most of its time assembling protection evidence. Later
drains also add member barriers. Bound those costs separately: advance
strict protection checks in existing idle slices, and account for the
exact queue and retirement publication before accepting a handoff. Bind
partial evidence to the exact authenticated root and placement births;
do not use unfinished or stale evidence to delete objects or replenish
append credit. Skipping scheduled work is not a capacity policy: when
ordinary writes cannot fund their next safe commit, require funded
retirement or refuse before admission rather than weaken `fsync`.

The first bound applies only to the raw singleton's soft-debt drain:
at most 16 uncached edge checks, with separate bounds on catalog and
manifest entries. It reuses exact birth witnesses, not a second cache or
worker. The append-headroom check is a scheduling hint, not a reservation.
No partial walk authorizes deletion, and the existing idle and pressure
paths can still complete the checks. This removes a large foreground
stall on the paced workload but does not scale into a latency guarantee:
larger graphs can defer all soft retirement, and later queue publication
and the remaining member barriers still need their own cost bounds.

After the bound, the paced singleton spent about 10 ms per late `fsync`
on protection and never entered retirement during that workload. The
grouped close path still issued separate deletion and queue barriers.
Do not move it into this foreground path to fix a retry cost. First make
soft protection accumulate useful work between writes. Keep at most one
bounded attempt per dataset and use the existing idle lane to advance it;
do not make a new worker or use a new Pool generation alone as proof that
a strict foreground retry is worthwhile. Reuse an observation only for
the exact edge and receipt/payload births it verified. An owner that
retires a candidate still needs a complete view of the current held
roots; a partial or superseded view can seed work, not permit deletion.

**Is this good enough?** Removing repeated failed work would help small
devices without increasing worker memory, but it does not close the
OpenZFS latency gap or qualify against Ceph. At high write concurrency,
per-dataset cursors alone are insufficient: share the existing Pool-wide
work budget so many datasets cannot turn background work into a long
owner hold. Test continuous writes with few idle turns as well as paced
writes. At pressure, require the existing funded retirement or refuse
before admission; a faster `fsync` that leaves the next write unfunded
does not pass.

On a small host this avoids a second write buffer and a worker handoff
for two barriers. At checkpoint scale, spend parallelism on independent
member reads and staging while keeping the terminal decision with its
Pool. Consider detached prepare only if it reduces measured owner delay
without raising same-tail foreground sync latency at the same durability
floor. The loop fixture establishes progress between read pairs, not
queue isolation or a matched OpenZFS or Ceph result.

A scratch projection on two quiet Linux loop members derived the write
ranges and selector reads from live state. It used the current append
offset, the same-shape root length, the singleton receipt framing, and
the selector's next generation and slot format. The two append offsets
differed. Each quote still matched the subsequent ordinary publisher:
the 96-byte old tail and 1,532-byte prepared batch at that offset, both
80-byte selector writes in activation order, and all five selector-slot
reads. The prepared-buffer grant fit at 1,532 bytes and refused at 1,531;
the quote issued no member I/O and did not advance the frontier in either
case.

This projection does not authenticate what the slots contain, reserve
the range, or price the authority reads and barriers. It only covers a
same-shape, untransformed successor and a settled singleton; the fixture
supplied the sidecar-free carrier. Use the actual encoded size for the
general case. Keep the candidate geometry cheap to derive, but bind it
to the final owner check and the exact selected receipt before reserving
anything. Otherwise defer rather than walk history or let a separate
optional append block the foreground lane.

A witness-aware scratch projection on `tidefs/tidefs@df94d5e95` matched
20 ordered commands in each of two Linux loop-device runs: all five
positioned writes, three tail reads, eight selector reads, and four syncs.
An unrelated sealed append shifted the second run's frontier from 305,739
to 307,165 bytes. Both quotes admitted the 1,475-byte prepare buffer and
refused at 1,474 bytes without member I/O or metadata probes. The dirty
control refused the quote too: the ordinary dependency seal closed a
pending Store commit group and moved the append frontier.

This is not a complete quote. The successful serial attempts also issued
17 other reads and two geometry seeks; the projection did not reserve
credit or run the commands. Resolve size at admission without a seek on
the executor. Use exact indexed reads rather than an ordinary history
walk. On eligible serial replacements, the prepare barrier now seals the
witness as well as the records. The same loop-device fixture used one
fewer `fdatasync` and two extra positioned reads, with no change in
positioned write count. The dependency seal can still do ordinary work;
the new check after that seal is not a pre-issue budget. The bounded
executor must refuse dirty state before issue rather than rely on the
serial fallback. Neither path has qualified against matched OpenZFS or
Ceph workloads.

[RebakeIssueCredit.v](../../proofs/local-root/RebakeIssueCredit.v) checks
exact command matching and debit, prevents another issue before terminal
collection, and checks that a failed command after a write needs recovery.
It assumes a valid live ticket and exact terminal evidence; it does not
derive a quote from the Store or implement a provider.

Keep the existing uncertainty fence if ownership is lost after a possible
write. Cancellation does not release the ticket while I/O is outstanding.
Recovery can choose the successor from one authenticated newer selector
copy. Before acknowledging success, the live publisher must finish both
copies, verify the selected receipt, complete the final seal, and confirm
that it still owns publication.
Do not roll back or start another optional attempt on an uncertain result.

[RebakePreparedSuccessor.v](../../proofs/local-root/RebakePreparedSuccessor.v)
checks the ordered handoff from the dependency seal. It treats
verified, terminal completions as inputs. It does not prove carrier
costs, buffer ownership, or crash recovery.

Two Linux singleton runs cut the existing signed publisher before the
successor append, after prepare readback, and after the first selector
copy's write, barrier, and readback. The first two cuts reopened the exact
predecessor. The first-copy cut reopened the signed successor even though
the second copy still named the predecessor. No killed publisher returned
success. The uncut control returned success with both copies on the
successor. Two fresh read-only opens per case checked the signed root and
file bytes without modifying the member. This was process loss, not power
loss or a test of the bounded executor.

In two Linux singleton runs, a scratch fixture moved an existing detached
member read pin into a one-result slot. Dropping the requester's reply
receiver did not release the pin. The Pool continued to serve an unrelated
read, but refused a conflicting exclusive read both before the worker ran
and after it returned. Only after the fixture collected the exact result,
discarded the reply, and dropped the pin did the exclusive read succeed.
This verifies the read-side handoff with the real member pin; it does not
exercise a shared executor, kernel cancellation, or write-range custody.

#### Release completion credit and append space separately

`RootAppendPlan` checks member headroom while the Pool owner is held. It
does not reserve a physical range after that borrow ends. The Store's
prepublication batch holds the contiguous frames and terminal header in
one mutable buffer; a later writer cannot pass an unresolved gap in that
prefix. The private delegated-write provider retains the import claim
until its positioned write returns. That excludes another import, not an
overlapping allocation by the same live owner, and it does not prove a
barrier or readback. A raw read pin does not supply write custody either.

Keep one exact reservation on the existing Store append frontier for the
first optional rebake. Under the Pool owner, bind the member incarnation,
range including the terminal header, record births, and exact prepared
bytes to the completion slot. The worker gets only those ranges and
buffers. It neither advances the frontier nor updates the lookup index
or selector. While the prefix is unresolved, operations that need that
append tail wait outside the owner. Reads and work with independent
ranges or on other members can still proceed. Do not reserve an optional
prefix ahead of ready foreground work or create a second append arena to
avoid this dependency.

Return a reservation directly only if the transport proves it submitted
nothing. After a possible post, cancellation suppresses the reply but does
not return the slot or range. Collect the original terminal result and
release the slot and buffers; keep an abandoned or failed write's range
unavailable until recovery and the allocator prove it reusable. A current
owner can install an exact verified completion through the existing
publisher, but installation is not an acknowledgment. Do not keep a
worker or completion slot occupied while recovery resolves the range.
Charge quarantined bytes to the member until reconciliation. Do not admit
another optional prefix on an unresolved frontier just because a worker
slot is free.

[RebakeWriteCustody.v](../../proofs/local-root/RebakeWriteCustody.v) checks
these two release boundaries for one ticket. It assumes the provider can
prove terminal release and the allocator can prove reuse eligibility.

Two Linux runs of the private detached-body prototype held a provider
at the member write after posting a request. The fixture dropped the
requester's reply receiver but kept its write continuation. Another write
to the same member completed at a disjoint range. With both reservations
held, another admission refused even after the abandoned write's status
became readable. After collecting and discarding that result, the fixture
admitted a write at a different offset and verified that the abandoned
bytes stayed intact and had no placement receipt. A separate reservation
dropped without calling submit also returned a slot. The prototype does
not reuse the abandoned range; that is not evidence that recovery can
safely recycle it. This was a real provider on a file-backed member, not
kernel cancellation or the canonical rebake append path.

The signed singleton fixture located the canonical handoff at Store's
`flush_prepublication_append_bytes`. The existing buffer held exactly
1,532 bytes: the framed 719-byte Pool root, its framed 269-byte prepared
receipt, and the 96-byte zero tail header. In two process cuts just before
the write, Store's in-memory next birth had already advanced from 171 to
173, but the old tail was still on media and both selector copies still
named birth 165. Read-only open recovered the exact signed predecessor and
file bytes. The uncut controls wrote the exact buffered bytes and reopened
the signed successor selected by birth 172.

A scratch encoder on the same Linux fixture produced all 1,532 bytes
before the ordinary append began, without changing either canonical index
entry, the Store cursor, or the next birth. It refused 1,531 bytes of
credit and matched the serial write buffer byte for byte with 1,532 bytes.
That credit covers the encoded append buffer only, not the prepare
barrier, readback, selectors, or completion. Do not retain both encoded
buffers or hash the same frame twice to prepare an optional handoff.

A follow-up scratch ticket used the shared frame encoder and bound its
bytes to the live Pool owner, member identity, active span and epoch,
selector generation and receipt birth, append offset, and next record
birth. An unrelated append moved the offset and next birth without
changing either selector copy. The stale ticket refused before the
canonical write; read-only reopen recovered the signed predecessor. The
fixture also refused a foreign owner and a short buffer budget. This
checks the identity immediately before handoff; it does not reserve the
range. Carry the check and reservation out together under the same owner
so that a competing append cannot slip between them.

Do not yield the Pool owner with that speculative cursor or index exposed.
Keep the encoded prefix and its Store bookkeeping private to the pending
attempt. Competing appends and root encoders must not consume the staged
frontier as evidence of a complete prefix. After the exact prepare barrier
and readback, the owner can install that bookkeeping and resume the existing
selector path.

A scratch Linux fixture revalidated the ticket, fenced Pool and raw Store
mutation, and handed only the exact range and bytes to a worker. Both
conflicting append entry points refused while the write was queued, after
write, barrier and exact readback but before result collection, and after
the abandoned result was discarded. The live record frontier did not move.
The exact prefix reached the member, but the selector did not change and a
fresh read-only open recovered the signed predecessor and file bytes.

That fault fixture used the existing broad write fence and kept the owner
borrow. A follow-up fixture released the mounted owner while the prefix
worker was held. An exact file read and a sibling lookup completed through
the same owner. Pool and Store appends were refused without making the
Pool require reopen. The original owner then matched the completed prefix,
resumed the existing selector and final seal without rewriting the prefix,
and reopened the exact signed successor. Using the receipt-authority gate
for the pending write instead had incorrectly required reopen.

#### Share the append frontier, not publication authority

Use one Store reservation and one completion path for the ordinary
locator/receipt pair and the canonical root/receipt pair. Both spend two
consecutive record births and one zero tail header in the current window.
Neither can move the frontier, repair a selector, or roll the window as a
side effect of reserving it. Revalidate under the owner and reserve the
range and lane credit together. Keep one encoded buffer and a private Store
delta with the two locations, digests, accounting, and next frontier. The
provider installs and verifies only the authorized range; it cannot choose
which records become current.

The ordinary receipt continuation installs the locator and receipt after
exact terminal collection and the same-owner check. It still cannot select
a filesystem root. The canonical continuation installs the prepared
records but does not make the receipt current. It retains the frontier's
publication exclusion through the existing selector and final seal. Release
the write slot at terminal collection; the frontier reservation is not the
slot. No ordinary append or broad barrier can take the reserved frontier
between prepare and canonical selection. The authorized publication can
finish without taking a second reservation on its own frontier.

While a live ticket owns the frontier, conflict returns that ticket's
wait handle without spending another lane slot. Park outside the owner,
then revalidate on wake. A wake is a reason to check state, not permission
to append. Reads and disjoint work with existing durable credit can still
run; reclaim keeps its debt. After a possible post, loss of a requester
does not release either the range or the provider's custody. Drain the
original completion and fence the frontier if its owner cannot apply it.
Only a proven unsent withdrawal can return the reservation without drain
or recovery. Do not equate loss of the client handle with terminal I/O.
The private receipt candidate uses a weak ticket and socket closure to
detect loss and wake waiters. Keep that wake as a hint only; the lane must
retain the original request's custody independently of the waiter and
requester. If terminal evidence is unavailable, keep the credit charged
and block reuse rather than interpreting closure as completion.

[SharedAppendFrontier.v](../../proofs/local-root/SharedAppendFrontier.v)
checks that the two kinds contend for the same reservation, stale or
nonterminal results cannot release it, and canonical acknowledgment still
requires selection and the final seal. It assumes exact ticket and terminal
evidence.

A private Linux Pool fixture used one staging buffer and one Store delta
for either pair on the existing host provider. In both contention orders,
the losing append was refused before posting and found the original wait
handle. An unrelated read returned exact bytes while the provider was held.
Installing the ordinary receipt did not select a root. In the canonical
case, the owner held the publication lock through selection and final sync;
the original waiter remained blocked after selection and woke after sync.
Both successful orders reopened the exact root, guard, and receipted body.

After the fixture collected and discarded an abandoned canonical write,
new appends still refused and strict canonical reopen recovered the exact
predecessor. Generic Pool `get` returned no root in that case; it is not the
canonical recovery path. The first fixture restaged the body after a busy
refusal. The follow-up receipt admission returned the unchanged sealed body
with the current wait handle instead. The caller retried the same body after
the canonical seal without issuing another body write. If the frontier
required reopen, the retry refused even though the wait handle had woken.
This keeps body range and credit with the continuation without taking a
second append slot. Recheck the filesystem predecessor on wake as well as
the Pool's current admission state.

The synthetic Pool tests drove retries manually. A later Linux fixture used
the same host provider for a signed filesystem rebake. It ran the serial
path's typed validation, protected placement, and dependency seal before
posting. While the provider held the prepared write, the mounted owner served
an exact file read and a sibling lookup and refused a conflicting append.
The waiter stayed blocked after the existing selector verified the receipt.
Only after the Runtime's final seal did the waiter wake and the successor
become visible through that Runtime. Cold reopen found the exact signed
successor, file bytes, and retained snapshot.

This verifies the narrow handoff, not a fully async publication. The owner
still holds the selector and final seal, and the dependency seal runs before
handoff. The fixture did not exercise a mounted frontend, provider loss
before collection, or matched performance. Keep ordinary Store sync and
selector repair unchanged.

##### Keep the prepared input and completion private

Keep the Runtime entry point on the typed filesystem replacement. The
caller supplies the authenticated successor and its staged receipt. Runtime
retains the candidate root and the exact capture; Pool retains the parent
receipt and the planned placement; Store retains the append reservation and
the two record installs. The provider receives only a request identity, a
bounded immutable input, the member range, and custody of the member and
import references. A provider result is not a root, receipt, or selector
authority. Do not expose a public “select prepared birth” entry point or
let the filesystem provide a finish callback.

Quote the canonical payload against the post-dependency frontier and a
generation from already durable credit. Encode the prefix once into the
carrier's input backing with the shared frame encoder. Retain the payload
and receipt as views of that backing through selector verification, not
as separate owned copies. A descriptor-backed carrier can build and seal
its input before submission instead of copying a complete Store buffer
into a second file. Charge bounded encoding scratch and provider readback
separately. Do not treat an input digest alone as either exact readback or
an authorization to apply the two Store installs.

A private Linux candidate encoded both frames and the zero tail directly
into a sealed memory file. The provider consumed the same file that the
owner used to compare the prepared root and receipt against member readback.
It no longer retained a packed prefix buffer alongside the provider input or
kept separate root and receipt byte buffers across the handoff. The worker
still copied input into its I/O buffer, and the owner used bounded scratch
to compare bytes. The fixture verifies the backing and publication boundaries,
not zero-copy execution or a reduction in end-to-end latency.

Collect the original result. Under the same owner, match the exact request
and immutable input identity against the reservation and recheck the
capture, placement epoch, selected parent, and Store frontier. A foreign
result cannot retire this attempt. If the original terminal result is
failed, abandoned, or no longer current, fence the frontier for recovery.
On success, release the provider slot, apply the two Store installs, and
carry the private append exclusion into selection. Only this continuation
may use it to enter the existing selector and final seal. The first
integration can keep one owner borrow for those two phases; it must not
open a general mutation window between them. Drop the retained byte views
after selector verification. Wake frontier waiters only after Runtime
installs the sealed successor or records a reopen fence. Neither a stable
prefix nor a verified selector can acknowledge the live operation.

If the provider is unavailable or the clean-path quote cannot be satisfied,
defer optional rebake before submission. Keep the existing serial path for
callers that already choose it; do not silently send background rebake there.
After a possible post, do not fall back to serial, even if the client lost
the reply. A Linux fixture injected the same Runtime final-seal failure
after selection on the serial and shared-provider paths. Both returned an
uncertain outcome, kept the live root and inode on the predecessor, and
refused a mounted retry. A fresh read-only open recovered the exact signed
successor, file bytes, and retained snapshot. The test skipped the final
seal; it did not simulate power loss or a partial barrier.

On the shared path, the waiter remained blocked after selector verification
and woke after Runtime recorded its reopen fence. The lower Pool fence
remained clear on both paths. A wake must lead back through the same mounted
owner's mutation check, not straight to the Pool append gate. Any future
caller that can enter below Runtime must share that fence before it can
wait on this reservation. A bounded append prefix does not bound ordinary
Store sync or selector work.

[PreparedSuccessorBoundary.v](../../proofs/local-root/PreparedSuccessorBoundary.v)
checks that the exact request and backing are required at collection,
that provider custody ends before the waiter may wake, and that selector
verification without a successful final seal does not install or acknowledge
the live root. It does not authenticate the bytes or model cold recovery.

**Is this good enough?** This removes the prepare write's owner wait, not
the serial frontier or the durability barriers. One bounded backing avoids
an extra full-buffer copy on inexpensive hosts, but creating and sealing
it can cost more than copying a small prefix. Measure preparation CPU and
peak scratch as well as owner hold time. At wider scale, share execution
across independent members and Pools, not a global append lock. Avoid
waking waiters between phases and give ready foreground work priority over
optional rebake reservation. This seam supplies no OpenZFS or Ceph
performance result.

Measure owner hold, foreground sync p95, validated bytes and refusals on
the mounted carrier at equal durability and protection before comparing
with OpenZFS or Ceph.

#### Count reuse only after a fresh allocation

Treat a selected rebake replacement, a retired predecessor, and a reusable
range as separate outcomes. An obsolete-root row or a queued delete names
work; it is not free space. The [bounded reclaim handoff](deferred-service-budget.md#select-retirement-debt-with-the-move)
design calls for selecting new obligations with the replacement, not in a
follow-up write. Release only the exact old member, range, and birth. If a
surviving root still needs the old record, the checkpoint can
free its address only by durably selecting a verified copy that preserves
the record identity. That is relocation, not retirement. Resolve uncertain
selection first. Check the current and retained roots, snapshots, and
replay edges. Close new admission to the old location under the owner,
then wait for admitted reads, outstanding provider I/O, and trim to be
terminal. Cancellation or an owner restart does not establish that release.

Even after durable retirement, wait for the allocator to select geometry
that exposes the range and to reserve it. If checkpoint or publication
credit is insufficient, leave the range unavailable and report the refusal.
The raw typed-root retirement test at `tidefs/tidefs@1cef30ca7` verified
omission of obsolete metadata after reopen. Its separate mounted pressure
run returned `ENOSPC` before observing a checkpoint. Neither result proves
that a moved payload's old range can be allocated again on the mount.

A private Linux FUSE trial on two separate 64 MiB raw singleton fixtures
tracked the exact source chunk through snapshot release. With the snapshot
retained, the old member, offset, length, and record sequence stayed
selected. Removing it nominated the same source but initially left it in
the inventory. Under write pressure the released source disappeared from
the selected inventory and was still absent after killing the owner and
reopening read-only. The rebake destination and live file remained exact in
both arms. Both refused the next 1 MiB write after 58 synchronized batches.
This verifies selected inventory retirement, not a trim, a power cut, or
an allocation over the old range.

A follow-up kept the live set small by repeatedly overwriting the same
1 MiB file and synchronizing each batch. With the snapshot removed, two
fresh records from one normal mounted write covered 130,847 bytes of the
131,340-byte old frame. Their exact locations, fresh sequences, and file
bytes survived owner kill and read-only reopen. The old source remained
absent. In the retained-snapshot arm, the same address overlap was safe
because the old source was still selected elsewhere with its original
sequence and checked receipt. Both arms recovered the rebake destination.
The tests did not show one allocation of the exact old frame, cover the
remaining 493 bytes with the two observed data records, or hold a reader
across the checkpoint.

Do not budget new moves against the byte count of retired records. Use
only append credit from installed allocator geometry, after preserving the
foreground and repair reserves. For evidence, intersect recovered record
ranges with the old frame on the same member; distinguish partial coverage
from an exact replacement. A write elsewhere, or a rise in reported free
bytes, is not a reuse witness. Do not select or reserve space through a
test-only allocator path.

A separate control held a private exact 256 KiB member read after
planning and before payload I/O, outside the Pool borrow and the FUSE
dispatch thread. In two 64 MiB Linux trials, the rebake installed and
the snapshot was deleted while that read stayed pinned. Ordinary FUSE
writes completed 59 synchronized 1 MiB overwrites; the next write returned
`ENOSPC`. The old header stayed exact and the test observed no overlapping
fresh data record. After the read completed, the refused batch succeeded
on retry. The following batch covered the same 130,847 bytes with fresh
sequences. Both new locations, the write bytes, and the rebake destination
recovered after owner kill and read-only reopen. The held reader itself was
not a FUSE request. The test did not simulate power loss.

[RebakeReuse.v](../../proofs/local-root/RebakeReuse.v) checks the stricter
retirement-and-exact-reuse witness: committed retirement, no remaining
reference or live I/O, selected allocator geometry, and a reservation for
the same range with a fresh birth. Its overlap rule also covers physical
reuse after verified relocation: a released location still cannot be
reused while I/O holds it. The model assumes the owner can establish those
facts. Index absence is not evidence that an issued read has finished.

On inexpensive hosts, keep one bounded move and do not spend foreground or
repair reserves on retirement. At checkpoint scale, queue only funded work
and pause new moves if the current batch cannot drain. Count copy, metadata,
barrier, and retirement work through the observed reuse in matched comparisons.
This design does not change discard, checkpoint, or allocator behavior.

#### Charge relocation copies separately from the checkpoint

For serial raw inventory relocation, derive the copy budget from the exact
source and destination pairs already in the plan. No additional member scan
is needed to compute it. Let `p` be the indexed stored payload length of
one copy. The current frame adds a 96-byte header, 16-byte footer, and
112-byte integrity trailer. Reserve `p + 224` destination bytes and up to
`2 × (p + 224)` bytes for the source read and destination readback. A
current-format source uses that read budget exactly when both reads complete;
an older source can have less framing. Use checked arithmetic when summing
these costs. This bound does not authenticate the source or its length.

On Linux, a complete copy with no interrupted or short transfers takes
two positioned reads for the source, one vectored destination write, and
two positioned reads after the prepare barrier. The serial loop holds only
one heap buffer for a record tail at a time; bound those bytes by the
largest `p + 128` in the plan, or zero with no copies. This is not a bound
on total checkpoint memory. Parallel workers would need the sum of their
in-flight buffer charges, not the serial maximum. The non-Linux packed
writer also needs budget for its additional output buffer.

Price prefix replay, inventory and selector I/O, filesystem metadata,
and barriers separately. The serial relocator submits at most five
positioned transfers per copy. It stops on a short or failed transfer rather
than retrying. A short write can leave bytes in the unselected reservation,
but cannot produce a full-copy witness. A failed post-barrier readback still
fences the owner. A future bounded executor must reserve the other costs and
retain its charges until completion. If it cannot price the whole remaining
operation, defer the optional move rather than cut verification short. The
prepare barrier must finish before strict readback of the destination; any
failed check still prevents selector publication. The copy budget alone
grants no authority to publish or reclaim.

[RawRelocationStaging.v](../../proofs/local-root/RawRelocationStaging.v)
checks the read-byte bound, equality for current source framing, and the
serial bound for each record-tail buffer. It assumes the indexed lengths
and checked framing bounds and does not model device latency or retries.
Charging the copies from the existing plan avoids a second scan on small
hosts and exposes background I/O cost under checkpoint load. It leaves the
full checkpoint cost in any comparison at equal guarantees.

#### Budget publication from the encoded inventory

For a nonempty raw inventory of `I` encoded bytes, quote its publication
separately from copying records or validating the predecessor. Use the already
encoded transition, not a second encoding or a per-record estimate. For an
online transition from an already-selected inventory, each positioned
transfer is submitted once. Successful publication reads and writes
`I + 320` bytes each:
`I` for the inventory, 144 for the descriptor, and 88 for each of the two
span selector copies. That is four writes, four reads, and three durability
barriers. These are requested bytes, not aligned reservations or bytes a
drive must write. Inventory readback also allocates `I` bytes while the
encoded inventory remains live; this is not a bound on total memory.

Stage the inventory and descriptor before the prepare barrier. Then verify
the relocated records, inventory, and descriptor, in that order. Write,
sync, and verify each selector copy in turn. A damaged record that fails
readback spends the metadata staging writes and prepare barrier but none of
the inventory or selector reads or selector writes in this publication.
It does not get back the I/O it already spent. Short or failed publication
transfers stop without retry and keep the existing fence. The first selector
may already be durable even if its readback fails: cold recovery can select
the successor, but the live owner grants neither an acknowledgement nor an
append in the successor window. Do not retry under that owner.

The quote does not cover the initial member sync, tail verification, raw
span selector repair, receipt selector repair, predecessor descriptor and
inventory reads, prefix replay, or revalidation of the selected receipt.
Clean publication can be priced from the prepared bytes, but two identical
successor inventories can have different predecessor replay costs. Bind any
future replay budget to the predecessor selection and append frontier, not
to the new inventory size. If either selector needs repair, leave that work
to the owner with its own credit. Defer an optional checkpoint if the full
replay and publication budget cannot be reserved. Do not remove the durable
prefix check or hide it from comparisons. A fixed per-copy budget alone is
not enough at checkpoint scale: replay can still hold up foreground work.

[RawRelocationStaging.v](../../proofs/local-root/RawRelocationStaging.v)
checks the publication costs through both selectors and the earlier stops
on readback mismatch. It does not model retries, selector repair, or recovery.

#### Bound predecessor replay by the selected window

Start with a clean predecessor that already selects an inventory. Bind the
budget to the member identity, exact span and receipt selections, and append
cursor and sequence. Keep that state under the owner through installation, or
revalidate it before starting I/O. Do not use the budget for a different
selection or after a repair. Before the first inventory, a descriptor chain
can cover older sealed spans. The current window alone does not price that
case; defer optional work unless the caller has a separate bound for it.

For a selected inventory, the owner already holds the descriptor offset and
the rounded end of the inventory extent. Subtract the descriptor offset and
its 4 KiB slot from that end to bound the previous inventory length, without
reading it or encoding it again. The clean recovery walk reads two 88-byte span
selectors, one 144-byte descriptor, and the previous inventory. Charge the
initial member data barrier separately. If the append window is not empty,
also charge a 96-byte terminator read at the cursor. The selected receipt,
if present, adds its exact indexed stored length plus at most 224 bytes of
framing and two clean positioned reads. This is separate from replay; a
receipt must still pass its existing body and selection checks.

Let `W` be the cursor minus the selected window start. The clean in-window
replay reads at most `W` bytes in at most `2 × floor(W / 224) + 1` operations.
It reads PUT framing, not the intervening payload, and charges a prefetched
header to its own record. Each current-format PUT, DELETE, or RETIRE spans
at least 224 bytes. A trailing read, if needed, fits inside the remaining
window. With `W = 0`, charge zero for the scan: the inventory, selectors,
optional receipt, and initial barrier remain. Do not turn zero append work
into a claim of zero verification.

The clean bound counts requested I/O, not elapsed time, memory, or CPU.
The live selected-inventory scan submits each framing read once. If a
speculative pair fails or returns short, it tries the exact footer once and
fetches the next header separately if replay advances. If a required read
fails or returns short, the checkpoint fails before staging. For a window
of width `W`, charge at most three calls and 336 requested bytes per frame
using `floor(W / 224)` frames, plus at most one trailing 96-byte header.
The wider allowance counts failed paired reads and the exact footer fallback;
the empty-window scan still issues no framing reads. Cold recovery retains
its exact-read loops. The online installer submits each predecessor metadata,
terminator, and receipt read once. It checks both span selectors against the
live owner's selection before following the descriptor, and matches the
descriptor geometry before reading the inventory. A fully read selector that
disagrees fences the owner. An incomplete read without mismatch evidence
stops the checkpoint without fencing. The installer also compares the
replayed receipt's exact location to the live index before reading its frame.
A location mismatch fences the owner; a match still requires strict body
verification. Cold recovery still selects from the on-media copies.
Before using the budget for admission, bind the combined charges to a real
caller and reserve them before it starts I/O. Keep mandatory selector repair
separate from optional checkpoint credit. Cold recovery, initial inventory
and ordinary span seals keep their existing transfer behavior. For optional
work, prefer the empty-window case and defer if the width bound is too large.
For a tighter bound on wide windows, keep the selected inventory's starting
sequence when installing or reopening it. The difference from the admitted
next sequence then bounds frame count
without another scan. This requires binding the starting sequence to the
exact inventory and capping the scan at that count, not inferring it from
live keys: DELETE and RETIRE also consume replay entries. Neither bound
makes large replay cheap; count that work in checkpoint-scale comparisons.

[RawRelocationStaging.v](../../proofs/local-root/RawRelocationStaging.v)
checks the clean window byte bound, minimum-frame count, empty window, and
conservative byte and submission charges for paired-read fallback. It also
checks that an incomplete selector read cannot authorize descriptor access
or cause fencing without mismatch evidence. It does not model the kernel or
media.

#### A short replay read misses the first mounted inventory

A private build fetched a nonempty append suffix of up to 64 KiB in one
read. The owner first verified the exact selected inventory, receipt
selectors, and zero stop. The existing parser then read framing from
the buffer. It still compared the replayed index, history, retirements,
and frontier with the live state. An incomplete speculative read fell
back to the existing scanner. Serial spans and unselected prepares
kept their existing paths.

The focused Linux Store test used one 722-byte suffix with live and
retired records. Replacing the first header with zeros made verification
reject the shortened replay and fence the writer. Both selectors and the
frontier stayed unchanged. After the test restored the header, read-only
reopen recovered the retained objects and kept the retired object absent.
The 50 existing raw checkpoint tests also passed.

The ordinary Strict FUSE workload never entered the new path. In each
400-overwrite run on a 64 MiB disposable regular-file member, the writer
selected three serial seals and then one inventory. The census recorded
three sealed spans plus an 8,185,860-byte active span at that first
inventory, with no preceding inventory to bound the walk. The active
span width is not a count of physical bytes read. Both configurations
recovered the last acknowledged overwrite and guard after owner loss.
Keep the runtime private; the mounted test shows no performance gain.

Qualify the first inventory separately from steady-state inventory
replacement. An earlier inventory would move cost onto writes that do
not yet need space. A successor format should instead bound the durable
work required at that boundary, including the verified source of retained
rows and deletes. Compare maximum predecessor records and read
submissions, total write and barrier work, and mounted `fsync` latency.
Test a cut before and after the first selector, and verify exact cold
recovery. A smaller syscall count for an already bounded suffix does not
meet that gate.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Private runtime | `f430dbd2b6790808427558729a68ac9141cbb86e` |
| Linux focused tests | `d2aee7e75bc9bf1e6a2601f78e6d27e2fd1b893c4557fcdfba5121840d289f63` |
| Mounted control and enabled logs | `e8d089dcade46e89180994b8802722148c1f3da604270064411e7e04bb8df991`, `bf8d1bac6b4b3f7b760ecdb30a4225084c2870fd7a95ec511fd22358b8bfda26` |
| Mounted checkpoint census | `d76fde4ab227af44d6715b15c2af3c72bf5f133c86bc1722c78bd292d191fe6d` |

#### Parallel sealed-span replay slowed the first inventory

A seal authenticates span geometry. It does not attest to the framing
inside that span. A private trial therefore had workers read and check
sealed records after the predecessor barrier. The Pool owner checked
sequence continuity across spans, applied records in physical order,
and replayed the active span. The owner still required exact agreement
with the live index and verified the selected receipt before staging.
Workers could not write, publish, or change the index. The trial bounded
admission to four spans of at most 16 MiB and 4,096 records each. This
was checkpoint work, not shared foreground read or write execution.

On an ordinary Strict Linux FUSE mount with a 64 MiB disposable member,
three workers checked 1,871, 1,750, and 2,600 records at the first
inventory. The original 512-record cap refused all three spans. A second
run replaced one worker's returned header with zeros. The owner refused
the checkpoint, left both span selectors unchanged, and returned `EIO`
on a mounted `fsync`. After terminating the owner, read-only import
recovered the last acknowledged overwrite and independent guard. This
injection changed a read result, not member media.

The same-binary timing used three rotated pairs with fresh disposable
members. Both configurations recovered exact data and guard after owner
loss. Enabling parallel replay slowed the predecessor check in each
pair. These are elapsed times on a guest with 31.3–35.1% CPU steal over
the workload. They are not a matched OpenZFS result.

| First inventory median across three runs | Serial | Workers enabled |
| --- | ---: | ---: |
| Predecessor check | 49.88 ms | 163.57 ms |
| Mounted `fsync` selecting the inventory | 382.73 ms | 697.56 ms |

Keep the runtime private. Parallel framing left the same records to
check and added a join and a second pass over the checked rows. A new
layout must reduce the records read at first selection, preserve exact
retirement evidence, and price the durable metadata it adds on earlier
writes. Test that cost separately from the active append suffix.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Private runtime with corruption handling | `120272808f07ea363b8c7e6c0e8393aa89eeee30` |
| Mounted routing | `8aa0901635a5ac807975359b6a5c4ee266e23d42f002cd27fae003483d59456b` |
| Mounted worker readback fault | `fe8de51f913e882c6b57e007554805466baf3abab28ee0c4ece5fa108e3202da` |
| Rotated timing | `7fd8cb9728f6cf6169487921e7ae545b8500cef2e06b25ab9577d857e2b6aaed` |

#### Separate authoritative replay framing from payload

The first-inventory scan is a scattered-read problem. In one Strict
Linux FUSE run on a 64 MiB disposable regular-file member, the first
inventory followed three serial seals and 212 writes of 128 KiB, each
with an `fsync`. The scanner requested about 2 MiB of framing in 10,619
positioned reads. It did not read the 29.8 MiB of intervening PUT
payload. The same image recovered the exact last acknowledged write
and guard after the owner was killed.

| First-inventory scan | PUT | DELETE | RETIRE | Requested bytes | Read submissions |
| --- | ---: | ---: | ---: | ---: | ---: |
| Three sealed spans | 5,761 | 0 | 462 | 1,393,616 | 6,688 |
| Active span | 2,328 | 0 | 801 | 700,784 | 3,931 |
| Total | 8,089 | 0 | 1,263 | 2,094,400 | 10,619 |

The counts cover the existing scanner, including paired framing reads
and their fallbacks. They exclude the selector and descriptor reads,
zero stop, selected receipt body, and relocation reads. They count
submission bytes, not physical-media traffic. No DELETE occurred in
this workload. Both DELETE and RETIRE must still carry full tombstone
verification: RETIRE removes the birth live at that point in replay,
which may differ from the last birth under that key.

**Prototype a separate framing area on fresh disposable media.** Replace
interleaved framing in the new format rather than duplicate it. A copy
alongside legacy frames cannot detect decay of the originals. Keep the
full record header, footer, and integrity trailer together in sequence
order. The header's stored length advances a separate payload cursor.
DELETE and RETIRE consume no payload; validate their entire footer and
trailer before applying them. PUT reads still bind exact location,
length, sequence, and the full payload digest. Inventory construction
does not certify PUT payloads it did not read. Relocation, ordinary
reads, and scrub must still verify the bodies they consume. Use an
explicit incompatible layout identifier on new test members so an old
reader refuses instead of treating missing interleaved records as EOF.
Keep legacy reads and writes unchanged. Do not convert an existing Pool.

Reserve disjoint framing, payload, and successor staging ranges before
admitting writes. Charge alignment, receipts, records, and metadata
before assigning positions. The Pool owner retains the only append and
selection authority. For each sealed span, bind its framing extent and
its digest or page root, payload extent, first sequence, record count,
and terminating payload cursor to the exact selected member and epoch.
Authenticate each page against that selection and require exact
ordinal coverage, contiguous sequences, and exact final cursors. Reject
missing, reordered, overlapping, or stale data before staging. The
active unsealed suffix needs its own bound and durable stop; its extent
and valid records may not be inferred from a sealed predecessor. Keep
canonical receipt verification and both inventory selector barriers.
A split selector never releases the predecessor's ranges.

For an initial read budget, pack at most 291 complete 224-byte frames
into each 64 KiB page. This leaves 352 bytes per page for its header
and remaining padding. With a fresh full-page read per page and pages
rounded at each span boundary, the measured sealed spans would take
23 reads and 1,507,328 bytes. Including the active span gives 34 reads
and 2,228,224 bytes *if* it can use the same format. These are geometry
estimates, not a measured improvement. Work still scales with replay
records. A separate cap on pages and records, enforced before append
admission or by a selected base inventory, is needed to bound work as
the member grows.

The first write-side gate is whether body and framing writes fit under
the existing append barrier without adding a read-modify-write of an
already acknowledged framing page. Charge extra submissions, full-page
padding, receipt and selector work, and lost append space. Compare a
64 KiB transfer page with smaller immutable append units if full-page
writes amplify small syncs. Do not infer the durable append frontier
from a digest of write requests in RAM. Reject the design if finding
that frontier needs an additional ordinary `fsync` barrier, or if it
makes the writer slower while merely moving cost out of checkpoint.

[FirstInventoryFramingPages.v](../../proofs/local-root/FirstInventoryFramingPages.v)
checks ordered reduction of PUT, DELETE, and RETIRE; exact ordinal
coverage; refusal without exact evidence; and range retention during
split selection. It assumes complete on-media page authentication. It
does not model framing bytes, cryptography, I/O, or the Linux importer.
The next test must write and reopen real disposable images. Vary read
faults across framing pages and tombstones, wrong member or epoch,
short writes, and cuts on either side of the first inventory selector.
Then measure first-selection work and ordinary mounted `fsync` against
the exact legacy control and matched OpenZFS. This proposal changes no
runtime and makes no foreground worker routing claim.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Private census source | `a67c2149d97119534ead450ad7202cb055f9fd6b` |
| Mounted framing counts and exact reopen | `95bd2a97f2010c23657d42a386acc2eca35572e7de9cdb489a48a910930e6341` |
| Rocq 9.3.0 compile and check | `6c2fee8bf1befdd3f3f8cf1ff9c5a7ba2e86ea7d32943bb65f7638fd4296ca5b` |

#### Separate framing needs a sector-safe append

Six Linux file-image tests exercised a test-only layout that stores
TideFS record headers, footers, and integrity trailers apart from
payload. A reader opened a new file handle at each staged state. It
recovered the old state until a complete first successor selector, and
the new state after that selector. The new state kept the guard,
removed the deleted key, and retired only the old birth of the
replaced key. A complete selector over incomplete framing or an
incomplete receipt failed without falling back to an older generation.
A substituted tombstone with valid record framing also failed the
selected framing digest. Damage to a PUT body that replay had not read
was caught when that body was fetched. These were staged file states,
not power cuts or tests of the Pool importer.

The trial wrote packed 224-byte frames. A new append can share a
sector with previously acknowledged framing, which an exact-range
file write does not protect from a later torn sector write. The
predecessor must stay usable until the publication protocol releases
it. Rounding each independent framing and body append to a sector
boundary avoids this overlap at the tested granularity, but the
ordinary write path often has few records to amortize the padding.

In a separate mounted run, 212 Strict 128 KiB overwrites with `fsync`
reached the first inventory on a 64 MiB disposable regular-file member.
The current writer submitted 562 coalesced appends, each with a zero
stop header. The median was four records per append; the range was one
to 96. This counts successful coalesced append submissions, not user
writes or durability barriers. The test recovered the acknowledged
file and guard after killing the owner.

| Append packing on the same recorded batches | Submitted bytes | Write submissions |
| --- | ---: | ---: |
| Existing interleaved writes, observed | 33,420,274 | 562 |
| Separate framing and body, each rounded to 4 KiB, estimated | 36,278,272 | 1,098 |
| One sector-rounded batch with a 96-byte envelope, estimated | 34,791,424 | 562 |

The first estimate includes a framing envelope of up to 128 bytes per
append and omits the body submission for tombstone-only batches. The
second places framing before payload within a single contiguous append.
The 96-byte envelope takes the place of the old stop header for this
arithmetic only; the new layout still needs a durable stop protocol.
Neither estimate includes device traffic, split I/O, allocator gaps,
inventory data, or any extra receipt or barrier work. The separate
streams add 8.6% in submitted bytes before those costs. A combined
batch adds 4.1% and keeps the original submission count in this trace.
Its framing is contiguous within each batch, not across the whole span.
It cannot use the 34-read estimate for a separate framing area.

Test the combined batch next on disposable media. Use immutable
sector-aligned batches, with a checked framing prefix and a separate
body cursor within each batch, under the existing append barrier.
Charge the reads needed to find and verify each prefix. Require a
member-bound, receipt-selected frontier that cannot confuse stale bytes
with another acknowledged batch. Test a torn append next to an
acknowledged one, both selector cuts, exact cold reopen, and the same
mounted write path before choosing a format. The file-image codec and
diagnostics remain private. Neither qualifies a mounted format,
establishes a latency win, or changes the foreground worker routing.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Private file-image trial | `98e2958a93a9b1c7c42a4a6d859a2874d84dcc51` |
| Six Linux file-image tests | `327ae19282abf5439242de7cfc1ac690560702a8c94e191edb56de04affffe2b` |
| Private mounted write census source | `b62d0238e5f1d72604bf96ae2c2b66102acc97bd` |
| Mounted write census and exact reopen | `4205467bf612a2c9ca421ab51b76b91fd0b1c1616e98530b2da525bb6b2a0334` |

#### A single aligned append preserves the prior batch

A private Linux file-image trial wrote a 96-byte envelope, complete
record framing, stored bodies, and padding in one positioned append.
The next append began in a fresh 4 KiB sector. The reader used a bounded
probe at each batch start and read the rest of the framing when it did
not fit in the probe. It verified the envelope and framing against the
selector and read the final receipt body separately. Each ordinary PUT
body still needed its own integrity check when fetched.

Nine tests passed. A short successor write stopped inside its payload
and left the acknowledged region byte-for-byte unchanged. Reopen chose
the old state before selection, chose the new state after a complete
first selector, and rejected a complete selector over an incomplete
receipt. The trial used staged states on a regular file. It did not
simulate collateral device damage, run the Pool importer, or test a
power cut. Its receipt used production record framing with a fixture
body, not an actual Pool root receipt.

While the selector copies disagree, checking the predecessor selector's
digest alone does not establish that the successor extends the old
records. The reader also checks the observed framing digest and record
frontier at the exact old batch boundary. A fixture replaced an old
guard, recomputed its batch and successor digests, and retained the
correct parent selector reference. The reader refused that split pair.
With only the new selector available, no old selector remained for
that comparison. The writer must preserve the predecessor and must
not repair either copy from an invalid split pair.

[AlignedReplayAppend.v](../../proofs/local-root/AlignedReplayAppend.v)
checks the disjoint sector geometry and the split-prefix rule. The
proof assumes writes stay within their reserved sectors and comparisons
receive exact verified evidence. It does not assert sector atomicity or
verify the implementation.

| Framing scan on the mounted census input | Read submissions | Requested bytes |
| --- | ---: | ---: |
| Current scanner, observed | 10,621 | 2,094,848 |
| Aligned batches, 4 KiB probe plus framing spill, estimated | 825 | 3,091,456 |

The estimate covers the 562 counted appends from the sector census.
They account for 9,349 of the 9,354 records seen by the current scanner.
The remaining records, selectors, receipt bodies, and any reads for
publication or relocation are not included. The estimate trades more
requested bytes for fewer submissions. It is not a measured latency
or device-traffic result.

The fixture used a separate selector to commit the aligned frontier.
Do not add another ordinary sync to carry it. First test whether the
existing member-bound receipt publication can select the exact batch
end, sequence, and framing digest under its current barriers. Its
canonical receipt birth currently names the receipt sequence and
digest, not a physical append frontier. The existing filesystem intent
selector has a physical bound and a prefix digest, but that contract
applies to intent records. Do not reuse it for other record kinds
without verifying its meaning and all readers. A candidate must keep
exact live and cold recovery under the existing selector and receipt
protocol before measuring matched mounted latency and work. Keep this
trial outside the runtime.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Private aligned file-image trial | `2c513f0c76809fc114c7aad9615660ec134bf095` |
| Nine Linux file-image tests | `c83cac624c529b8ae3ccc3e00b664f0c5b283158b9a66d24c5aaf4805c2a85e8` |
| Rocq 9.3.0 compile and check | `968111482556dfa95775aeb66ec9b67bff1ee1ff3e15aa1eaeed60118bc0337c` |

#### The receipt slots can carry an aligned frontier

A private Linux file-image test carried an aligned frontier in the
existing member-bound receipt slots. It used the real witness and
prepared activation code: write the batch and witness, sync once,
verify, write both normal copies, and sync once more. This adds no slot
or barrier to that prepared path in the fixture. The test did not mount
a Pool or exercise the general receipt activation path.

The tagged test choice fits in the current 216-byte encoding. It binds
the Pool and member identities, span generation and digest, aligned
end, framing digest, and exact receipt birth. The fixture takes the
last sequence from that receipt birth. It uses a fixed span and its
own framing reader. It does not derive the frontier from the real
Pool's active span or authenticate an actual Pool root receipt.

In the staged images, the witness alone left the previous receipt
selected while either old normal copy survived. A complete first normal
copy selected the new receipt. The reader refused selected short
framing, a wrong span, and a wrong receipt digest, including when both
normal copies were damaged and only the witness survived. Repair
required verified replay and a fresh comparison of all three slot
bytes. A change to the old normal copy after verification refused
repair without rewriting any slot. All 25 focused image, receipt
wire, and selector tests passed. These were staged file states, not
power cuts or a mounted durability result.

The test encoding and a filesystem intent cannot coexist: they occupy
the same area of the choice. Keep the fixture private. A real format
needs a distinct member-format marker that old imports reject, and a
choice that preserves active intent authority alongside the append
frontier or a carrier where that intent path never applies. Do not
silently turn off native intent publication to make the experiment
fit. Bind an exact final sequence independently if an acknowledging
publication can select a prefix that ends after its canonical receipt.
Before a format decision, exercise the actual mounted writer and cold
importer, including span changes, both selector cuts, exact receipt
placement and readback, and all acknowledgment paths in scope. Count
complete verification work as well as barriers against the legacy
control. The image test establishes no performance gain.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Private receipt-frontier fixture | `eab282f8785fcb51502b9a546bcfd527ce67b13e` |
| 25 focused Linux tests | `167ef8cdcb6355ef1601fac93a82501e2d45bc679f088dbac06f4904940c3081` |

#### Keep the receipt, intent, and append frontier in one choice

An ordinary kernel-native overwrite can select a later intent head
without changing the canonical receipt. The [native append path](../../kmod/src/ordinary/append.rs)
appends data, entry, and head records, then chooses the new intent
under the same receipt. The [userspace FUSE filesystem](../../crates/tidefs-local-filesystem/src/lib.rs)
refuses this raw-singleton sync-write intent fast path and falls back
to the full-root path. The userspace cold reader still has to honor a
selected native intent. The append frontier needs its own final sequence
and exclusive end; neither the canonical receipt nor the intent head
names the last record in every publication.

A second private fixture kept all three identities in a single 344-byte
choice. It reused the full 216-byte receipt and intent choice and added
an 8-byte tag, 88 bytes of frontier fields, and a 32-byte checksum
bound to the Pool and member. It fits at the same three offsets in
separate 4 KiB slots. The fixture used a distinct member marker. It did
not change the production encoder, append path, or slot reader.

The fixture staged two successive intents under one receipt, a covering
receipt that retained the intent, and a clear that changed neither the
covering receipt nor the frontier. For each transition, a witness alone
or a torn first normal left the predecessor selected. A complete first
normal selected the successor. The fixture rejected mismatched intent
bounds and a conflicting successor whose checksum was valid but whose
end did not advance. It used synthetic frontier digests and covering
receipts. These tests checked choice encoding and selection, not replay
of aligned batches or authority to repair a split state. All 17 focused
Linux tests passed, including existing raw-intent, receipt wire, and
selector tests.

A separate real `tidefsctl` run wrote and synced a guard on a disposable
64 MiB mounted raw Pool. A read-only cold import after killing the
owner returned the guard and left the image unchanged. Replacing just
the eight marker bytes on a copy made both read-only and writable cold
imports refuse before mounting, with identical before and after image
hashes. This confirms the existing userspace format fence. It is not
a successful import of the proposed layout or a kernel-native test.

Keep the new format private. The next writer and reader must derive the
choice from the bytes they actually publish and replay, not reconstruct
it from the newest record they find. Use a fresh, explicitly formatted
singleton. Verify the selected span, ordered framing through the exact
frontier, exact receipt birth, and any held intent before exposing the
view or repairing slots. If a covering receipt retains an intent, do
not clear it until the selected filesystem root authenticates its exact
coverage. Test both sides of the first-normal boundary through the cold
importer, including failure that leaves selector copies unchanged. Count
the verification work before claiming parity. Span transitions, native
handoff on the new layout, and matched performance remain open.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Source audit and fixture parent | `d1c93788f50c6aac0aa694784d31a0b2b69074ab` |
| Private choice fixture | `843063ce9724f67d097641d99d3602b83ca3d206` |
| 17 focused Linux tests | `3f9297fea77733a3577a1a8ea6f0c0f3eec47c95b487ed15538613a8ebf30ae2` |
| CLI format-fence binary source | `b62d0238e5f1d72604bf96ae2c2b66102acc97bd` |
| Mounted legacy control and CLI format refusals | `69b0fe3cec197de756587882860de109348874fc6540a6b3c26621cdbfaa8846` |

#### Validate the selected frontier before activating mount labels

A private trial connected the frontier to ordinary Strict FUSE publication
and cold import. It used one fresh 64 MiB regular-file member, the first
raw span, and the existing interleaved record layout. The trial gave the
member a distinct format marker. The 304-byte choice wraps the ordinary
receipt and intent bytes, and binds an exclusive end, last sequence, and
full prefix digest. Its span is fixed by the format gate. The writer
rejects span rollover and does not publish active intents in this trial.

The writer reads the installed prefix to make the choice. The prepared
path checks it again after its existing prepare barrier. Cold import
checks the selected digest, replays to the exact end and sequence, and
checks the canonical receipt by birth through the normal Pool path.
Read-only import does not project the later suffix. Writable import
requires settled receipt copies and a zero stop at the selected end. It
refuses an unresolved suffix rather than truncating records such as a
higher generation reservation. This format does not enable repair.

The first run refused a split choice but changed 33 bytes in the first
label page. The mounted owner activated labels before opening the
writable Store, and its unwind did not restore those exact bytes. The
revised trial checks the experimental member on the retained descriptor
under the same import claim before activating labels. A format-specific
refusal no longer reaches label activation in the tested mounted path.
The ordinary Store check still runs at writable open.

On Linux, two mounted 128 KiB overwrites with `fsync` produced distinct
settled choices. After killing the owner, cold import returned the last
acknowledged bytes and an independent guard. A settled writable cold
import could publish another overwrite and reopen it. Staged image cuts
returned the predecessor with a witness and either two old normals or
one old normal and a torn first normal. A complete first normal returned
the successor. Writable split refusals left the entire image unchanged.
Damage under the selected successor made both modes refuse without
falling back to the older normal. A lone witness also refused.

A separate injection returned `EIO` at the first normal write in the
mounted owner. The application's `fsync` and retry both failed, the
witness advanced, and both normal copies stayed unchanged. Cold
read-only import returned the prior bytes and guard. Writable import
refused without changing the image. The staged copies and injected
system-call error do not simulate device power loss.

Keep this runtime private. Whole-prefix reads in prepare and import make
it a correctness control, not a way to reduce first-inventory work.
The production design needs an authoritative framing digest that does
not reread old payloads on every publication. Preserve the pre-activation
refusal boundary when replacing the verifier. Native intent handoff,
span transitions, split repair, and matched OpenZFS performance remain
open.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Private mounted interleaved trial | `f3453da75439303aa306804e0450709d496dc4dd` |
| Initial label change on writable refusal | `cf71cec6e9feb360a6473208984f99402227acd2a00b447da55acbd210a08132` |
| Mounted Linux cold import and staged cuts | `ced10f47275101f1bdeafddf5fa0049f6c60461d85d988501b440ecf4eff27b7` |
| Mounted Linux first-normal write failure | `e773efada3c9f52770819ffe0a970ce83b57d30da21254740d4072e0ecdf5d42` |

#### Reject the whole-prefix scan on the write path

The interleaved frontier trial took 1.61–2.37 times as long as legacy
TideFS in each of three rotated sets. Both TideFS arms ran the same
uninstrumented binary. Only the format of the fresh member differed.
OpenZFS completed the same application workload faster than either arm
in all three sets. Keep the frontier trial as a recovery control.

Each arm used one client, the same deterministic bytes, and 24 aligned
128 KiB overwrites at offset zero, each followed by `fsync`. The 64 MiB
preallocated regular-file members used the same disposable ext4 backing.
TideFS used Strict FUSE with access times off and stayed in its first
span. The OpenZFS file vdev used `ashift=12`, 128 KiB records, `sync=standard`,
BLAKE3 checksums, and compression and access times off. The VM reported
OpenZFS user tools `2.2.2-0ubuntu9.5`, module `2.4.1-1ubuntu5.1`, and
Linux `7.0.0-44-generic`. All nine arms verified the final overwrite and
an independent guard after clean export and read-only import. This
matches the application and backing file; it does not match usable
capacity, filesystem authentication, or the kernel and userspace paths.

| Arm | Median time for 24 writes and syncs (ms) | Median run p50 `fsync` (ms) | Median run p95 `fsync` (ms) |
| --- | ---: | ---: | ---: |
| Legacy TideFS | 1,555.17 | 53.52 | 134.86 |
| Interleaved frontier | 3,027.83 | 86.73 | 288.54 |
| OpenZFS file vdev | 346.53 | 10.57 | 42.45 |

Guest CPU steal ranged from 27.3% to 36.1% across these short runs.
The numbers describe this workload, not a general performance ranking.
No arm exercised TideFS's first inventory, a crash during the timed
sequence, or a hardware flush failure.

A separate count-only run traced the 24 mounted frontier publications.
Each publication read the proposed prefix, verified the previous prefix,
and checked the proposed prefix again after the prepare barrier. These
passes submitted 2,199 reads for 141,756,009 bytes, about 135.2 MiB for
3 MiB acknowledged. The legacy arm did not enter this verifier. The
count excludes the rest of Store I/O and measures submitted reads, not
physical device traffic. It does not isolate a contribution to latency.
The next candidate must publish from independently bounded framing
rather than re-reading retained payload. Give its append, replay, and
first-inventory verification separate budgets and keep the mounted
refusal and recovery checks.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Private same-binary timing source | `f3453da75439303aa306804e0450709d496dc4dd` |
| Nine rotated Linux runs | `67c7eb86c17bbfb102e7f1d6ad574ed31f4a21afa7036a8a0ff3ab8c7cdd1958` |
| Private mounted census source | `f7cc0b79ab61c46097071ae09bad6e63b6b211cc` |
| Separate Linux read census | `d2131cd136273276f8947ed4e03b3518eb1cddbcca8fc4b61cf8dd69e96f75a9` |

#### Replay the separate framing stream on a mounted Pool

A private trial moved the replay reads to a packed stream without
moving the original records. Each 224-byte row copies the header,
footer, and integrity trailer. The writer chains each row into the
selected digest, starting from the previous in-memory frontier. It
installs the data batch before the framing batch and checks only new
framing rows after the prepare barrier. Cold import checks the selected
chain and uses those rows to rebuild the normal index. Exact receipt
and filesystem reads still check the original records. The format is
limited to the first span of a fresh 64 MiB regular-file member.

Mounted Linux tests reopened the last acknowledged overwrite and an
independent guard after killing the owner. A settled writable import
could publish again. Staged choices recovered the exact predecessor or
successor at the first normal copy. A damaged selected framing row
refused both import modes without changing the image or falling back.
On a separate settled image, damage to the selected file body still
made read-only import refuse at the existing strict root check.

The first injected framing write error returned `EIO` to `fsync`, but
a retry could still select the new receipt. Fencing in the batch flush
closed that route. With the same positioned write fault, `fsync` and
its retry returned `EIO`, all three choices stayed unchanged, and cold
read-only import returned the exact predecessor. Writable import
refused before label activation: the data write had left a suffix
outside the selected frontier. These are staged images and a syscall
fault, not device power-loss tests.

A second nine-arm Linux run repeated the matched 24-write workload on
legacy TideFS, the packed-framing trial, and OpenZFS. All arms reopened
exact bytes after clean export. Median workload times were 1,718 ms,
1,310 ms, and 271 ms, respectively. Within the three rotated sets, the
trial took 0.47–1.07 times the legacy elapsed time and 2.28–8.57 times
the OpenZFS elapsed time. Guest steal ranged from 30.1% to 35.2%.
These short runs do not establish a speedup over legacy or measure the
first inventory.

Keep the runtime private. Successor rows can start inside a sector
that still contains predecessor rows. A failed syscall before writing
any framing bytes does not cover that shared-sector risk. Preserve the
packed stream's bounded delta verification, but put independently
published framing batches in disjoint aligned regions before testing
media tears and connecting the stream to seal and inventory. Native
intent handoff, split repair, and span rollover remain open.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Private mounted separate framing trial | `7c5d135748b953e046454721461897b4efb98e20` |
| Injected error before the flush fence | `3bada4c36c456fc2a766b84b60dc3d40e475dd575e532a2aa4a59f9c507d8529` |
| Cold recovery and staged choice tests | `ddfe8ab622e86e378620615b5c5ad714a109ad4399f433946b4596f87fde906f` |
| Mounted Linux framing write error with fence | `39e44d865750ecdf0212c1008ee38bae5025a34ef6aa768c61842b6775d59233` |
| Nine rotated Linux overwrite runs | `08fa1513ce6b3e7d05053a45fdd7bf8df6fca1f2ef2769b302df70427c8ff87e` |

#### Keep adjacent mounted framing batches in separate pages

The aligned framing trial starts each batch at a fresh 4 KiB boundary.
A page has room for 18 framing rows, with a row count and zero padding.
The receipt choice names the exclusive page end as well as the data end
and last sequence. The chain covers page counts and padding. Prepare
reads back the new pages; cold import reads to the selected page end.
The original object bytes and offsets do not change.

The first short-write test exposed an unaligned retry. The ordinary
`write_all_at` loop completed the rest of the batch from a nonaligned
offset and `fsync` returned success. The revised writer submits each
aligned framing batch once. The existing fence now handles a short
transfer as an uncertain batch. In the repeated test, the lower layer
wrote 1,057 bytes of the successor batch, and `fsync` and retry both
returned `EIO`. The test compared all predecessor framing pages and all
three receipt copies byte for byte. They were unchanged. Read-only
import recovered the previous overwrite and guard. Writable import
refused without changing the image. The settled, staged choice, and
corruption tests also passed.

[AlignedFramingShortWrite.v](../../proofs/local-root/AlignedFramingShortWrite.v)
models a transfer within the submitted range. It proves that a short
transfer keeps the predecessor selected and leaves bytes below the
boundary unchanged. It also checks that selecting the successor
requires a full transfer, prepare, and the first normal copy. The model
and regular-file test do not establish atomic sectors or simulate loss
of a flush after a power cut.

The trial was slower than legacy TideFS in all three pairs of a rotated
24-overwrite run. Every arm reopened the correct bytes after export.
Median workload times were 1,323 ms for legacy, 1,472 ms for aligned
framing, and 380 ms for the OpenZFS file-vdev reference. The aligned arm
ran at 1.02–1.34 times the legacy elapsed time, with 30.9%–34.9% guest
CPU steal across arms. Its selected stream occupied 432 KiB at export
for 1,151–1,157 rows. That is about 1.71 times the space of the same rows
without headers or padding. These counts include bootstrap and export;
they are not device I/O counts or a first-inventory measurement.

Keep this runtime private. Separate the cost of duplicate framing and
padding from append and barrier costs before choosing a production
layout. The first inventory needs to consume the bounded stream without
falling back to the original record scan. Rollover, native intent handoff,
split repair, and hardware failure behavior remain open.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Private mounted aligned framing trial | `449b5b4f47faa19887353e4dfa616125a0e0b824` |
| Short write retried before the fix | `50ee26abc9bb4318778bfaf1bea81ad7f44fdc834c524f243b21a9ba85bf5779` |
| Mounted Linux short transfer with fence | `31e7e03fddbe0e8f7245e6886f7fb9332aab3aa85827b1c62fa8ebc1acbc423a` |
| Mounted cold recovery and staged choice tests | `9ad8aaef38a0535e798319e82c67a041b34f8b028ea4bf123773ab1046786551` |
| Nine rotated Linux overwrite runs | `af59216d6642fe4dcca665876cbffc04688b39ee92a1e78cba77a7bbe36b61c5` |
| Rocq 9.3 compile and kernel check | `e48860f73316a42d574e923cda848bcb6d474abd18fef10499e88630d5a78335` |

#### Measure first inventory with the existing framing layout

The aligned duplicate stream added writes before the first inventory.
A separate trial measured how much of the inventory delay a read-only
change could remove. It let the first online inventory use the same
16 KiB dense-frame window as cold replay. The window stays local to the
scanner, resets between spans, and falls back to an exact read after
failed speculation. The trial leaves record order, exact receipt checks,
index comparison, and the publication barriers unchanged. It adds no
writes, workers, or format changes.

Each arm mounted a fresh 64 MiB regular-file member with Strict FUSE.
The first inventory followed three seals and 212 synced 128 KiB
overwrites. The census counted 8,091 PUT and 1,263 RETIRE records in
both arms, with no DELETE. The window traded about 5.6 MiB of extra
submitted bytes for 9,709 fewer reads. These counts cover the scanner,
not the selector and receipt reads or physical device transfers.

| First-inventory scan | Exact reads | Exact bytes | Window reads | Window bytes |
| --- | ---: | ---: | ---: | ---: |
| Three sealed spans | 6,688 | 1,393,616 | 655 | 5,637,809 |
| Active span | 3,933 | 701,232 | 257 | 2,320,943 |
| Total | 10,621 | 2,094,848 | 912 | 7,958,752 |

In three separate timing pairs, the window shortened the scanner phase
and the inventory-selecting `fsync`. Median scanner time fell from
293.49 ms to 27.19 ms; median `fsync` fell from 808.22 ms to 591.31 ms.
The exact scanner ranged from 43.08 ms to 323.43 ms, and the guest
reported 33.0%–34.2% steal. The census pair went the other way on
`fsync` despite a shorter scan. The result is a directional control
for this workload, not a general latency or OpenZFS comparison. All
eight arms reopened the last acknowledged data and an independent guard
after the owner was killed.

Two more mounted runs changed the first window read result without
writing to the member. A short transfer with a damaged buffer retried
the exact header and selected the inventory. A full transfer with a
bad header returned `EIO` and left both span selectors unchanged. Both
runs recovered the last acknowledged overwrite and guard. The existing
[window model](../../proofs/local-root/ColdRawFramingWindow.v) still
checks exact slices and fallback under stable reads. It neither models
these transport faults nor changes the publisher's validation duties.

Keep the trial private. Use it as the first-inventory control when
pricing a new layout, not the scattered exact scanner alone. A new
layout should reduce both read submissions and overfetch without
slowing ordinary publication. Test the window's byte cost on sparse
runs and less noisy backing media before considering it for delivery.
The separate framing stream has not yet supplied the first inventory.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Private same-binary online window trial | `f5fc5316370f9f19049212be1767cb97b06366b0` |
| Separate first-inventory read census | `c3a24cc0864ea1f7cfb10a132793537931371fc68f260379fc3883e57dffe33f` |
| Six rotated Linux timings | `cc68dba4b42df0478f58a2e9cc01b75ba9833509ebe01e1c0512f9639a0e6f2a` |
| Mounted window faults and cold recovery | `cae64a5d37f7d45ed40fdb9a71a5e5bedd9231cbfc0e51d1a0e85f9c5de8a1f5` |


#### Separate first inventory replay from the surrounding sync

A live owner has an index and birth history before the first inventory.
That state is a proposal, not proof of what persisted. A serial seal
writes the span descriptor and an empty successor header. Its selectors
bind the sealed bounds, not the contents of the records inside. The
first inventory can make earlier retirement records unreachable, so
`install_raw_checkpoint` crosses a predecessor barrier and rebuilds the
index from the member before installing the inventory. It checks the
live stop, span choice, canonical receipt choice and exact receipt. It
compares the rebuilt index, history, retirement state, sequence, and
intent shadow with the live state. Reading PUT framing does not verify
the entire PUT body. Retained bodies that move are verified separately,
and the owner reads the installed copies back before moving the span
selectors. A cache or an earlier seal cannot replace these observations
on the current format.

A follow-up traced Store installation and the surrounding `fsync()` on
six disposable 64 MiB Linux 7.0.0-44 regular-file members. Three runs
per arm rotated the exact and 16 KiB scanners. Each first inventory
followed three serial seals and 212 synced 128 KiB overwrites. Each
inventory encoded 35,699–36,155 bytes and moved 626–634 retained records.
All six runs recovered the last acknowledged overwrite and an independent
guard after the owner was killed. This is a settled process cut, not a
staged inventory cut, scrub result, or power-loss test.

| Median traced wall interval | Exact reads | 16 KiB window |
| --- | ---: | ---: |
| Fresh framing scan | 41.78 ms | 25.68 ms |
| Entire predecessor check, including scan | 45.33 ms | 28.78 ms |
| Stage retained copies | 15.86 ms | 12.22 ms |
| Stage, verify and select inventory | 15.87 ms | 32.54 ms |
| Instrumented Store installation phases | 76.78 ms | 75.59 ms |
| First inventory `fsync()` | 586.00 ms | 762.77 ms |

The window shortened the scan in each pair. The scanner submitted
911–915 reads instead of 10,611–10,627, but read about 7.95 MB instead of
2.09 MB. The exact scan accounted for 7.1–13.1% of the corresponding
`fsync()` elapsed time. The larger remainder was outside the measured
Store installation phases. It has not been attributed to planning,
retirement verification, the filesystem commit, or scheduling. The
instrumented runs measured 26.9–35.5% guest CPU steal. Their end-to-end
median moved against the window, unlike the earlier uncounted timing.
Neither small series qualifies a latency change.

Before adding durable framing to accelerate this event, measure the
Pool and filesystem phases on the same request timeline. Separate
retirement nomination, inventory projection and placement verification
from the file commit, Store install and final reply. Count repeated
successful work and refusals as well as time. A new layout still needs
an independent, member-bound predecessor check before it can replace the
scan. It must also pay for producing that evidence on the preceding
writes. Test the complete write-to-inventory cycle against both existing
scanners and an application-matched OpenZFS run. OpenZFS need not have
an equivalent internal event. Include a short read, an invalid sealed
record, an inventory selection cut, and a retained read pin. Do not
promote a faster scanner on its phase timing alone.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Private phase counters | `3d4f5fbf63250599b33e1af5c3c126065842f110` |
| Linux CLI | `b9acd7974693efabfe1a811f4805226b5f4563c741bae83ae96363a451605047` |
| Guest driver | `5c00701b3ce2b52f32b6fbfc41c0c7b8b1f4b8e12d236f4524edf171e48abe9e` |
| Six rotated runs | `0f325aef51679af7d867de81f077539a72b4a5b412526529b78ab3772c198314` |


#### Move optional retirement off the completed file sync

The request trace places first inventory retirement **after the file's
final barrier and before its FUSE reply**. `sync_open_handle` calls
`scoped_file_change_locked`, which runs `sync_inode` under the mounted
owner. On success it can call `serve_raw_file_checkpoint` before
returning. That hook lets a continuous writer give maintenance a turn
without waiting for an idle interval. It does not determine the result
of the completed file sync. An uncertain retirement can still fence
later mutations. The hook runs on the same thread, even though it calls
into the idle reclaim code.

Two traced Linux requests reproduced the first inventory after three
seals and 212 synced overwrites on fresh 64 MiB disposable members.
The fixture matched callback request ID, thread and time ranges to the
application syscall. Each inventory ran inside that `fsync()`, with no
second thread or later write responsible for the install. Both cold
read-only reopens after owner termination returned the exact last
acknowledged overwrite and independent guard.

| Traced elapsed interval | Exact scanner | 16 KiB window |
| --- | ---: | ---: |
| Application `fsync()` | 1,480.7 ms | 729.8 ms |
| Adapter preflush | 4.4 ms | 4.1 ms |
| Filesystem `sync_inode`, including its final barrier | 578.6 ms | 61.9 ms |
| Pool Runtime retirement checkpoint | 895.8 ms | 661.9 ms |
| └ Nominate from authenticated history | 280.2 ms | 150.9 ms |
| └ Plan and check retirement | 284.2 ms | 431.5 ms |
|   └ Verify proposed omissions | 256.8 ms | 403.0 ms |
| └ Install inventory in the Store | 325.1 ms | 72.7 ms |
|   └ Fresh framing scan | 96.2 ms | 33.5 ms |

These intervals nest; do not sum the entire table. The two plans checked
2,643 and 2,647 omissions. Within each traced request, nomination and
omission checks together exceeded the framing scan. The amounts are wall
time, including scheduling; the measured CPU steal was 33.9–35.3% over
the workloads. One run per arm cannot establish a speedup or predict an
untraced tail. Neither arm changes behavior, and neither is a new
performance or crash-cut qualification.

For the mounted singleton, test handing the optional post-sync turn to
the existing retirement scheduler after the reply. Do not add a per-mount
I/O executor. The Pool keeps one bounded pending request for a maintenance
turn, not a preapproved list of omissions. The scheduler reacquires the
owner, checks the current receipt, allocation frontier, read pins and
retained roots, then invokes the existing nomination and publication path.
Keep the current retirement pipeline separate from foreground WRITE and
keep the Pool as the only authority for geometry and recovery. Do not
move work whose result decides the sync, including the synced-truncate
handoff, on the strength of this trace.

Bound foreground debt as well as maintenance work. Admit another write
only from settled credit that excludes the maintenance reserve. When it
cannot fit, stop that admission before it changes the inode, append tail,
or selector. Use an existing pressure turn or park the request outside
the owner. Give the retirement turn a route to run under a continuous
writer; a policy that needs quiet time can strand both the writer and the
reserve. Once a turn stages media, preserve the current fence on an
uncertain outcome. Do not reuse stale nomination evidence on retry.

Hold the retirement path before its first member operation. Verify that
an already durable `fsync()` returns, an ordinary disjoint read progresses,
and a funded write makes progress until its reservation runs out. A write
that needs the next window must not return success on the old reserve.
Exercise continuous foreground traffic, cancellation and repeated
low-space cycles. Cut after reply but before inventory, then on both
sides of first inventory selection. Recover the exact acknowledged bytes
and retained view, and resume allocation without a phantom credit. Count
latency through subsequent writes and drain, including stalls moved to
admission. Compare with the existing synchronous hook and the same
application workload on OpenZFS. If only the `fsync()` sample gets faster,
keep this prototype private.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Private request trace | `4609d8784977b760129669f96e076f63a13d859e` |
| Linux CLI | `9ff3c1853b2b643c135b0bd6fa99d08d2631b7bd60e1b9a00551b3b977419b93` |
| Guest driver | `dc31d8ee259ea9581c721583fe02b56a353ffb4aa89c0e8f7f2f7c2c9e7251ec` |
| Two mounted request traces | `410630830e5a53cb52c9d3b0a32d1692c74631d3ef53e8f00d1c57b567b84ad5` |

#### Require a reclaim turn under sustained foreground demand

**Keep the credit-only deferral probe off `master`.** A disposable Linux
FUSE run returned the file's sync reply without installing the first
inventory, but the probe did not bound how long the retirement could wait.
The existing mounted reclaim service uses `tick_if_idle`, which skips the
cycle while the FUSE session's dispatch demand flag is set. Its idle poll
is not an admission guarantee. A wake alone would still leave the service
behind the same demand check. Reclaim and foreground operations also share
the Pool owner; dispatching reclaim elsewhere does not remove that lock.

The private probe skipped only the optional post-sync hook for the mounted
root on a raw singleton. It did so while the Pool's ordinary append-credit
estimate was at least 512 KiB. That threshold was a probe, not a reservation
or a space grant. No write-admission, reserve, synced-truncate, selector, or
wire-format code changed. A test gate held the existing mounted reclaim
service before owner acquisition; it did not hold an in-flight install.

On fresh 64 MiB direct-file members, both fixed-work arms made 226 synced
128 KiB overwrites at the same offset. With the optional hook active, the
first inventory was selected on overwrite 212. With deferral active,
`fsync()` returned at overwrite 212 while the member still selected serial
generation 4. An independent guard read and 14 more synced overwrites
completed with the service held. A fourth serial seal was selected, but no
inventory until the service was released. The guard read was an application
observation after a cache-eviction hint, not a traced FUSE request or proof
of read progress during a mutating install.

| Fixed-work observation | Inline hook | Deferred, service held |
| --- | ---: | ---: |
| Synced overwrites | 226 | 226 |
| Writes plus syncs | 29.66 s | 42.48 s |
| Additional first-inventory wait | None | 0.83 s |
| Selected inventory size | 36,041 B | 44,021 B |
| Cold exact overwrite and guard; scrub | Pass | Pass |

Both arms reopened read-only after owner kill. A separate cut killed the
owner after the first deferred reply and before release. It recovered the
exact acknowledged overwrite and guard with no inventory selected. A
longer held-service run reached 260 overwrites and installed the inventory
only after release. Neither held-service run hit the low-credit fallback.
The sample shows that debt can grow despite a valid credit floor. It does
not show natural scheduler starvation, pressure admission, or a performance
regression at equal scheduling; there was one fixed-work sample per arm,
about 34% guest steal, intentional holding, and no new OpenZFS run.

For the next probe, coalesce demand into one Pool-local pending turn with
a finite foreground allowance. At a clean owner boundary, eligibility
must depend on that allowance or exact admission pressure, not on a lull
in FUSE traffic. Ordinary writes still need exact admission from settled
credit; the allowance controls scheduling and cannot grant bytes. When
exhausted, the next mutation must wait for the existing reclaim authority
or receive its existing error before mutation. Keep the existing selector,
read pins, fences, and synced-truncate handoff. Revalidate under the owner
when starting the turn rather than carrying an omission plan across replies.
Test the turn under a continuously ready native writer without an artificial
idle period. Then re-run the held-service and cold cuts, measure the
pressure path and final drain, and compare the fixed application workload
with OpenZFS before changing the default path.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Private same-binary probe | `2f9da6647a9aaebd85ec51a3546b3b4bfa2b216f` |
| Linux CLI | `984081c6c906053f3f9840050ca4e81bd1be57ec10354a8fad318cd5a5ceba18` |
| Fixed-work driver | `296f098b72dade09bc5595b077bdc425f18e1e1397fb7bb58b939ead68b2aa6d` |
| Inline, 226 overwrites | `8784c9055d24e9e6a622032d2189a3e4f4d2a145971421f1f79a70d869bf85c8` |
| Deferred, 226 overwrites | `f9c8875ead3d8ed28c27dcbfd6613aaf8754a4230c40da02f619d78b18104318` |
| Cut before first inventory | `8166441bf8b7120ce4978e562c7b1fd7dd8d375146b0c198ed34104cd01fda5c` |

#### A forced reclaim turn moves the stall to write admission

**Keep the bounded probe off `master`.** A two-write allowance gave the
existing reclaim path a turn under sustained writes. It did not lower
end-to-end latency demonstrably. The write that consumed the turn took
up to 2.44 s in the timed runs.

The private probe covered the first serial-to-inventory transition on a
standalone raw singleton root with no attached child or file grant. The
first eligible sync left one volatile Pool obligation after its final
barrier. Two accepted nonempty writes consumed the allowance; a failed
write could not consume it. Before the third write could acquire a permit,
the owner settled any prior dirty prefix and ran the existing bounded
reclaim turn. This foreground backstop needed neither an idle tick nor a
new executor. It stopped using the allowance after the turn. The regular
admission path still priced the incoming write. An attempted turn did not
count as installed inventory or make additional space available.

With the idle service held before owner acquisition, the sync after write
212 returned on serial generation 4. FUSE recorded new READ requests for
the independent guard, and the application read the exact bytes before
release. The next two writes completed under existing space admission.
Write 215 selected the first inventory in both the held run and the run
with the service enabled. An additional burst omitted the syncs on writes
213 and 214; write 215 still forced the turn for the prior dirty prefix.
The three complete runs reopened byte-exact after owner termination and
passed scrub. A separate kill after the deferred reply and before the
turn recovered the exact overwrite and guard with no inventory selected.
The test establishes the forced *attempt* under demand, not that an idle
worker wins a turn or that reads proceed during a mutating install.

| Fixed workload, two runs per arm | Inline hook | Bounded handoff | OpenZFS |
| --- | ---: | ---: | ---: |
| 226 writes and syncs, plus outstanding checkpoint or `zpool sync` | 33.66, 36.38 s | 37.23, 33.85 s | 4.13, 5.43 s |
| `fsync()` after write 212 | 1,090, 1,045 ms | 608, 211 ms | 14, 9 ms |
| `write()` 215, excluding its `fsync()` | 1.9, 46.4 ms | 296, 2,437 ms | 0.086, 0.102 ms |

The timed TideFS arms ran the same binary and held the idle service to
isolate the hook and forced turn. Neither required a first-inventory
drain after the loop. Each run used a fresh 64 MiB image on the same guest
filesystem. TideFS used a direct file; OpenZFS used a loop device and
its native mount. The application wrote the same offsets and bytes and
synced each overwrite. It did not match the physical work or force
OpenZFS to perform analogous inventory retirement. Guest steal ranged
from 33% to 36%. Both OpenZFS runs passed scrub and exact export/import;
this is not the same crash cut as TideFS owner termination. This sample
shows latency moving into write admission, not a population-wide speedup
or regression for TideFS versus its inline control.

Rocq checked the allowance and credit rules in an abstract single-owner
model. In that model, a no-progress turn leaves settled credit unchanged,
and an uncertain turn fences new admission. These are not proofs of the
Rust code, real pressure refusal, or a mid-install failure. Further
scheduler changes should wait until the exclusive work is smaller. First
measure steady-state root publication separately from inventory work, and
separate exact retirement evidence gathering from the mutating install.
Preserve the checks, then test whether the bounded owner turn becomes
short enough to keep it out of both syscall tails.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Private same-binary probe | `e717f74d00c3831ed54e82536762f7cb17286695` |
| Linux CLI | `8ceab2f510bf627ff54d3db5f1ea72fadd9f7f279e26a2856e7bd8abcfa48be1` |
| Timed workload driver | `1e1a07a11d2288f5ee7f8d85b15c56f5d007cd35c99ac58324a14402d0803997` |
| Bounds and credit model | `785578e06e0786e05c054bcacf79fe253b722c09eb4f986ac803b099c52009b0` |
| Kill before turn | `73b796aa04f0e6cbd61a1cd893646ce94ed4d72daffe53c95859efafaa62964c` |
| Burst with unsynced prefix | `bc6f5957d4fb0cb4e29190374b3f6462874c9ddc2a967802ab7c6ba556e2823e` |
| Idle service enabled | `ded9f47b40e6b2571f52dc824b304c408d8243467e695b6875c170bf348908dc` |

#### Measure reclaim page checks on syncs without inventory changes

**Ordinary file sync spends more time on reclaim pages than on its
final barrier.** Two deeper request traces put 35–42% of measured
application `fsync()` time in checks of the selected reclaim pages while
preparing the next queue. Encoding the successor queue took under 1%.
The commit tail also drained the reclaim queue on about one in ten of
these requests. Deferring the first inventory cannot remove either cost.

The fixture made 226 synced 128 KiB overwrites at one offset on each
fresh 64 MiB direct-file singleton. It paired the application syscall
window with the FUSE request ID and checked that the component spans
nested on the same thread. Production reclaim stayed enabled. Each trace
excluded three serial span seals and the first inventory, using selector
state and an install marker instead of disabling those paths. Each trace
retained 208 syncs before the inventory and 14 after it. This is a fixed
single-file workload, not a long-run result from an aged Pool.

| Non-inventory request measure | Deep trace 1 | Deep trace 2 |
| --- | ---: | ---: |
| Application `fsync()` time, sum of 222 calls | 22.30 s | 23.93 s |
| Adapter preflush | 14.7% | 15.1% |
| Prepare queue for the checkpoint | 42.6% | 35.8% |
| └ Check selected pages for that preparation | 41.8% | 34.6% |
| └ Encode successor queue for that preparation | 0.4% | 0.6% |
| Publish the combined filesystem checkpoint | 19.6% | 15.1% |
| Drain the reclaim queue in the commit tail | 16.2% | 28.6% |
| Final file sync barrier or selector verification | 0.4% | 0.3% |
| Selected page checks during checkpoint preparation | 44,593 | 44,232 |
| Additional page checks inside tail drain | 12,028 | 11,442 |

Percentages are sums divided by application syscall time; nested rows
are not additive. Each page check counts one strict logical page lookup
with its receipt, not a device syscall or a unique physical read.
`pending_checkpoint` loads the selected index. `encode_paged` calls
`read_page` for each indexed page before deciding which page bytes can be
reused. The commit tail can invoke the same machinery through a separate
maintenance transaction. In both traces, the standalone predecessor
manifest load, successor manifest construction, and post-publication
filesystem-root readback each took less than 1% of total sync time.

The initial attribution batch included a same-binary control without
trace output and an application-matched OpenZFS control. With trace
output off, the 226-iteration workload took 27.30 and 29.29 s. OpenZFS
on loop-backed files on the same guest filesystem took 4.83 and 4.69 s
including `zpool sync`. The six TideFS runs passed exact cold reopen
after owner termination and scrub. Both OpenZFS runs passed export/import
and scrub, which does not duplicate the TideFS crash cut. Guest steal
was 31–35% across the comparison. These controls describe the workload
gap; they are not a performance qualification for instrumentation or a
proposed redesign.

**Deduplication alone leaves checkpoint preparation unchanged.** None
of the selected-page checks repeated within that phase. In two further
runs, the trace grouped successful reads by exact page key, receipt
generation, and the indexed payload and receipt locations. It captured
those identities after each existing strict read without reading the
member again. The trace also recorded the selected Pool root generation
and reclaim index for each pass. It discarded identities between FUSE
requests and used the same inventory and seal exclusions as above.

| Non-inventory page observations | Census 1 | Census 2 |
| --- | ---: | ---: |
| Checkpoint preparation | 44,419 | 44,186 |
| Repeated identities within checkpoint preparation | 0 | 0 |
| Commit-tail drains | 11,980 | 11,886 |
| └ Repeated identity anywhere earlier in the request | 11,812 | 11,719 |
| └ Repeated identity under the same Pool root and reclaim index | 5,990 | 5,943 |

Both runs recovered the exact last acknowledged file and unrelated guard
after owner termination. Both passed scrub. Neither was a timing control.
The broader repeat count covers 21% of all page checks in each run. The
same-root and same-index count covers 11%. These are ceilings on duplicate
observations, not measured savings or permission to skip a media check.
Both runs had 24 drains with two passes each. The drain checks durable
obligations before attempting object handoff, then can check the same
selected queue again when preparing to remove completed obligations.
Receipt, placement, and selected reference equality do not establish
that media stayed readable between those checks.

Preserve [file-sync damage refusal](#preserve-file-sync-damage-refusal).
Packing fewer pages did not consistently improve the previous mounted
comparison. The [posted read wave](../../validation/performance/hosted-singleton/HOSTED-RAW-PREFIX.md#park-reclaim-verification-without-publishing-on-the-read-service)
qualified progress and failure handling on another carrier without
improving elapsed time. Changing only dirty ranges or scheduling the
same page checks elsewhere does not remove the need to observe selected
pages under the current contract.

**Coalescing does not justify a new reader for this path.** Two more
mounted runs recorded the offsets and lengths requested by the existing
positioned-read API. Each strict page check made three requests: read
the receipt, read the page, then reread the receipt. Before the first
inventory, ordinary checkpoint preparation issued 131,160 and 130,068
page-related requests, transferring 58.75 and 58.31 MB of framed bytes.
Reading the index added 829 requests and 1.74 MB in each run. These are
API requests and requested bytes, not a census of storage-device I/O.

For each selected-page pass, the offline simulation grouped first
receipts, page bodies, and confirming receipts into separate bands. It
sorted by member offset within each band. It joined adjacent ranges
within the stated gap and window bounds. It did not reuse bytes across
bands, passes, or `fsync()` calls. The simulation assumes all positions
are known before each band; it does not qualify reordered observations
for production or account for validation, buffer staging, or retries.

| Merge rule | Requests saved before inventory | Bytes before inventory | Requests saved after inventory | Bytes after inventory |
| --- | ---: | ---: | ---: | ---: |
| Adjacent only, at most 4 KiB | 0% | 1.00× | 19–20% | 1.00× |
| Up to 512 B gap, at most 16 KiB | 26–27% | 1.23–1.24× | 52–53% | 1.26× |
| Up to 4 KiB gap, at most 32 KiB | 52–53% | 2.32–2.35× | 76–78% | 2.36–2.39× |

The table covers checkpoint preparation only. Each run contributed 208
ordinary requests before inventory and 14 after. The 512 B rule left a
median of 511–527 windows per pre-inventory pass. Tail drains had a
similar pre-inventory trade-off: 25% fewer requests for 22–23% more
bytes. The standalone seal and inventory-transition samples also saved
nothing by joining only adjacent ranges. The small after-inventory
sample does not establish how locality changes on an aged Pool. Both
runs passed exact cold reopen after owner termination and scrub. The
observer did not change read order or execute the simulated windows.

Keep the strict reader. Do not trade wider reads and a more complicated
publisher for savings that depend on the layout after compaction. Use
the separate [overwrite and reuse design](#specify-the-complete-overwrite-and-reuse-cycle)
to bound how much selected metadata an overwrite must verify and how
much space it can retire. A successor must still prove damage refusal,
exact replay, and full-workload gains against matched OpenZFS.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Private coarse trace | `84e3bec65df70bd29189c80298b9ab09fa2f7c05` |
| Private deep trace | `109ac91262e613e388b5515fdede887fe914558f` |
| Deep-trace Linux CLI | `f6cc075029cacc0ef480427cdb52bf79b80309e9112f1f36b41bb4e0331ced4f` |
| Guest driver | `a3563c392b4fd23e1555a3fa56c3802bc874c9da92fa5d8cf652823a3f2cae57` |
| Deep trace 1 | `a8bed7bf8fe4242f94e90894e8f0a84b5865cc00ecaacf2682f96fca04a86aad` |
| Deep trace 2 | `62e49b0f9216e459fe42931e076dbf3453089fc34b8438d937617f4dea1fabde` |
| Private page census | `50a93631fa1a8223cfdfa507c4b563533fbba09f` |
| Census Linux CLI | `05b5fda4273083722841d31301b36cfd7535d8267f39c436a5be332995033d33` |
| Census guest driver | `385c890f33371032ee4fca092373b53d580b84410ee686d8c1fc72e9d1724736` |
| Census 1 | `c4412faffa17e0eada53d1a7a7ec49271cb36af741ec45dbde8966eed3c823f7` |
| Census 2 | `a90d7e3caea5a38c6751e183d2adb82dbb89f5b381d6b1aada898fa0f14f8922` |
| Private positioned-read trace | `74b782c0a910f8d62791b990aca60678b1850ac9` |
| Positioned-read Linux CLI | `348be890b683a0be0b320d2fb20e27080d2315c958615b03ede75045e41e8ee8` |
| Positioned-read guest driver | `5b42a3eab3774a5add90c2365282297fa32b331f572ae4095e7c65874ae67d57` |
| Window simulator | `3da1ee341b68b54d1d1d85b1c74b766391133cc18e40013086bdcd1c747427f7` |
| Positioned-read trace 1 | `b4c7d3c17d09190010fdfc6ce7d1da0c996faa8179fd3f92f3946db40726197a` |
| Positioned-read trace 2 | `43ccd953cbef5fd229ff511727d0b4e75570fc60dee56f28445bce10ec8ba2a6` |

#### Reuse exact verification within a native namespace transaction

The native same-directory durable rename pays for an authenticated
predecessor and successor, not only a directory edit. In the 32-file
matched workload, the two full walks take roughly 1.5 s of 2.25 s for
544 operations even with the member mostly in cache. Roughly 200,000
record digest pairs are evaluated per run. A faster digest can help
bound this cost but cannot bring a roughly fivefold deficit to parity.
Instead, make the unit of repeated work the verified dependency, not
an entire independently rebuilt namespace. Do not change the durable
operation, the acknowledgment point, or cold reader requirements.

First candidate: for a non-rotating same-directory rename without
replacement, pending content or manifest paging, retain the exact
predecessor verification under the existing exclusive member and I/O
lock. Build an indexed account of all verified dependencies, including
placement receipts, checked raw address and extent, record identity and
both exact digests. Plan the successor from the checked state. Verify
changed dependencies against the exact selected on-media successor;
for unchanged ones, require the same authenticated reference and exact
placement/custody. First retain the on-media verification of unchanged
bodies and reuse only their decoded data and proven local invariants.
A cached parse cannot excuse a bad footer, changed placement, changed
payload, or failure of a lower read. Sharing across the two walks or
across transactions must not promise a stable medium that the reader
does not own. Keep the existing verifier for unsupported shapes and at
cold admission. No optional cache failure can create a fast success.

Measure the dependency inventory and the residual number of raw digests.
If unchanged raw verification still dominates, do not remove it based
on the live lock alone. A later proposal would need a scoped storage
contract for verified unchanged extents and an explicit result for
corruption between check and acknowledgment. An epoch, unchanged index,
or matching checksum in memory is not such a contract. Root discovery,
selection, raw synchronization, exact append readback and barriers must
remain independent evidence. Rotation, cleanup, growth and depot stalls
must revoke evidence rather than let it grow with transaction count.
Charge retained state to the mount, including stale-state invalidation
and double buffering; at scale a large namespace or many active mounts
must fall back before an unchecked memory or lock hold.

Reject a candidate on a newly accepted damaged changed or unchanged
record, stale placement after rotation, corruption surfaced only by a
cold reader, native/FUSE state disagreement, or any missing clean and
unclean transition. Test the current complete warm path with matched
OpenZFS, exact reads across cuts and the same mutation while off-path
records or selected receipt copies are damaged. Report throughput, p95,
residency, and lower-device work. A faster in-kernel phase is not the
M3 result; if per-operation work still grows with untouched file count
or equal-guarantee mounted performance still misses the required gate,
reopen the design rather than extending it to richer mutation paths.

#### Price the shared native mutation on the full row

The [whole-row native probes](../../validation/ordinary-native-vfs/README.md#measure-native-mutation-phases-across-the-whole-row)
show why a rename-local optimization or a flush-count change alone
cannot address tree-copy and cleanup. The signed package took 90.36 s
versus ext4's 3.46 s on the correctness fixture; this is not an
equal-durability reference. The diagnostic measured 42.148 s in plan and
31.753 s in installed readback. On this run, even removing those two
phases entirely would leave 14.072 s in publication. Conversely, removing
publication would leave 73.901 s in those phases. Neither number is a
physical performance floor or a prediction of a redesigned path.

Follow `plan_mutation` and `verify_published` separately. The former
resolves the selected authenticated root, verifies its envelope and
plans from that checked view. The latter resolves the selected
successor from the read-back index, verifies its envelope, and installs
its namespace and writer. The operations share these phases. They do
not share the same logical change: a grow changes the selected size and
layout; create adds an inode and name; remove may detach a live inode
and must preserve reachability until its guard is released. Treat
rename as a control, not a workload substitute. The independent
userspace singleton `sync` predecessor-read work is a different
carrier and does not address these native phases by itself.

The [nested measurement](../../validation/ordinary-native-vfs/README.md#separate-the-envelope-namespace-and-rotation-costs)
places 54.224 s in namespace loading: 25.865 s before selection and
28.359 s after. Within those loads, final graph consistency took 0.068 s
in total. Manifest check was 2.655 s outside namespace loading, within
the envelopes. Keep payload checksum, layout and placement work in
scope: `namespace::load` reads selected inode and directory frames,
checks pages and reloads file layouts and content with bounded resident
reuse. The final consistency helper is not the expensive part. First
separate those frame reads and file-content admission, count member
reads and bytes on both sides, and compare the current full check with
a canonical physical representation that reduces independent frames
without skipping required observations. The same trace places 17.937 s
before the final graph check and 36.219 s after its return. A plan aimed
only at inode and directory records leaves the larger post-check span
untouched. Price layouts and body placement together: a warm cached
body is bound to the exact selected record and does not eliminate the
fresh layout and receipt observations. The prior adjacent-read trial
covers small metadata pairs, not this whole namespace route. The
[exact-package fault row](../../validation/ordinary-native-vfs/README.md#warm-body-does-not-authorize-stale-file-layout-or-placement)
now excludes reusing a layout or receipt verdict based on a warm body:
damage to either rejected the unrelated rename even when the file's
contents were resident. Damage to the resident body alone did not
reject that warm rename but rejected cold admission. A no-format-change
alternative may schedule the same required reads in bounded windows
under the held root. Such a schedule must parse only checked ranges,
keep work and buffers bounded, and preserve the selected error before
and after publication rather than accepting a deferred scrub.

[Read-window pricing on the pinned row](../../validation/ordinary-native-vfs/README.md#price-native-read-windows-against-full-mutations)
found substantial overlap between the byte ranges requested by two header
reads and two small-frame reads per layout. But all member-read calls
were only 8% of the sampled mutation time, the body-placement requests
had less useful locality, and 64 KiB windows barely improved on 4 KiB.
Do not choose a larger gather buffer or a scan scheduler as the next
standalone optimization. First identify what the same checked bytes cost
to authenticate and decode, and distinguish repeated work on a single
observation from the necessary fresh checks on either side of publication.
The earlier rotation result remains separate; neither estimate prices
rotation under a new representation.

[Kernel CPU samples](../../validation/ordinary-native-vfs/README.md#identify-native-validation-compute)
identify the work more narrowly: BLAKE3 compression is 66.0% of the
samples within recognized mutation frames; repeated context derivation
is observed but only a small fraction of that. Preserve all bytes and
fault observations first. The smallest candidate is native parity with
the existing userspace integrity construction: derive each fixed public
context once, and fork exactly the shared 60-byte production prefix.
Feed the original payload to the payload branch, then its actual digest,
header, payload and footer to the record branch in their existing order.
Keep the checksum, receipt digest and graph binding independent. This
is not a packed format, cache of validated storage or substitute for
fresh verification. It requires exact transcript equality with the old
engine and userspace for both record domains, sizes at block/chunk
boundaries and streaming splits. Keep kernel stack/working memory
bounded; if the full mounted row does not improve repeatably, do not
land it as a performance change. Even a useful implementation needs a
separate design decision about how many independent transcripts the
foreground should check, and how to reduce rotation without weakening
recovery. Greater throughput from the same checks may help cheap
hardware but does not reduce serial read-set growth at scale.

Eighteen rotations took 7.899 s of publication time, with a 0.784 s
maximum. Treat rotation as a second cost, not a cheap constant per
mutation. Its separately approved capacity work must still preserve
selected history, reader pins, receipt coverage and the refill floor.
Even removing the measured namespace load and those rotations entirely
would leave 28.896 s of this diagnostic row. That subtraction only
shows why neither change alone is a credible whole-row plan; it is
not a predicted latency or a hardware limit.
Retaining a checked logical view alone cannot substitute for rereading
metadata that must still fail closed after an independent live fault.
Moving full verification to mount or scrub alone would change that
contract. Preserve immutable placement identity, reader pins and
receipt coverage before proposing any way to share results between
phases. No second metadata authority or unbounded replay tail.

Reject the design if measured publication and verification still exceed
the comparator budget, if space and outstanding retirement grow with
repeated complete copy-and-cleanup cycles rather than the live set, or
if native and FUSE cannot reopen the same selected graph. The first
complete experiment should cover grow/create/remove on a mounted
native Pool, with off-path damage, stale location reuse, open-unlinked
files and cuts before witness, between witness and normal copies, and
after reply. Keep the pinned full row and an equal-acknowledgment
comparator, and report clean reopen and bytes/names alongside time and
space. A phase count or a faster single rename is not acceptance.

The [request-width screen](../../validation/ordinary-native-vfs/README.md#screen-native-eof-write-width-against-the-full-row)
puts only about 16 seconds of observed copy-growth residence within reach
of even a one-publication-per-copy shortcut. Small writes from the seed
program do not combine when the accepted length limit rises. Do not use a
wider byte limit as the standalone fix. Price the common work in create,
grow and removal as well as a shared append prefix; keep the observed
failure and recovery boundaries in every case.

#### Price contiguous native growth against the existing selector

**Trial design, not enabled.** Native
[`tidefs_ordinary_grow`](../../crates/tidefs-kmod-posix-vfs/ordinary_mount.rs)
still selects a new full filesystem root for each accepted extension. The
ordinary overwrite path already has a separate, exact selected-prefix
bound under the same Pool authority. Its readers require every range to
fit an allocated predecessor extent; the native fold stages a
single existing extent. Neither reinterpreting those records beyond EOF
nor turning on the older generic userspace replay establishes a safe fold.

Test a distinct shared append entry under the existing selected interval
and coverage digest, not a second selector or a new interpretation of an
overwrite. For the first trial, admit only a dense regular-file extension
at the current EOF, with one inode incarnation and one authenticated base
for the whole prefix. Bind the base data version, predecessor EOF, exact
payload, and resulting size and timestamps. Each row starts at the EOF
derived from the preceding selected rows. Check the end before emitting
an entry or a successful byte count. Both native and FUSE cold readers
must reject a selected hole, duplicate, wrong base, wrong payload or
out-of-order row without repairing the member. An unselected damaged
suffix is irrelevant only when the exact selected interval excludes it.
Do not silently expand the data-only overwrite parser or mix the two
entry kinds within the first prefix implementation.

The exact filesystem end and the Pool replay end are not interchangeable.
The Pool can require records after the selected filesystem head. A covering
root can do so through a later receipt; a deletion handoff can change what
is visible without choosing a new canonical root receipt. A native scan
that stops at the filesystem end could miss either case. Refusing damage
there is conservative, but also rejects a torn, unselected append today.

[`OrdinaryIntentBound.v`](../../proofs/local-root/OrdinaryIntentBound.v)
models two histories with the same filesystem end and different required
Pool views. It proves that a suffix can be discarded if every path that
publishes a required event has included it in the authenticated replay
frontier. This is a publishing invariant, not a way to infer safety from a
valid earlier frame or from a successful read-only mount. The current trial
does not establish it for the shared Pool. Use the existing receipt and
span selection to account for a later covering root. For other publishers,
either prove they cannot make a post-prefix record necessary until the
prefix is covered or bind the required frontier in existing Pool authority.
Do not add a per-write barrier just to turn a trial green; include any new
frontier work in the full append/fold cost. Re-test a later authoritative
Pool update as well as an unselected torn append, and keep mutable repair
separate from read-only authority.

[`OrdinaryNativeAppend.v`](../../proofs/local-root/OrdinaryNativeAppend.v)
checks the contiguous byte and size transition, a monotonic timestamp,
the bound on staged payload and refusal of missing selected entries. It
also checks that the covering view matches before clearing and reuses the
existing byte-and-record credit theorem. Rocq 9.3.0 checked nine closed
results, including the two-chunk body bound. The model takes authenticated entries and a whole-fold quote as
inputs; it does not produce either of them or verify carrier behavior.

Quote the complete fold, including a possible short base tail, the newly
filled chunks, exact placement receipts, metadata pages, Pool publication
and retirement records, before acknowledging an append. Bound the first
trial by the existing 32 rows and 4 KiB per row (128 KiB of staged payload);
that is not a bound for fold I/O or metadata. Keep pinned predecessor
references rather than reconstruct all preceding file bytes. On a full
window, change of inode, namespace mutation, explicit full sync or export,
fold or refuse before doing work not covered by the quote. Verify the
covered successor's size, timestamps and appended bytes before clearing
any selected interval. Failure after effects fences the writer; an
underfunded fold must not discard an acknowledged prefix. Keep older media
readable and enable the new entry only after both readers and the fold
handle it. Unsupported growth still uses the existing checked path before
any new append effects.

The current native one-root growth plan writes the signed successor with
an empty intent-coverage field. It is not a covering fold. Reuse its
layout, map and chunk encoders, but bind the already verified ordered
prefix in the successor. A cold authenticated covering root must match
the inode incarnation, EOF, timestamps and bytes before either reader
can retire the prefix. Do not have the two carriers independently infer
coverage from final size or rewrite acknowledged appends during recovery.

Use the read-only mounted access probe on the held descriptors before
label activation. The existing writable path must refuse every selected
EOF prefix until it can verify a covering root. Move the current refusal
earlier, using the checked width of the exact selected first entry. Do
not load a second graph or scan file bodies on ordinary no-prefix mounts.
Keep the raw writer's check; fixed-roster and block consumers do not gain
admission. Detect regressions by tracing member writes through refusal and
unwind, not just by comparing before and after images. Later coverage
admission must bind the named filesystem and exact prefix under the same
claim along the entire clear, settlement and retirement path.

#### Close the Pool replay frontier during continuing overwrites

**Candidate only, not an active format or recovery rule.** Give the
existing receipt choice an integrity-bound mode. In closed mode the
selected intent end is also the required Pool replay end for that span
and lifetime. Unlike an ordinary `IntentBound`, the mode is a promise
made by every publisher holding the member, not an inference from a
valid tail frame or from an unchanged receipt. Do not retain a second
selector or ship a parallel decoder for an unreleased format.

| Transition | Required ordering and effect |
| --- | --- |
| Ordinary replay to closed | Verify the exact named filesystem prefix, Pool receipt, selected span and these publishers' required state through the frontier under exclusive ownership. Initially admit only a replay ending at the exact zero stop with no pending handoff. The first successful overwrite may select the mode along with its bound using the current body/witness and normals barriers. This continuation proposal does not recover the preceding first-append cut. |
| Closed to next closed | Only one adjacent, budgeted overwrite triple may stage. The bound and mode move together; the Pool receipt and span are unchanged. Keep both existing barriers, and acknowledge only after both normals read back. Two older agreeing normals still name the last acknowledged prefix even if the body and witness tear. Short replay must verify all selected bytes; one newer selecting normal makes its bound mandatory. Do not turn loss of selecting normals or incompatible valid copies into an older selection. |
| Closed to ordinary replay | Under the same exclusive owner, authenticate the selected root and prefix and reestablish the exact zero stop before staging an exit. Persist/read back any needed stop repair before issuing the exit witness. The exit changes only the mode and choice generation. Until selected by a normal it does not change the replay horizon; after the first selecting normal the ordinary scan is required. Neither the old owner nor a recovering owner may submit a new required Pool record until both open normals have settled and been verified. A surviving exit witness cannot supply that permission. |

An exit leaves the selected filesystem intent bound in place until keyed
coverage is verified, as today. Clearing it before an authenticated fold
would lose acknowledged data. A graph publisher must exit **before** its
first required append, not after choosing the covering receipt: native
`publish` can sync and consume a generation high-water record before its
prepared receipt exists at all. Userspace `persist_pending_deletion_phase`
can persist a new phase without selecting a new canonical receipt. Both
normal and funded appends, publication resumed after an ownership change,
retirement tombstones, span/inventory movement and other consumers that can
publish required state must share the same gate. A writer that cannot
complete the gate must refuse before effects or fence after effects. Raw
Pool custody without the named filesystem's verification may read the
closed view but must not advance or repair it. Audit all write paths before
changing any decoder; an audited subset cannot authorize clipping.

The proposal keeps two barriers on consecutive overwrites; it has not
removed the cost of switching modes. Charge the real exit and readback to
the fold, full sync, namespace edit or ownership handoff that causes it.
Do not count unused space after the stop as fold funding. Check serial
five-byte overwrites both within and across the current 32-row limit, and
mixed edits and short sessions against the same acknowledged workload.
Compare the full row against the existing implementation and the matched
OpenZFS row; isolated QEMU continuation timing cannot qualify performance.
If switching mode per short write is too expensive, leave the feature off.

`ExclusiveOverwriteFrontier` in
[`OrdinaryIntentBound.v`](../../proofs/local-root/OrdinaryIntentBound.v)
checks the required-prefix and exit ordering in the abstract. It takes the
required Pool frontier and truth of barriers as inputs; it does not prove
that the current publishers report that frontier, bind exact selector
copies or preserve neighboring sectors. A real trial needs native and
FUSE cold reads of the pre-witness torn-body control, selected-body
corruption refusal, cut after exit witness, cut after one exit normal,
and cut after an independently durable generation refill and deletion.
Check that old-closed recovery cannot hide those last two records, and
that refusals and read-only opens leave the whole member unchanged.

#### Quote the extending fold without building it for each append

The existing growth encoder can carry a dense 128 KiB window forward in
at most two new chunk bodies. The old short tail is charged once; stable
full chunks keep their references. At 128 KiB of new payload the two
bodies together contain at most 262,231 bytes including their headers.
Add six fixed graph members: inode, extent map, layout, superblock,
manifest and signed filesystem root. Count map pages at the promoted
shape; the sixth-to-seventh chunk changes the allocator map from inline
to paged. Allow two extra manifest rows for an initially empty file and
the new chunk rows without crediting the old short-tail row. Use
`Credit`'s cold graph framing to include both placement records and a
possible high-water refill; add the raw append triple, stop and retirement
records without double-counting the shared final stop. For a dense result
with `n` extents, the existing map encoder uses `63 + 28*n` bytes for its
prefix and ID table, then `81*n` bytes through six extents or `4096*ceil(n/45)`
bytes thereafter. The layout uses `52 + 40*n` bytes. With `s` stable full
chunks and `m` base manifest rows, price the map and layout at `s + 2`
rows and the inline manifest at `36 + 44*(m + 4)` bytes. This includes
both rows added for an empty predecessor and does not credit removal of
the old short tail. Check the real inline manifest and extent-map limits
before promising the window. `dense_fold_metadata_quote` checks these
shape bounds, including the six-to-seven and 45-to-46 map transitions;
it does not prove that the real producer checks them or reserves space.

Bind that maximum shape once to the authenticated base and inode. Before
selecting the first append, verify the dense map and its exact old-tail
reference, successor identity and vacancy, allocator and usage limits,
and the feasibility of the planned root and placement. An append may use
only the part of that window already priced and admitted. Later appends
still verify the current selection and exact triples; they must not
rebuild the graph just to quote the same window. Rotation refuses a live
selected intent, so a proof of space in a fresh window does not admit a
prefix in the current window. If admission cannot reserve the entire
fold there, drain the previous prefix first or use the existing growth
publication before selecting the new append. Do not repair a partial
selector using only the signed-root tag: check the exact payloads and
predecessor or covered result first.

The [installed growth control](../../validation/ordinary-native-vfs/README.md#installed-extending-write-control-on-fbded6dfa)
selects a full root for each append and provides an independent recovery
comparison. A guest-only shared-entry trial checked strict record shape,
old overwrite separation and the maximum quote on smaller prefixes. It
has no carrier caller. The published model does not check the actual map
encoder or the import and selector I/O.

Use the mounted native writer, starting with a shallow named file. Check
multiple accepted appends, crossing a content-chunk boundary, reads and
`stat` on the existing descriptor, and a final sync and handback through
FUSE. Cut before the append selector, after one normal selector, after
reply, and after the covering checkpoint but before retirement. Compare
cold size, timestamps and all bytes through both carriers. Keep separate
negative copies for a damaged selected frame, damaged unselected suffix,
stale base and one short fold quote. At low RAM price the retained tail
and temporary fold buffers; at high concurrency price the serialized
selector and how often the single-inode window must drain. Do not select
the mechanism if the original tree-copy row still folds on most accepted
writes, or if complete write/sync/export/reopen at equal guarantees does
not repay the extra intent records. The native grow-only timing is a
screen, not acceptance: the full row also needs bounded namespace work.

#### Separate the range limit from the overwrite fold budget

The [installed handback test](../../validation/ordinary-native-vfs/README.md#native-overwrite-after-fuse-retirement)
found an `EOPNOTSUPP` on an in-bounds one-byte `O_DSYNC` overwrite of
one 8 KiB extent. The 4 KiB cap is currently both a request limit and a
whole-file fold limit. The limit stops the write before a new intent is
selected, even when all retired keys are absent. An OpenZFS file of the
same shape is the reference; the target includes acknowledged-write
latency, full sync and continued reuse, not a byte-only mount.

Keep the 4 KiB request and 32-entry limits. For the existing single-chunk
publication graph, quote one same-sized replacement chunk up to the
128 KiB ordinary growth grain. This is a separate aggregate fold limit,
not a larger write ABI, more replay rows, or wider authority. Retain the
same exact base and selection check, seven graph objects, carried rows,
placement and possible refill, final zero, and separate fold and clear.
All consumers of the one-chunk fold must agree: initial quote, full sync,
capacity drain and exact prepared replay. Do not select an unpriced range
or derive authority from a stale head. When earlier unbound keys need
retirement, count its head and children before the new triple and fold;
check capacity before the first cleanup effect, not only after it.

Reject direct materialization on every small write: it exchanges the
bounded redo window for a whole replacement transaction and two barriers
on each request. Keeping the 4 KiB fold cap is safe but cannot meet this
mounted behavior. Replacing only a few bytes inside a signed chunk would
need a different integrity and reuse boundary and is not required for
this correction. Multi-extent support is separate; logical row order and
locator or ID ordering cannot be assumed interchangeable. No format
change or new EOF producer is proposed.

The tradeoff is bounded but measurable: up to 128 KiB of staged range
payload per inode, and up to another 128 KiB each for the assembled
replacement and encoded chunk at the fold, before graph readback and
metadata costs. Large files with multiple extents still refuse this lane.
On low-memory hosts measure the actual peak, including the verified
base and metadata. Saturation is the existing per-mount serialized
selector plus a drain when the inode changes or a quote stops fitting;
large or hot files do not get unbounded additional workspace. A hold or
an interrupted cleanup must not produce selected bytes for a later row.

Prototype the smallest complete mounted correction. Use the actual 8 KiB
handoff and a one-grain file on the same VM; compare the 4 KiB supported
control on the prior and candidate binaries. Check all three handback
states, full `fsync`, an acknowledged `O_DSYNC` overwrite and cuts before
its selector and during the fold, both real cold readers, exact receipts,
no replay of the second old append row, and a one-short pre-effect
refusal. Benchmark `pwrite` through `fdatasync` and repeated drain with
explicit full sync and cold reopen, then alternate three matched OpenZFS
runs each for sustained throughput and p95. If cold bound reconstruction
needs more work than the quote or adds a regression to the existing
correctness envelope, reject the candidate. A correctness fix below the
performance target does not qualify enabling a richer EOF producer.

[`OrdinaryNativeOverwriteFold.v`](../../proofs/local-root/OrdinaryNativeOverwriteFold.v)
checks range bounds, unchanged extent width through ordered replay, and
funding of both cleanup rounds and the cold fold. The quote equality assumes
unchanged non-data graph widths and verified selected rows; it does not
prove the raw encoder, kernel or carrier. See the [mounted results](../../validation/ordinary-native-vfs/README.md#native-one-chunk-overwrite-fold).

#### Replenish overwrite credit before selecting a range

The [matched result](../../validation/ordinary-native-vfs/README.md#matched-openzfs-file-comparison)
separates two failures. Full sync of every 4 KiB overwrite of one
128 KiB extent left 58 full-sized chunk bodies, then refused write 58
with only 25,021 bytes in the initial span, despite almost 120 MiB
beyond the stop. Batched sync still missed OpenZFS by a wide margin even
before reaching the initial span limit. Fix the premature capacity wall
without treating movement to another span as a throughput fix.

A candidate replenishes on an exact byte or record shortfall in the
owned native range publisher, after any prior bound has folded and
cleared but before changing any raw intent key. Use the existing raw
inventory projection, placement, readback and span selector transition.
Pass a single complete quote: pre-existing unbound head/children, new
range triple, required cold fold, retirement of the new triple and the
final zero. Check the named root and absence of an outstanding bound
under exclusive custody. Keep the same canonical receipt, authenticated
filesystem, inode data and stale-key obligations when re-entering the
writer in the new span. Only a settled and rechecked writer with current
credit may admit the range. If rotation cannot fit both inventories and
the entire quote, return the original capacity refusal; an uncertain
transition fences, without issuing any of the new range. Do not retry
relocation indefinitely, rotate a bound, enlarge the old span, bypass
the reserve, or drop anonymous records that the existing projection
cannot prove dead.

On small media, price the projected inventory plus old inventory and
its still-protected extents while selecting the successor. On larger
media and low-memory hosts, include the projection's raw walk and
ancestry/verification bounds, and the admission of the new inventory.
Measure full sync, drains and the transition itself; a per-sync repeat
of the entire scan or inventory is not a scalable fix. Reducing the
structural fold cost needs a separate experiment that prices the fold
and exact selected-view re-admissions against both the predecessor and
OpenZFS. Do not change recovery visibility of `fdatasync` metadata or
remove full-sync work on the strength of the byte-only benchmark.

Reject the capacity candidate if the same 128 MiB fixture cannot complete
the original 96-write run plus repeated turnover, if either cold carrier
loses prior data/EOF/timestamps, or if a cut between the existing two
span selections permits the new range prematurely. Require exact raw
prefix and mount-level checks before and after the first range in the
new span, and separately check no successor window, a held bound, and
independent recovery with old and new valid windows. The earlier failed
128 KiB row stays in the record. A capacity pass is not the sustained
throughput/p95 or power-cut pass.

#### Replace a native file while keeping its other link

An ordinary singleton replacement removes two name bindings and installs
one. When the destination inode still has another link, do not use the
last-link plan and do not stage an orphan. Publish the exact directory edit
and one new revision of the displaced inode with its link count decremented.
Keep its allocation, data version, mtime and payload graph. The old open
handle and surviving alias keep one live inode. Changes through that handle
follow the existing linked-file write and sync path. The moved source and
other entries keep their bytes. The counterexample on installed `a67641d92`
returned `EOPNOTSUPP` and left the selected member unchanged; ext4 recovered
both identities and the surviving alias's subsequent acknowledged edit.

Use the existing inode record and the same selector protocol. Charge the
one extra inode and receipt in the exact graph plan. Put them before the
existing directory records so the fixed suffix still identifies the move.
During interrupted selection, reconstruct the move from the staged table
and predecessor namespace. The predecessor victim's link count determines
whether the allocator can clear the inode and whether the graph must include
that extra inode. Neither inference authorizes recovery: re-plan and verify
the entire exact graph, receipt order and selected Pool state before sealing.
Do not persist a separate marker or change the shared reader, selector, or
release format. Native I/O keeps its existing mutex and fencing. This slice
does not admit pending writes, multiply linked sources, or other file types.

Check same- and cross-directory replacement with a live writer against ext4,
then reopen cold through both native VFS and FUSE. Reject a first-selector
write fault at the mount, observe the predecessor without a repair write, and
require exact successor recovery when the prepared graph is intact. A damaged
prepared victim inode must not settle. Keep the existing last-link and vacant
rename controls. Do not treat this POSIX fix as a performance result.

#### Bound the foreground work of a native name edit

The exact-frame recheck left native throughput at 0.209 of OpenZFS. It
retained the second walk, reread all the frames it visited and had to
authenticate changed frames as before. Do not retain larger byte caches
or increase hash throughput as the proposed fix for the foreground path.
Separate the work of authorizing a small namespace change from the work
of verifying all bytes reachable from a root. Neither is optional.

A candidate is an authenticated bounded directory path in the existing
root publication and allocator. Start with one vacant-name move under the
same parent, no change to links or data versions, no pending writes, and
no open transaction. The selected predecessor identifies the current exact
parent inode, source binding and destination absence. The plan charges
both paths, including a split sibling or a merge sibling per level, before
reserving space. Check the child and unchanged inode incarnation. An
unchanged edge inherits its authenticated identity and fences; it never
inherits authority to free, relocate or serve unread bytes. Verify all new
path pages, both leaf edits, parent metadata and the new root against the
staged bytes at exact locations. Publish once using the existing witness
and normal-copy barriers. On an uncertain receipt, stop the owner and retain
both closures. Do not replay a rename against the newest visible name.
Same-parent scope avoids a second parent, replacement, subtree ancestry
checks, and link changes; a deployment does not qualify those by analogy.

Choose the bounded representation by counting the two paths and the two
barriers in the same workload. Full table rewrite is simpler for very small
directories but scales with all entries. A selected prefix of rename edits
would bound bytes per ordinary edit, but makes every lookup/reopen consume
an ordered dependent tail until folding; its weakest point is recovery at a
full tail or an old pinned root. A copy-on-write authenticated path needs
space for both branches and relocation state but bounds unrelated lookups
and future append debt. Reuse page identities and allocator accounting from
the authenticated page work above; do not introduce a second allocator,
opaque side log, or a marker that old readers can misinterpret. Reject
mixed support: native and FUSE must both understand the same selected
state before this representation can replace the existing one. Keep
rotation, discard and reuse disabled for this candidate until old selected
choices and detached views cannot name any page to be reused.

The live [damage result](../PRODUCT_BACKLOG.md) distinguishes two
observations. The old selected directory frame in `/other` made a rename
in `/` refuse without publication even after opening and warming both
files. The loaded exact file body did not: cold mount failed on that body
until it was restored. The live content path still resolves and checks
placement and the signed layout before reusing resident bytes. Cold
admission checks the selected body, not an earlier warm result. Do not
extend that reuse rule to cached inode or directory verdicts.

[ColdReceiptCoverage.v](../../proofs/local-root/ColdReceiptCoverage.v)
proves the relevant lower bound: an adaptive reader cannot exclude an
independently failing required slot it did not observe. The model assumes
independent failures and says nothing about which slots a Linux operation
must observe. The mounted refusal identifies one real required outcome for
an equal-behavior comparison. A live lock, its authenticated path, or a
prior scrub does not distinguish the two directory media states. Reject
path-only validation as an equivalent implementation of this route.
Cold reopen must still verify the selected whole graph without falling back.

A smaller alternative is to **replace**, not shadow, the scattered selected
metadata records with bounded, canonical packed records. Keep ordinary
publication, receipt selection and data frames. The first experiment can
keep a full metadata read and a full decode. It should reduce separately
looked-up and hashed records, not skip logical entries. An independently
checked packed row includes its role, exact typed key, birth and checked
extent. It is not authoritative twice: neither the reader nor recovery may
fall back to an old separate record when the selected pack fails. Native
and FUSE must use the same encoder, decoder and authenticated selection.
Preserve layout and receipt checks for file bodies; warm body reuse remains
subject to the existing exact-object predicate. Keep the two barriers and
no writable fallback after ambiguous publication.

Price the experiment first from existing selected graphs. Report metadata
bytes and distinct record/placement reads at 1, 32 and 128 files, including
an off-path directory and a file with a sparse mapping. A bounded packed
read is still linear in packed bytes; it changes physical frame count and
redundant checked envelopes, not the proof lower bound. On a small host
limit live buffers at admission. Under sustained edits count whole-pack
rewrites and total retired bytes, then compare with packed pages that
retain unchanged siblings but reread every required page. If the bytes
or readback cost exceed the two-barrier latency budget on the one-file
row, neither packing nor path-only updates address parity alone. Do not
extend this experiment into a new allocator or a second filesystem format
fork. Record the missing lower-device durability capability separately.

Before accepting a candidate, bracket verification and both barriers at
1, 32 and 128 live names, including nonempty untouched files. Repeat with
identical offered work, unrelated-damage cases, damaged path separators
and leaves, same offsets under fresh births, and cuts before witness,
after the witness barrier, after the first normal copy and after the
acknowledgment. Cold native and FUSE must agree on exact names, live handle
identity, links, contents and vacancy, or on fail-closed admission.
Measure maintenance and retirement under continuous requests, not only
when idle. The current two-barrier path averaged two lower flushes per
rename; even an ideal bounded path cannot remove the associated delay.
If the measured barrier floor already misses the target, revisit how to
publish the entire transaction atomically without weakening the
acknowledgment or torn-write contract. Do not co-submit the two phases
under the existing witness recovery rule or defer a promised sync.

##### Price split metadata packs before changing the format

The existing native carrier supplied exact selected inventories before
and after one acknowledged rename, with 1, 32 and 128 nonempty files.
A separate 32-file arm added `/other/sparse`, seeded through FUSE and
verified through native VFS (two data chunks and a hole). All four cold
boots after QEMU process cuts verified the exact namespace and payloads.
This inventory run was not a throughput comparison.

| Live setup | Eligible object/receipt pairs | Logical payload bytes | Existing framed bytes | Estimated 4 KiB packs and framed bytes | Estimated 32 KiB packs and framed bytes | Body pairs outside the packs |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 file | 4 | 445 | 3,313 | 1 / 1,482 | 1 / 1,482 | 1 |
| 32 files | 66 | 8,660 | 55,982 | 4 / 16,008 | 1 / 13,665 | 32 |
| 128 files | 259 | 34,165 | 219,868 | 13 / 60,894 | 2 / 52,303 | 128 |
| 32 files plus off-path directory and sparse file | 70 | 9,175 | 59,365 | 4 / 16,779 | 1 / 14,436 | 34 |

Manifest: `ed81fc70687e7ebca29af8753cace99823917556498075850bbbc224cfb71965`.
Eligible rows are inodes, directories, directory pages and content layouts.
The selected manifest, superblock, extent maps, body placements and other
Pool metadata are excluded from the estimate. The arithmetic charges a
64-byte pack header, 64 bytes per row, and 717 bytes for each pack's
framing and placement. These are counts from a proposed layout, not
implemented bytes, block I/O counts or a measured speedup. Current
selected manifest sizes were 344, 5,800 and 22,740 bytes as breadth grew.
The ordinary one-rename arms made five lower writes and two flushes
(24, 28 and 48 KiB written on those runs).

Do not rewrite one complete metadata pack per rename: at 128 files its
estimated framed size alone is 51,522 bytes, more than the full current
48 KiB of lower writes, before manifest, Pool selectors or readback. A
small-pack scheme may instead keep immutable inode/layout pages separate
from the directory pages and changed inode records. Give each page one
selected typed key and birth, and bind row roles, identities and byte
ranges inside it. A rename checks all required metadata pages before
publication but only replaces changed units. Keep the affected child
and parent writable as separate bounded units until the accounting shows
that replacing a shared page pays. Do not copy unchanged metadata into
new pages as part of normal rename. Check page reuse against still-held
roots separately from selection. At each stage count page reads,
expanded logical rows, rewritten bytes and append debt separately.

Before any packed writer, check that the authoritative decoder reconstructs
one complete logical graph and rejects missing, duplicated, misbound and
stale rows without alternate storage lookup. Price a no-format-change
alternative that batches current selected header/receipt observations in
bounded windows. It must keep the same checks and surface the same damaged
member error. Neither candidate has a latency budget until both barriers
and the unchanged per-file body-placement probes are measured separately.
Keep the small-member case in the comparison; saving work at 128 files
cannot make the one-file path pass by itself.

##### Observe an adjacent object and receipt in one bounded read

Before adding a format, price a read-only change to the live rename path.
For the four inventory arms above, an offline greedy range schedule packs
10/196/774/208 required ranges after the rename into 3/65/258/70 windows.
The ceiling is 4 KiB with no more than one third unrelated bytes per
window; at 128 files, the estimated bytes rise from 295,260 to 317,404
(7.5%). This count includes warm body header and placement, not a reread
of already verified resident body bytes. It is not a measured device
request count. Manifest and selectors are outside these counts.
Manifest: `5ebaa0e3772065fd326ee7f541fead6d80fa56ba65f398e6f777e335949aaadd`.

The simpler schedule joins only each required small metadata frame with
its own immediately following receipt. The same inventories had 4/66/258/70
of 4/66/259/70 such pairs within 4 KiB, with no gap bytes. The one large
128-file directory page pair was 4,462 bytes; keep it on exact reads. The
separate superblock pair fit in each arm. The body-header projection fits
for all the small files if it reads through the body as well, but that
is a different predicate and not part of this first trial. The large
sparse body did not fit. All four inventory arms again verified the
namespace after a process cut. Pair manifest:
`d794c09b27859ee8d7a875222ecb89ef8f20b0dcd06bc29cdcafe0b0e91a46fd`.

For the trial, use the held selected index only to propose the two exact
ranges; it is not evidence that either is readable. Check both lengths,
whole adjacency and selected end before one read into at most 4 KiB of
allocation-backed scratch. Then run the same checks in logical order:
object header against its index row, receipt header against its own row,
receipt frame and replay semantics, object framing and expected digest,
then the existing typed graph checks. A failed transfer or scratch
allocation contributes no bytes and uses the existing exact reads. A
complete transfer with a failing check returns that error; do not retry an
older birth or skip a row. Do not retain bytes across graph walks or
publication. Only the exact installed index participates in the second
walk. Leave large, separated, compressed, missing or mobile placements on
the existing route. No format switch, migration or worker pool is needed.

[ColdRawFramingWindow.v](../../proofs/local-root/ColdRawFramingWindow.v)
proves projection equivalence for one successful stable read or exact
fallback. Extend the check to the two identities and ordered first-error
result before testing the product path. Test adjacent receipt and metadata
damage separately, competing damage in both, short/wide request refusal,
and large or non-adjacent fallback. Use the actual mounted rename and cold
native/FUSE checks, including the off-path directory refusal. Compare the
same 1/32/128 breadth runs against the prior native baseline and OpenZFS;
discard the trial if it only improves a probe count or still spends most
of the namespace-walk cost. Neither this trial nor metadata packing
changes the two-barrier floor. Do not add a reader mode users have to tune.

**Result: do not land the adjacent-read prototype.** The private build
`0180d807eff052f768a578591d4b84dcaefc812d` uses the same reproduced
Linux 7.3.8 kernel as the existing breadth benchmark, and replaces only
ordinary receipted reads in the two graph checks of a same-parent move
to a vacant name with no pending head. It retains both durability
barriers and the existing warm body and cold read paths. Its proof model
checks ordered results on a fixed readable image and fallback to exact
reads after a transfer failure; it is not a storage fault or timing model.

A three-arm comparison counterbalanced baseline native, adjacent native
and OpenZFS 2.4.5 on fresh 2 GiB members at each breadth. All 27 arms
recovered the exact acknowledged view after a QEMU process cut following
545 durable renames. The 1-, 32- and 128-file native medians were:

| Files | Prior native ops/s, p95 ms | Adjacent native ops/s, p95 ms | OpenZFS ops/s, p95 ms | Paired median adjacent/prior ops/s, p95 |
| --- | ---: | ---: | ---: | ---: |
| 1 | 783.775 / 1.3370 | 790.724 / 1.3414 | 1,359.833 / 0.7963 | 1.012 / 1.003 |
| 32 | 257.241 / 3.9915 | 260.428 / 3.9438 | 1,334.439 / 0.8076 | 1.016 / 0.987 |
| 128 | 76.457 / 12.7180 | 78.571 / 12.3586 | 1,371.945 / 0.7949 | 1.029 / 0.972 |

Both native arms had under 5% spread on both measurements at all
breadths. OpenZFS missed that bound for p95 at one file and throughput at
128; those comparisons are descriptive only. The 32-file matched case
qualified and still misses parity (0.195 times throughput and 4.88 times
p95). Removing adjacent read calls leaves most graph work untouched.
Do not widen the speculative windows or land this as a namespace speed
fix. A split packed decoder would need to remove repeated framing,
placement and graph construction work, not only transfer calls. Before
testing a writer, separate that opportunity from the measured
single-file floor and charge unchanged physical pages and their
per-object placements explicitly.

In the separate mounted fault run, selected off-path directory damage,
its immediately following placement receipt damage, and both together
all refused rename without changing any member bytes. With both bodies
damaged, validation reported the receipt checksum error first. The
existing warm-body distinction remained, and the final acknowledged
namespace and data recovered through cold native and FUSE after restoring
the exact damaged bytes. These tests do not qualify physical power cuts
or a kernel-device short read.

| Evidence | SHA-256 |
| --- | --- |
| Build output manifest | `3721fb20a976d4328aa4f5dd8fe7dc83d0d83e41a641dc91e91e164834c48252` |
| Rocq 9.1.1 inputs (five closed checks including the frame lemma) | `e16b11b35b539ff006a25e1d0997b07eaa2d811ca97f73d872ba50824a85d705` |
| Matched breadth manifest | `5a24216e7b462f6a6decbd81b176d34b3854a50af54d223c94d0c9e56f39408c` |
| Damage and native/FUSE reopen manifest | `b9aa90c7515bf30b305065956b75ba38297669e0db42c9d2b8a4a46eabcf72fc` |

##### Separate metadata reuse from the publication floor

A before/after inventory of a single acknowledged rename counted retained
metadata by key and by both object and receipt sequence. All four cold
reopens verified the result. At every breadth the same two inodes and one
directory changed. The 128-file case also replaced one 3,745-byte directory
page. No layout, chunk or extent map changed, including the sparse arm.

| Setup | Retained eligible pairs | Replaced eligible pairs | Manifest bytes rewritten | Raw bytes appended before selectors |
| --- | ---: | ---: | ---: | ---: |
| One file | 1 | 3 | 344 | 6,370 |
| 32 files | 63 | 3 | 5,800 | 12,725 |
| 128 files | 255 | 4 | 22,740 | 33,247 |
| 32 files and off-path sparse file | 67 | 3 | 6,108 | 13,285 |

Raw append includes each new placement plus filesystem and Pool roots;
these byte counts are not lower-device write counters. Keeping changed
rows separate would leave an idealized 13 role-local pages of at most
4 KiB (56,537 framed bytes) for 255 retained rows at 128 files, and
6,969 framed bytes for the four changed metadata pairs. This deliberately
classifies the rows with hindsight, not an algorithm for placing them.
The existing `VLFSMPG1` round trip requires a logical manifest above
512 KiB, uses 64–256 KiB segments, rewrites the first segment with its
transaction header, and still authenticates concatenated `VLFSPLAN`
bytes. It does not pack inode/layout payloads and cannot represent
small shared pages at these breadths without a coordinated format change.
Do not force the marker or relax only the native reader. A packed
metadata candidate must replace the selected per-row framing and receipt
work, including during cold decode, and must price splits and churn.
Inventory manifest: `a8f7bc9ae9f0ffcce9033ce1c05d19e404634fe4cee0f2071d588028b69e5a89`.

The existing timing-only module (`152908140e5ced9e9ed2d9296680f421929864cb`)
ran 544 same-parent moves at each breadth in three rotated rounds.
All nine process cuts recovered the exact names, links and data. Its
per-call medians, from sums divided by completed calls in each run, were:

| Files | Whole workload (ms/op) | Admission | Plan | Publish | Verify installed state |
| --- | ---: | ---: | ---: | ---: | ---: |
| 1 | 1.288 | 0.030 | 0.183 | 0.954 | 0.118 |
| 32 | 4.094 | 0.031 | 1.531 | 1.107 | 1.420 |
| 128 | 13.752 | 0.035 | 5.992 | 2.133 | 5.569 |

These are instrumented diagnostic means per run, not p95 sums. The
broader plan and verify checks cost most of the time at 128 files;
publication is already slower than the prior matched one-file OpenZFS
mean even if graph checks took no time. That is a limit of retaining
the measured publisher, not a physical lower bound. Keep both efforts
separate. Price the whole publication protocol at one file, including
its lower ordering, exact readback and compaction debt, before treating
metadata packing as a parity plan. Do not remove a witness or equate
conditional atomic hardware writes with a virtual disk flush.
Attribution manifest: `dc6087efdf9a688c8bc783fbaf679fa392d02f1a1b0bd9c7ab9d7b3c1b1cf24e`.

##### Repeat the one-file baseline on `837133f1f`

On December 19, 2026 three fresh pairs ran the previous breadth fixture
at one file only. Each arm ran 545 durable same-parent renames with one
request in flight, held the original descriptor through the moves, and
verified the final name, exact data, link count and old-name absence after
killing QEMU. The stock `837133f1f` CLI used the native module rebuilt
from that source for the same Linux 7.3.8 kernel as OpenZFS 2.4.5, with
only the two reference crypto configuration additions. Both arms used
fresh disk-backed 2 GiB members with `cache=none`; OpenZFS used
`sync=always`, `atime=off` and compression off. This is not a stock-module
or physical-media run.

| Pair | TideFS ops/s | OpenZFS ops/s | TideFS p95 (ms) | OpenZFS p95 (ms) |
| --- | ---: | ---: | ---: | ---: |
| 1 | 407.369 | 590.287 | 2.661 | 1.208 |
| 2 | 434.054 | 934.768 | 2.499 | 1.177 |
| 3 | 421.247 | 960.894 | 2.562 | 1.161 |

Every pair missed both target metrics. The median ratios (0.451× throughput
and 2.177× p95) are diagnostic: TideFS spread was 6.3% on both metrics;
OpenZFS spread was 39.6% throughput and 4.0% p95. All TideFS arms counted
exactly 545 lower reads, 2,725 writes and 1,090 flushes during the timed
calls. OpenZFS counted 0 reads, 1,090 writes and 545 flushes. The lower
counters include the virtual block layer; they do not isolate preparation,
readback or either barrier's syscall time. Do not use them to justify a
selector shortcut. Next bracket those costs in the one-file publisher
before choosing a change; keep the two-barrier recovery rule.

QA evidence: `matched-837133f1f-rename-one.aTezw0`; check-list SHA-256
`7b7c7177ae7d84820846c7e075161dee3f3d6ca4c2e0f92c9d2b66691abf017a`.

##### Attribute the one-file publisher

Three new counterbalanced pairs on the same VM backing compared the
exact-source native module above with a timing-only build. The kernel,
CLI, input workload, and cold verifier were unchanged. All six arms cut
QEMU after acknowledgement and verified exact cold state. Exact and
probed medians were 423.734 and 421.336 ops/s, and 2.520 and 2.604 ms p95.
Within each arm, neither throughput nor p95 spread exceeded 3.3%. The
probes bracketed 545 calls per arm. No timed call refilled receipt credit.

| Stage | Median of three per-run means (ms/rename) |
| --- | ---: |
| Admission / plan / installed verification, respectively | 0.029 / 0.162 / 0.105 |
| Whole publication | 2.069 |
| Prepare frames and stage index | 0.085 |
| Recheck predecessor selectors and stop | 0.004 |
| Append and write witness | 0.194 |
| Prepare wait (`Member::sync`) | 0.916 |
| Read back exact append | 0.003 |
| Recheck old normals and new witness / write both normals | 0.005 / 0.004 |
| Activation wait (`Member::sync`) | 0.850 |
| Recheck all successor copies / install index and root state | 0.005 / 0.006 |

The two waits together cost 1.755–1.814 ms per rename, 85% of
publication and about three quarters of wall-clock time in the probed
arms. These are elapsed times on the matched VM member, not standalone
physical flush latency or a sum of p95s. Even making every other stage
free would not match the observed reference on this backing. Do not
select readback, duplicate frame construction or packing as a fix for
the one-file gap. Keep the existing prepare and activation cuts. Revisit
publication only with a transition that actually reduces the ordered
waits and establishes the same acknowledged outcome, or with a member
interface that demonstrably enforces the needed order. This does not
rule out work to remove namespace scan costs at larger breadths.

QA evidence: `matched-837133f1f-rename-probe.qNfDE1`; check-list SHA-256
`f148b51fd90f6c58af62c6bb8bd5b8d3ac4ce2e162de54701f757393dcca2928`.
The probes remain QA-only.

##### Keep the ordering boundary for the existing selector protocol

A final flush does not order intermediate crash images. With append,
prepare witness and normal selectors issued without a prior durable
prepare, a whole new normal selector may reach the member while the
append and witness are still old. The current reader must not use an
older normal selector to cover a missing selected birth. Individually
untorn sector writes do not preclude this cut. Making the dependency
bytes durable without the witness is also insufficient if both normal
writes tear. Keep the existing prepare and activation boundaries on
ordinary members; no publisher or reader changes are enabled here.

[CoSubmittedPublication.v](../../proofs/local-root/CoSubmittedPublication.v)
checks these cuts against the existing abstract selector decision. It
also checks that a group committing the exact successor dependencies and
all three choices together would be sufficient in that model. This is a
conditional contract, not a claim that the device provides atomic groups
or that two flush commands are necessary for all possible protocols.
Rocq 9.1.1 and Stdlib 9.0.0 checked six new and 24 existing closed
obligations. Inputs: `54aa5ba33b248c5a3ec59030b3b1107e8c576c61d8308869f7abd75426010aaa`.

The native rename fixture provided settled generation 7/birth 107 and
acknowledged generation 8/birth 122 on a disposable whole member.
Constructing cut images from these exact bytes gave the following
results. Every cold read-only attempt preserved the whole member hash.

| Image | Kernel native | FUSE |
| --- | --- | --- |
| Unmodified predecessor | Exact predecessor | Exact predecessor |
| Unmodified acknowledged successor | Exact successor | Exact successor |
| One intact new normal selector, with no successor append | Refused | Not run |
| Successor append and witness, both normals still old | Exact predecessor | Exact predecessor |
| Successor append and witness, both normals invalid | Exact successor | Exact successor |

Only the original seed and rename were run to acknowledgment and cut
in the VM. The other images were constructed offline; they show recovery
behavior on those images, not that any particular device produces them
or satisfies M2 physical power-loss acceptance. Carrier manifest:
`9be9f7dd744b74f44e40c55b49b4b73fa88a1e5ee19c03fa47c3237185b2b0c4`.

The next protocol design must justify the dependency order and evidence
that distinguishes an acknowledged successor from an unselected or
unwritten tail. A shorter write path that makes a complete acknowledged
tail indistinguishable from an empty tail after an allowed media failure
is not equivalent. Price recovery and reclamation before implementing a
new selection rule.

#### Reuse named-volume space on a direct raw mirror

The Pool Runtime traces the current root, its retained snapshots and clones,
its pending reclaim plans, and the exact detached volume views. The Pool checks
both live canonical receipt selectors and the exact indexed root and receipt
on each member. Only roots from the authenticated selected ancestry nominate
obsolete records. A cut can leave ancestry on just one member, so scan both;
a prepare without selection does not nominate anything.

Each Store plans and selects its own inventory with the existing raw barriers.
Only exact payload/receipt pairs outside the retained graph can disappear. An
unselected member can keep its old inventory, including obsolete pairs, without
changing the selected Pool root. A later canonical publication still requires
the successor to prove the lagging member's exact current receipt as its parent;
the lagging receipt's own parent need not survive the inventory change.

[PoolCheckpointRetention.v](../../proofs/local-root/PoolCheckpointRetention.v)
checks the omission and parent-match rules given authenticated ancestry, exact
roster observations and a complete protected set. It does not show that the Rust
walk found all references or that a real device honored its barriers. The ublk
cut-and-resume gates check those boundaries for a fixed working set on Linux
virtio block, including mounted FUSE writes and retained file and volume data.

A bounded local ublk flush can leave the exact predecessor births with both
inventories instead of appending one reclaim record per member. The standalone
owner already drives named retirement. The mounted owner opts in only with
active idle reclaim, no reclaim error, a quiescent filesystem and no legacy
filesystem root ring. The Pool still checks both direct members, the current
placement epoch and the prepare bounds. An ineligible flush keeps the original
path. Both exact selector pairs must verify before acknowledgement, and a
selector pair covers the final barrier only if both Stores have no other
barrier work. A held detached volume view or an over-budget retained graph can
still defer inventory retirement.

If both members still hold the pair when a checkpoint is planned, the selected
inventory records the omitted object's exact placement receipt digest along with
the omission. The witness does not keep a physical range live. A later mirrored
retirement can drop it once the peer stops advertising the receipt. During
mounted `device online`, the Pool verifies the selected inventory and checks
that both slots are absent locally and the peer still has the exact pair. Only
then may readmission disregard that obsolete placement. A different receipt,
a half pair, or an unexplained missing copy still fails strict verification.
Ordinary reads do not consult omission witnesses.

Readmission can advance the topology epoch without replacing the selected root.
If both members still verify that exact older root, allow reads and clean close
but defer retirement. After a root is selected for the new epoch, older roots
can nominate obsolete records only through the authenticated ancestry and only
if their receipt names both current member GUIDs at their current indices.
Receipt generations must increase and epochs cannot decrease along the chain.
Only the exact current root authorizes the inventory change; older roots do not
relax checks on the live graph or on the copies to be removed. An older
canonical reclaim row can be consumed only if its replacement matches a
verified receipt in that member's selected ancestry, including the payload
length and digest. The new inventory removes the row and its exact old birth
together. A later topology epoch by itself does not authorize either removal.

#### Recover space from a selected volume release plan

On a pressured singleton, the normal funded 16-row append can refuse
while the selected release plan still names eight MiB of obsolete data.
Smaller appends can spend the tail without producing space for a reserved
file write. Keep the ordinary batch for healthy tails. After its clean
refusal, have Runtime nominate bounded exact rows from the same selected
plan, stopping before a detached read pin and excluding current graph
objects. Pool checks the selected canonical digest and exact pairs; Store
uses the existing inventory selectors to omit those pairs and requires a
strictly larger append window that preserves the current grant and recovery
floor. Retain the selected root, its ancestry and the release-plan body.
Only an ordinary selected root may advance the cursor. A cut after inventory
selection and before that publication leaves an exact retry over absent
pairs. No mirror changes or new wire format are needed.

Test against the failed 16 MiB reservation fixture. Success is an exact
reserved write and a cold import with the guard, surviving volume, snapshot
and cursor intact, not merely a larger number of retired rows. A held read,
failed placement quote or ambiguous selector must not admit that write early.
Bound the scan by the existing cursor limit and one request per identical
raw frontier, with no background retry based solely on a timer.

#### Price the refused block claim before selecting another window

A singleton can hand off every released row and still refuse the next
volume write. An ordinary checkpoint may prefer less copying even when its
new contiguous tail is too short for the block claim plus a selected file
reservation. After a clean refusal on a quiescent mounted singleton, carry
that exact claim to Pool Runtime. Add the entire selected file grant and
its conversion workspace; Pool adds the receipt and any generation marker,
and Store keeps the stop header and recovery reserve.

Use the existing complete named graph scan to retire obsolete pairs and
select a strictly larger window. The demand sets the placement floor; it
does not authorize any omitted pair. If the named attempt cannot finish,
the existing grant planner can try relocation without consuming named
history. Do not retry on uncertain selection. Even after success, the
adapter must re-enter normal admission; only that step can reserve bytes
for the edit. The Rocq model in `GrantAppendWindow.v` checks these window
and history rules, not the Rust implementation or media ordering.

#### Reuse an immutable page after a split retirement

A [filesystem reclaim page](../../crates/tidefs-pool-runtime/src/filesystem_reclaim_index.rs)
gets its key from the dataset ID and the page digest. A later queue can
produce the same key. At `5432ceb51`, [Pool](../../crates/tidefs-local-object-store/src/pool/mod.rs)
requires both plans before starting retirement of a shared named pair,
even if one member is quiet. That protects a refused proposal. It cannot
make two inventory selections atomic. A cut after the first selection can
leave a verified omission on A and the old payload and receipt on B.

**Proposed recovery rule.** Resolve that split in Pool before admitting a
new use of the key. Keep the ordinary strict read unchanged. Use the same
decision for a single put and for `prepare_prepublication_batch`. Under the
publisher, recheck the selected roots, outstanding pins and both inventory
frontiers. Do not rely on the state at nomination time.

| Verified state for the requested page | Action |
| --- | --- |
| Both targets have the exact pair | Reuse only after the normal equality and protection checks. Protect the reference before allowing a competing retirement to select. |
| One selected omission matches the full receipt on the peer, and the old page is still unreachable | Finish the old retirement first. Verify both inventories before treating the key as free. A second cut can repeat the check in either orientation. |
| Neither member advertises a live birth and no unresolved prepare or hold remains | Use a fresh receipt generation above the old one. Verify the payload and receipt on both targets before publishing the new reference. |
| A selected root still needs the missing copy, the witness is stale, a pair is incomplete or the generation is uncertain | Stop. Do not infer free space or reuse from the omission. Reconcile interrupted writes under their own recovery rules. |

The split case must not depend on first publishing the page that needs
the key. Before the first omission, fund the peer's completion through a
[replayable stop](pool-writeback-and-reuse.md#fund-reclaim-to-the-next-safe-stop).
Keep that space through a cut. Charge the later installation separately
unless already covered by a grant. If a new reference wins before either
omission, discard the stale plan. After recreation, even if the new root
has since released the page, reject an old retirement by receipt identity.
Checking only that the key is now unused would delete the wrong birth.

Use the existing member indexes for the common intact case. On a split,
verify the selected omission inventory once per affected member and
unchanged frontier, then check each affected receipt. Bound the group by
available scratch. Measure extra inventory reads, held space, sync latency
and actual refill. Do not scan both inventories on every page lookup.

[RecurringRetirement.v](../../proofs/local-root/RecurringRetirement.v)
checks that every selected step preserves both copies for a live reference
and that no sequence after recreation reauthorizes the old retirement.
It assumes verified observations and unique receipt generations. A refused
step leaves the *selected* state unchanged, not necessarily the media.
The model does not prove complete root discovery, recoverability of a
partially written pair or sufficient space to finish the second inventory.

#### Admit standalone idle retirement without spending the pressure path

Standalone ublk currently calls the same retirement operation from its idle
timer and before a write or zero takes new append credit. The timer's
`try_lock` proves only that the Pool owner is available at that instant. It
does not reserve member service time, and the next foreground request can
arrive while retirement holds the owner. Keep the write and zero paths on
the existing space-pressure rule. An idle refusal must not lower their
reserve, cache a failed placement, or consume their attempt at this frontier.

Use the existing timer as the first bounded idle caller. Give it two charges:

1. **Nomination and planning.** Charge authenticated root and receipt walks,
   object reads, and temporary rows before doing the work. The existing row
   ceilings do not bound bytes: a large record can fit in one row. Charge the
   indexed lengths before materializing bodies, and stop on the first cost
   that the idle caller cannot cover. Do not spend nomination history on a
   partial graph. Do not fall back to another uncharged scan in the same turn.
2. **Installation.** Under the same exclusive owner, price the exact plan's
   predecessor replay, copies, staging, verification, and selector barriers.
   Bind the charge to the selected inventory and receipt, member identity,
   and append frontier. Reserve its full cost before the first data barrier
   or read-generation advance. If the owner needs repair or the predecessor
   is not yet a selected inventory, leave the attempt to the existing path.

Charge operations, bytes, memory, and durability barriers separately. Refill
idle credit from measured foreground demand and member service; one slow
barrier must not disappear inside a byte budget. Admit at most one plan per
member, and do not refund submitted work on refusal. An unchanged budget
refusal can suppress another idle scan at the same frontier until its credit
or inputs change; that suppression is separate from the owner's geometry
attempt cache. Never retain a planned successor across owner release without
revalidation. Once staging starts, finish verification and publication or
take the existing reopen fence. Do not cancel between selectors to meet a
timer deadline.

On small hosts, use the existing idle worker and plan, not a second scanner
or a thread per device. On wide or streaming systems, cap work ahead of
foreground requests and preserve a separate control and completion reserve;
averaging over spare members would hide a hot member's tail. These are
submission and memory limits, not latency guarantees. At equal durability,
an idle scheduler cannot fix a write path that loses to OpenZFS before any
checkpoint runs. First reduce the measured foreground cost. Qualify runtime
admission with a workload that actually selects inventories, including exact
reopen and a write-pressure retry after idle refusal. Compare throughput and
tail latency with the same guarantees, not with a run that never reclaims.

### Check erasure placement against the losses the policy names

A healthy stripe is not evidence that it can survive a controller, rack, or
power-feed loss. The [local Pool admission rule](../../proofs/local-root/LocalPoolFailureDomain.v)
permits device-level placement; it does not establish higher failure domains.
Keep that rule. A higher-level policy needs authoritative member incarnations,
topology, and loss scenarios. Do not infer independence from distinct device
paths or treat unknown membership as a separate domain.

For a codec that can reconstruct from any `k` verified distinct indices,
check the exact stripe assignment against every required loss. Combine
causes by union of their affected members. A layout with two shards in each
of three racks can survive any one rack loss with `4+2`, but cannot survive
a shared feed that takes one shard from each rack. Two copies of one index
are still one decoding input. Count only eligible targets with verified
identity and integrity. A serving copy that isn't a stripe target does not
count toward its protection.

[EcFailureEnvelope.v](../../proofs/local-root/EcFailureEnvelope.v) checks
whether bounded loss sets leave enough distinct indices. It also checks
that each required loss is covered by a checked loss on the stripe's member
rows. A larger loss can cover a subset for shard counting, not for quorum
or network availability. The model assumes the required scenarios are
complete and the revision binds the exact topology, policy, and stripe
assignment. It cannot discover an unknown shared controller or verify a
physical failure. Check access to the selected root, metadata, keys, and
serving authority separately. Also check that all affected stripes can be
restored together; the survival test supplies neither capacity nor a
repair deadline.

The [raw `4+2` loop fixture](../../validation/performance/hosted-singleton/EC-RACK-FEED.md)
checked this distinction using each receipt's actual shard assignment.
Ordinary reads reconstructed with four verified bodies but returned no
payload with three. All member labels and receipt frames remained present;
this is evidence for body reconstruction, not degraded import or a
higher-level placement guarantee. With members omitted, the separate
[cold `4+2` fixture](../../validation/performance/hosted-singleton/EC-COLD-ROSTER.md)
reconstructed both root payloads with four survivors, but strict canonical
selection refused the absent targets. Keep that refusal. A degraded open
needs evidence that the surviving decision was selected, not just enough
shards to reconstruct its bytes. The [hidden-choice fixture](../../validation/performance/hosted-singleton/EC-HIDDEN-CHOICE.md)
showed why: the same four survivors held the exact prepare at two cuts
that recovered different roots with the complete roster. If any two
members can be omitted, three distinct copies are the lower bound for
availability of a completed decision witness, not a protocol for
interrupted publication. The [interruption model](ec-interrupted-decision.md)
requires a durable guard before any decision can exist. A partial roster
cannot read pending or torn evidence as proof of the predecessor. Keep
refusing until surviving evidence establishes the current attempt and its
exact decision, including across successive publications.

Start with a bounded direct check of the named cases and no extra work on
healthy reads. For larger layouts, compile loss masks at the policy or
topology change and verify coverage before reusing them. Cap mask size,
stripe width, and total validation work; a cross-product scan for every
write is not the scalable path. If validation cannot stay within budget,
refuse the requested guarantee rather than dropping a loss case. Rank
eligible placements for locality or load only after this check. Compare
with OpenZFS or Ceph at the same failure envelope, including degraded
serving and restoration cost. File-backed fault fixtures can test the
receipt and fail-closed paths, not independence of actual racks or feeds.

#### Recover a mounted content body without weakening placement authority

Separate two results: **the selected bytes are readable** and **every
placement target has a verified body**. The first is not evidence for the
second. Ordinary `Pool::get` can recover one damaged shard in `2+1`. The
mounted filesystem instead calls `Pool::get_with_current_receipt` through
`MountedContentReadAuthority`. In two read-only FUSE trials, one damaged
body was enough to return `EIO` (`tidefs/tidefs@ccd90089d`).

Use a distinct read mode for serving a committed file range from a settled
read-only Pool. Start with exactly three online direct raw members whose
GUIDs and label indices match the durable `2+1` roster. Require converged
generation authority and no retirement, replacement, rebuild, or reopen
fence. The mounted owner opts in only for the chunk body under its current
manifest. Manifest and redirect-target reads, writable mounts, write
predecessor capture, writable recovery, and all publication
and repair remain on their existing paths. Do not retry a generic strict
error through `Pool::get`.

1. Use the existing strict receipt observer. Require the exact selected
   receipt on all three distinct targets, refuse committed deletion, check
   replay authority and geometry, and bind the receipt to the manifest's
   chunk key and exact nonzero generation. Bound the encoded length by the
   selected filesystem grain and frame overhead before allocating shard
   buffers. Do not use the rebuild generation exception in this mode.
2. Read the named shard records. Only a payload checksum failure on an
   otherwise identified current shard may become an erasure. An absent
   record, stale location, wrong stored digest, inconsistent frame, or I/O
   failure stays a refusal. Require at least two verified, distinct indices,
   and check the decoded length and full logical receipt digest.
3. Use a second strict receipt observation before returning the frame to the
   mounted owner. It must independently confirm all three copies of the same
   receipt. The owner verifies the filesystem chunk checksum, identity and
   frame before returning bytes. Do not export reconstruction as verification
   of full protection or publish a shard, receipt, root, cache entry, or
   repair ticket from this path.

Share the receipt checks and decode machinery with the strict path. Keep
the healthy path to one pair of receipt observations and one body read per
target; do not read twice by trying strict verification first. When a body
fails its checksum, reuse the existing bounded parity budget; use the inline
fallback rather than queueing speculative reads or adding threads. Start
with one chunk in flight per request on this path. This adds no dedicated
pool, background scanner or extra ready buffers on small hosts. At larger
scale the synchronous owner and all-body healthy read still limit throughput;
this is an availability repair, not the streaming design or a rack-loss
guarantee. A detached healthy read path needs its own pinned authority and
bounded byte budget. It must not be justified by this fault result.

[EcReadIntegrityErasure.v](../../proofs/local-root/EcReadIntegrityErasure.v)
models the two complete receipt observations, verified shard count and final
checks. It assumes correct target/record classification and does not prove
the carrier. Before enabling the mode, verify exact mounted bytes with one
damaged body, refusal with two or with absent or damaged receipt evidence,
and unchanged member bytes across the reads. Check strict predecessor and
reopen behavior independently. Compare the healthy direct-read path with its
parent and matched OpenZFS RAIDZ1, and publish the damaged-body results
separately. The existing healthy comparisons miss the OpenZFS target; no
Ceph, multi-rack, or supercomputer parity follows from this design.

Cold read-only import can use the same chunk verifier for the exact
current canonical filesystem on those complete raw members, with no pending
intent work. Verify the signed transaction, its metadata and content manifests
before exposing the mount. Retained-root, scrub and publication verification
must not infer full protection from that result. A failed check refuses the
selected root rather than selecting an older one.

#### Fund the whole repair before promising restoration

Surviving a loss does not mean the remaining topology can restore the same
protection. After a rack loss, `4+2` spread across three racks can still
read from four shards. It cannot put all six shards on two remaining racks
with at most two on either rack. Use an eligible spare rack, remain degraded,
or qualify a different layout against the same loss policy. Do not count a
replacement on an ineligible member as restored protection.

For each promised loss, build one assignment for **all** affected stripes.
Derive the required work from the selected stripe inventory and the exact
loss history, not from the assignment. In the first design, keep the same
layout and give each required shard a unique work ID bound to its stripe
incarnation and index. In canonical order, match each required ID to exactly
one assignment. Reject an omission, duplicate, or extra row. Derive each
charge from the work and eligible destination rather than trusting a byte
count supplied by the worker. For each stripe, keep the exact surviving
rows and substitute only the missing indices. Check the resulting stripe
against the required losses on its projected topology. Include the new
members in the loss masks; masks compiled for the old stripe alone can
miss a destination. In a `3+2` stripe, two moves to a rack that already
holds one surviving shard can each pass in isolation but fail together:
losing that rack would leave only two shards.

[EcFailureEnvelope.v](../../proofs/local-root/EcFailureEnvelope.v) checks
that the projection preserves surviving rows, fills exactly the missing
indices, and survives every required loss. It assumes a selected stripe
with one row per index and complete loss cases. Use the same assignment
for capacity and loss checks. A passing projection qualifies the plan,
not the repair: report restored protection only after exact destination
readback and durable selection, and recheck if placement or policy changes.

Count physical charges per eligible destination, including frame overhead,
padding, and allocation granularity. Even a serial repair needs that joint
space: each selected replacement remains occupied. Two stripes each needing
3 GiB do not fit on the same 4 GiB spare. Select concrete destinations, and
do not count expected frees before the allocator can actually reuse them.
Charge what the chosen repair path actually rewrites. The Linux raw `2+1`
Pool regression rebuilt one missing shard but installed all three shard
records and a replacement receipt. That is 384 KiB of stored payload for
one 256 KiB logical object, before framing and receipt work. The current
full rewrite is the control, not a higher-domain repair result.

Distinguish a same-target refill from a placement change. The existing
ordinary erasure receipt binds the member GUID, shard index, role, and
stored digest, not a raw allocation birth. A Linux raw `2+1` diagnostic
restored a missing body with identical bytes in a fresh record on the
same member. The original receipt verified the object live and after
read-only reopen; a refill with one changed byte was refused. An unchanged
receipt can therefore establish readable content under the same placement,
not prove which physical birth was installed or authorize its retirement.
The diagnostic does not establish a safe refill protocol. A later Linux
trial restricted refill to one absent indexed shard on a complete,
settled raw `2+1` roster. It checked the rebuilt digest, appended and
flushed only that shard, then reread its exact indexed record from the
member and confirmed the receipt had not changed. Read-only reopen
recovered that record, the same receipt and survivor locations, and the
exact payload. The `256 KiB` trial wrote `128 KiB` of shard data rather
than `384 KiB`; avoiding survivor writes also avoids consuming their append
space when they cannot hold a full repair. The trial did not cover that
space-pressure case, power interruption, or a matched OpenZFS or Ceph
workload. Production still uses full-stripe repair.

For a missing-shard-only candidate, keep the exact checked survivor births
protected. A same-target refill would need its own install, flush, exact
record readback, and allocator/recovery proof; the unchanged receipt alone
is not that proof. A change of member or placement needs a valid successor
receipt and a selection that binds the retained and new records. Compute
retirement from exact births no longer protected. The full-rewrite path
queues old shard lifetimes across the stripe; reusing that handoff unchanged
would also queue the survivor births. In the raw `2+1` diagnostic, drain
acknowledged only the superseded birth and left both current births queued.
This guard consults the member's current record index and snapshot pins;
it does not revalidate the Pool's selected target list. Drain only made
the acknowledged birth eligible for later omission, not physical reuse.
Keep the guard, but do not spend queue capacity on retained records.

Do not append another refill over an indexed but unverified birth.
Raw replay indexes a PUT once it can verify the header and footer; it
does not check the integrity trailer at that point. On Linux, copying
the actual refill up to the first trailer byte made the previously
readable stripe refuse an ordinary read. Copying half the trailer
instead reached a different error (a record digest mismatch), and the
ordinary read reconstructed from the two survivors. The strict read
refused both cuts. The selected receipt and survivor births did not
change. Neither the index nor a successful reconstruction establishes
restored protection.

For a future same-target refill from **absence**, keep the candidate
invisible to replay until the complete body and trailer are durable. A
footer written last is one option only if the owner can rule out a
matching stale footer at that exact birth, keep later appends behind
the candidate, and verify the selected record after sealing it. Price
any stale-footer invalidation, preparation, and seal barriers before
admission. This ordering does not clear an already indexed bad birth.
Do not broaden ordinary read error handling as a shortcut: that would
also change how unrelated malformed frames are treated. The model in
[EcRepairRetirement.v](../../proofs/local-root/EcRepairRetirement.v)
checks the visibility condition assuming stable survivors and an unchanged
receipt; it does not prove that the writer or medium enforces it.

Cold Linux replay confirms the existing frame can express both states
without changing the format. With the verified body and trailer in place,
an absent or nonmatching footer kept the shard out of the replay index;
the complete footer admitted the exact shard. The injected matching old
footer exposed the incomplete frame, so merely writing the footer last
is not enough. Treat this as a persisted-image result. A writer still
needs to prove the invalid footer survives until preparation is durable,
and to account for the zero successor header and the append frontier.

Do not use the canonical Pool receipt selector to hide an ordinary shard
PUT. Raw replay treats that selector's receipt key specially, but indexes
ordinary PUTs by their own header and footer. Staging under a different
key would also require a new mapping that ordinary reads, strict reads,
and reclaim all honor. For an absent same-target shard, prefer the existing
record shape if a funded writer can prove its ordering. Do not introduce
another selector or background worker while there is no product repair
caller for this path. This decision does not change the separate protocol
needed to retire an already indexed bad birth.

**Is this good enough?** A smaller repair write can help a cheap device
and reduce rebuild traffic, but extra serial barriers can erase that
win on small shards. Test isolated repair latency and sustained rebuild
under demand. At scale, batch only candidates whose preparation and
selection order can be recovered independently; do not hold the Pool
owner across a whole rebuild. Compare restored protection and the full
rebuild cost, including space reuse, before claiming an advantage over
OpenZFS or Ceph.

[EcRepairRetirement.v](../../proofs/local-root/EcRepairRetirement.v)
checks the retirement decision after verified selection: subtract the
successor's exact births and every retained view's exact births from the
old stripe. Admit the entire difference or none of it. Before selecting a
repair, reserve space for its durable retirement obligation. Missing
protection evidence or insufficient queue credit leaves that obligation
pending; it does not undo a successful repair. Fence this decision with a
protection revision that also changes when a relevant hold changes, even
if the selected receipt has not changed. Before applying the decision or
omitting data, the owner must exclude intervening protection changes or
check again. Releasing a retained view needs a fresh retirement decision.
The model assumes exact identities and complete protection evidence for
the candidates; it does not derive that evidence or prove physical reuse.

The raw member's snapshot pin index can veto retirement by shard key, but
cannot identify a retained physical birth. In a Linux `2+1` diagnostic,
one pin held two superseded records of the same shard. An in-memory release
let neither row drain; after the release was synced and reopened, both
rows were acknowledged, with no blocks freed. Keep this key-level veto.
An absent pin is not evidence that no retained root references the birth,
and the member's pin epoch is not a Pool-wide protection revision. If the
owner cannot account for all retained views, withhold exact clearance and
keep the pending work charged rather than treating an empty pin lookup as
a complete answer.

The existing named-history retirement path does not supply that evidence
for erasure repair. It verifies the current root and visits only
receipt-selected predecessors on a single raw member. The returned
exclusive Pool borrow keeps that evidence in scope through selection. In
the Linux pressure diagnostic, the single-member control found its prior
selected root, but the raw `2+1` Pool returned no witness and visited no
history. Treat this as unsupported scope, not an empty retained view.
Ordinary member checkpoint pressure does not grant Pool-level retirement
authority. Do not select a partial-repair variant that depends on this
witness or count space it would have returned; keep the existing repair
path where it meets the requested guarantees.

Bound the work by querying the owner's protection index for only the old
stripe's exact births. Do not scan all retained roots per stripe or add a
Pool-wide scan to foreground I/O. If the index cannot answer exactly within
budget, leave retirement pending and bound further repair admission by the
remaining reserve. Cheap systems benefit only if the saved survivor writes
exceed the lookup and durable metadata costs. Large rebuilds also need to
prepare independent stripes in parallel without holding the publication
owner across those reads; measure contention at the final fence. Compare
with the full rewrite through repair and queue drain at equal guarantees
before drawing any OpenZFS or Ceph conclusion. Test interrupted installation,
strict reopen, and reclaim with both survivor births still selected before
claiming a write saving or restored protection.

Keep scratch, provider slots, and publication credit separate from these
payload charges. The [restoration service check](ec-restoration-service.md)
requires reserved service on the exact assignment and a time bound through
verified selection. A space budget cannot establish a repair deadline.

Sum the assignments for each loss history per destination, then take the
maximum across alternatives and add the outstanding charges once. Use
capacity before those charges, but after unrelated commitments. Share the
reserve only when the alternative histories cannot run concurrently. If policy
covers a second loss before the first repair settles, count the combined
history, including the first repair's outstanding allocations. Once an
assignment starts, convert its reserve to exact allocation charges in the
same owner decision; do not charge the same rows again as pending work or
release them on an uncertain outcome. A worker cannot take a different spare
unless the publisher revalidates the remaining assignment as a whole.

[EcRestorationCapacity.v](../../proofs/local-root/EcRestorationCapacity.v)
checks exact work coverage and per-destination capacity on the resulting
charges. It assumes the inventory supplies the complete, unique work list
for each promised history and that the supplied costs are exact. It does
not establish topology, joint placement legality, physical reservation, or
which histories can overlap. Bind all checks to the same selected inventory,
topology, and policy revision; a truncated inventory scan is not an empty
work list. This check is not a solver, a scheduler, or proof of recovery.

On small hosts, check a bounded repair group with one ordered pass and fixed
shares or checked common reserves. At checkpoint scale, partition validation
by stripe group and reduce charges per destination across the whole history
before granting credit. Do not promise restoration one group at a time
against the same spare capacity. Keep the planner off healthy reads. A
bounded search that cannot find a valid assignment leaves the policy
unqualified; it does not prove that no assignment exists.
Before claiming an advantage over OpenZFS or Ceph, compare the same loss and
restored protection. Count time to full repair and foreground p95, and check
that encode, device and network I/O, and commit capacity are all sustained
through the drain. If only survival is funded, report that distinction.

### Measure payback before changing the serving path

Keep the authoritative read path as the default. Measure the work an option
would remove: map and receipt lookups, origin reads, decode, verification,
transfers, and queue wait. A warm payload hit can leave all the map and
voter work in place. The fixed-slot peer RAM trial recorded at
`tidefs/tidefs@ae6418a5c` isolated residency but did not establish latency
isolation. Do not use a hit rate as a latency or durability result. In the
[fresh auxiliary-pack trial](../../validation/auxiliary-pack-zvol/README.md#measure-fresh-pack-payback-from-attachment),
only one of four matched pairs reduced caller wait without a p95
regression in both windows, despite heavy pack use. That does not
supply a conservative benefit bound for automatic retention or movement.

| Optional action | When to propose it | Authority that still decides |
| --- | --- | --- |
| Retain a clean immutable copy | Demand reuse pays for fill, verification, and eviction. | An exact authorized view and reference decide whether a hit can serve. Losing the copy is a miss. |
| Request a read delegation | The cheaper options cannot meet the objective, and repeated authority work is measured. Count grant, recall, and drain. Do not request one when an incompatible writer is waiting. | The ordered grant and return protocol decides. Retaining bytes after return does not extend the grant. |
| Move durable data to another tier | Eligible nonmoving routes are insufficient, and the gain pays for copy, publication, retained overlap, and retirement. | The rebake publisher checks the exact source, policy, and verified destination. Only later retirement and allocation make space reusable. |

Use a bounded sample table per Pool, keyed by comparable workload, size,
load, and lifetime. Bind each proposal to its exact source, owner, policy,
topology, and observation window. Compare against the best eligible cheaper
route using the same offered request list, starting cache state, competing
I/O, protection, and deadline. Include fallback in the original request's
wait. Report refusals and unfinished requests. Stop the trial on any
correctness failure; incomplete or unmatched windows cannot justify
escalation. Do not count speculative fills as demand. When options share demand or resources, use
[the marginal comparison](adaptive-marginal-payback.md) against the active
policy. Do not add savings from separate solo trials.

Require a lower bound on caller wait saved to exceed an upper bound on
induced wait plus a positive margin. Count setup, verification, fallback,
and displaced foreground or repair work through the drain, once each.
Check p95 and service floors separately; a lower mean cannot buy a tail
regression. Reserve memory, allocation, worker, and directional network
credit before dispatch. Unknown, stale, or contradictory bounds keep the
ordinary route. A trial requires its own small budget, not permission to
repeat the extra work on every read.

[AdaptiveServingPlacement.v](../../proofs/local-root/AdaptiveServingPlacement.v)
checks the measured proposal gate, including matched completed demand,
positive margin, and an adequate cheaper alternative blocking a tier move.
It assumes the measurements and forecast bounds; it does not estimate
confidence or authorize a grant or locator.

#### Require fresh demand after a change

Retain at most the last two completed windows per entry in the bounded
sample table. Bind the entry to the candidate action and direction, exact
source view, owner incarnation, policy, topology, and measured workload.
If the table cannot hold the entry, leave the ordinary route in place.
Use the owner's monotonic clock and consecutive window numbers, including
failed and incomplete windows. For a new read grant or tier move, require
two consecutive, nonoverlapping passing windows in that same scope. Check
both against a predeclared age limit at acceptance, not only when the
sampler posts them. A failed or missing window breaks the streak. Do not
start more trial work to rescue an expired window. This gate does not delay
serving an already authorized hit or using the ordinary route.

Accept a proposal and consume its two windows in one owner interval, with
current credit and no conflicting optional action in flight for that source.
Changing direction does not free an in-flight slot or its charges. On
refusal, keep the ordinary route. Once accepted, neither window can
authorize another attempt, even if the action fails. Keep credit charged
until I/O, grant recall, or retirement actually finishes. Pressure
immediately stops new optional work; restart observation
only after pressure drops below the low watermark and any accepted work
settles. A new owner, source, policy, topology, or direction discards the old
windows rather than reinterpreting them. After a selection, drain, or
pressure recovery, start the next windows after a configured positive
cooldown. A selected move is neither undone nor refunded by this gate:
reversal requires new evidence and a separately authorized commit. Required
repair is not optional and does not wait for this observation cycle.

[AdaptiveFeedbackWindow.v](../../proofs/local-root/AdaptiveFeedbackWindow.v)
checks the acceptance rule, including the recovery cut and the consumed
window boundary. It assumes the caller supplies the current scope, pressure
and in-flight state, the monotonic timestamps, the post-cooldown cut, and
the measured result of each window. It does not choose thresholds or grant
authority. Keep sampling off the owner and request path except for bounded
counter updates and the final admission check. This trades slower promotion
for less grant churn and fewer speculative copies. Set no optional policy
by default until a real carrier shows that sustained reuse pays for the
extra observation and drain work.

On small hosts, a zero optional budget keeps normal reads and recovery
working without another service or accelerator. On many-host workloads,
keep samples local and bounded, and measure other readers, writers, and
repair on the shared directions before claiming better scaling. Compare
with OpenZFS or Ceph at equal guarantees, including first fill and cleanup.
Prefer removing repeated work from the authoritative path if the proposed
copy or grant would leave the measured bottleneck in place.

### Host execution and ownership

Use distinct host-wide foreground read and write pools across all mounted
owners. Prefer bounded batches in registered input/result slots with exact
incarnation and slot-use tickets; do not make a per-record socket or memcpy
round trip the required data path. Reuse the
[completion custody and lane-budget design](local-fuse-concurrency.md#host-executor-completion-custody):
charge jobs, bytes, descriptors and eventual completion before submission;
keep independent control/drain progress; retain credits until terminal
provider release and consumption or discard. When a Pool is saturated,
backpressure its data ingress without running the request in a private
executor or blocking another Pool's control/completion reserve. Compare
registered shared buffers and any kernel-direct data plumbing on real
members before choosing the transport. Cancellation is not terminal release.

Keep frame preparation distinct from writing. The mounted first-chunk
trial sends a sealed input and an empty result buffer to the shared frame
lane, with no member descriptor or import lock. The Pool continuation
checks the sealed result's geometry, identity and framing metadata. That
check makes the frame eligible to post, not authorized to write. Check the
current predecessor and writer authority in the same Pool owner interval as
the nonblocking post. If the socket refuses it before transferring any
rights, keep the input but recheck both on the next attempt. An accepted
post still needs terminal media completion; do not retry an uncertain post.
Only the write lane receives
the exact member and import descriptions; it still performs the write,
data barrier and readback. The Pool owns receipt acceptance and root
selection. [DetachedFrameHandoff.v](../../proofs/local-root/DetachedFrameHandoff.v)
models the identity and custody ordering, not correctness of the digest
implementation or the kernel transport. The trial still assembles the
filesystem chunk in ingress, uses per-job copies before the sealed handoff,
and does not implement the registered-slot or demand-scaling design.

Consume the newly applied first-chunk receipt directly when constructing
its manifest. Bind the prepared chunk to the receipt's scoped key, encoded
length and digests, and compare the exact installed locator and receipt
identity with the current Pool index. If that identity has moved, use the
strict existing path. The stable body and receipt readbacks still run;
only redundant publication reads are avoided. User reads and recovery
still verify the payload normally. The existing
[RetainedEntryEvidence.v](../../proofs/local-root/RetainedEntryEvidence.v)
model requires the full reference and the current birth to agree; it does
not model the disk or digest implementation. Neither the receipt nor the
manifest selects the inode version by itself.

A small immutable first-chunk manifest and its receipt can follow the
leaf pair on the same delegated ticket. Spend already durable receipt
generation credit and require all four locations to fit one clean window.
Apply their exact indexed identities together after full stable readback;
application precedes filesystem acceptance but does not publish an inode.
At reopen, a replayed prefix or the complete bundle still needs the
selected root. [DetachedReceiptFrontier.v](../../proofs/local-root/DetachedReceiptFrontier.v)
models ticket retirement and the separate selection decision. The trial
leaves normal manifest fallback and root selection on their existing paths.

Allow an ordinary write-through request to use the qualified first-chunk
route without requiring `O_DIRECT`. After filesystem acceptance, run the
same adapter dirty-range and cache transition as the synchronous
write-through path before publishing the FUSE reply. Do not use the
ordinary append admission gate for a detached body: it can run on a
reserved disjoint range while another append holds the frontier. The
body still needs writable authority and capacity admission. Keep requests
that depend on kernel writeback-cache, cache fill, append or synchronous
open flags on their existing paths. Moving body materialization to WRITE
changes its latency boundary; compare both modes through explicit sync.

Do not retain a maximum-sized request buffer on each media worker.
Bound scratch independently of request size and use positioned pieces
for large requests. A stable write takes immutable, length-checked input
and compares the entire member range after the barrier. A failed or
interrupted piece is not a terminal success, and the same import custody
covers the entire request. This does not account for queued or client-owned
bytes; reserve those separately. Measure the extra syscall and input-read
cost before adopting a scratch size for production.

For detached preparation and body I/O, acquire node credit before
reserving a body range or allocating transfer buffers. Charge enough
for the bounded encoded input, framed output, and witness to coexist.
Send the same credit with each provider handoff. Owner exit must not
return a credit still held by a provider. Leave parked ingress input
under separate admission, and revalidate the Pool predecessor when a
request retries. A node credit grants neither media range nor root
authority.

Separate kernel ingress from Pool scheduling when testing independence.
In the Linux 6.8 held-frame trial, the extending direct write had
already reached FUSE, but `vfs_setxattr` on the same inode did not
send a `SETXATTR` until the write was released. The same operation on
another inode reached `/dev/fuse` and completed during the hold. Use
independent inodes for the foreground progress gate. Exercise a stale
predecessor through a path that actually permits a concurrent change;
a timeout before ingress is not a revalidation test.

A configured detached-body slot must have a stable identity for the
provider lifetime. Pin the original file at startup and verify the
received descriptor against that set before frame computation or body
I/O. A pathname replacement is not a new credit, and refusal must not
return the old provider's live credit. Start a new policy only after the
previous generation drains; the tested prototype does not implement a
live policy handoff.

Treat the host runtime directory as a stable restart anchor. The
provider takes exclusive startup admission; imported Pools and pending
operations retain shared generation descriptions. Removing stale socket
names is not a handoff. If the provider dies, refuse replacement on that
anchor until the last old client has drained. Reopen through Pool recovery
before submitting through the new provider. The prototype does not support
replacing the runtime directory or moving live clients to another generation.

From FUSE, keep incoming bytes borrowed until the Pool can charge
an owned detached payload. Share that budget across attached datasets.
Keep the same copy through reply reconciliation or fallback; cancellation
returns the charge only when it discards the copy. This charge does not
replace the node charge for transfer buffers retained by the provider.

On the local Linux import path, pass the provider a shared lock on the
exact admitted import record. Takeover and clean export require the
conflicting exclusive lock. The provider must retain that open file
description until its last operation is terminal. This is a coarse
Pool-level exclusion at owner turnover, not a per-extent allocator lease
while the owner is alive. The [mounted test](../../validation/import-provider-custody/README.md)
checks the import transition; it does not qualify the future data transport.

Scrub/repair, trim and rebalance/rebake each have a separate lane and a
minimum progress budget. They verify or prepare against pinned state and
return ownership changes to the same Pool publisher. Shared compute pools
serve actual batches in both codec and crypto directions, checksums and
parity, with demand-driven activation under configured Pool and per-node
limits. Release the pipeline execution slot while compute runs, but
[keep the continuation charged to its source lane](local-fuse-concurrency.md#return-from-a-shared-transform-without-new-ingress-credit).
No default CPU affinity. Preserve the `tidefsd
<poolname>` lifecycle and control semantics; the shared service is never
an import owner. This first design does not select a clustered transport,
quorum rule or physical power-loss model beyond the existing product
contracts. Qualify those separately.

## First implementation and tests that can reject it

[IndependentPlacementCommit.v](../../proofs/local-root/IndependentPlacementCommit.v)
models a deliberately small part of this seam: recovery ignores complete
unselected writes, a selected but unverified successor refuses, and the
publisher requires the current predecessor and the exact durable births it
names. It distinguishes physically out-of-order independent work from a
missing logical dependency. Allocator exclusion, retirement, provider
release, media barriers, and carrier behavior are outside that model.

- **Prove the reservation/publication seam first.** Use the current Pool
  allocator, Runtime capability and selector where their semantics fit.
  Model two operations reserving disjoint extents, reverse completion,
  predecessor selection, retirement and owner takeover. Include an
  unpublished but fully written successor, partial publication, live
  provider after owner stop, interrupted trim, and a subsequent allocation
  at the same address. Compare exact state before/after, not just a count
  of worker threads. Coordinate with the current raw-range/reuse owner:
  the allocator implements exact reservations and reuse; this design owns
  how ordinary mounted work consumes them and how commits select them.
- **Run one ordinary singleton vertical slice.** On disposable Linux FUSE,
  hold file A's actual member operation, then require file B's ordinary
  write to complete physical placement on the *same* member before
  release. Prove neither sync crosses its own required dependencies, and
  that a deliberately dependent B does not acknowledge before A. Do not
  force FIFO across independent files just to satisfy this test. An
  unrelated cold read must also finish. Repeat with separate owners
  and one-vs-two worker controls, and with an overlapping write, refusal,
  ENOSPC, owner death and provider/service death. Reopen after cuts before
  and after each persistence boundary, verify acknowledged bytes plus
  predecessor/snapshot guards, then reuse the region and reopen again.
  Distinguish VM power cut, owner kill, and physical-drive behavior.
  The [buffered singleton experiment](../../validation/performance/hosted-singleton/BUFFERED-SELECTION.md)
  passes the cut with A held before its body write. The
  [canonical selector hold](../../validation/performance/hosted-singleton/SELECTOR-HOLD.md)
  fails the same-mount progress gate at a different boundary: B waits in
  the kernel before its WRITE reaches the owner. Merely sending selector
  I/O to the host provider and joining inside the FUSE callback cannot fix
  this. First detach a bounded exact selector continuation after prepare;
  keep the one publication ticket and append exclusion, and let an
  independent reserved body install without borrowing either. On return,
  recheck the owner, member, selector generation, prepared receipt birth,
  and both exact copy results before applying the selection. A second
  root selection or barrier acknowledgment still waits, not a second
  body's disjoint write and readback.
- **Qualify cost and exit the old path.** On matched disposable storage,
  alternate current TideFS, redesigned TideFS and OpenZFS per the
  [performance policy](../TEST_SIGNAL_POLICY.md#performance-acceptance).
  Measure 1/2/4/8 clients, first and repeated reads, a serial durable writer,
  independent concurrent syncs, Linux selftests extract and drain, and
  repeated fill/free/scrub under pressure. Report throughput, p95, backing
  barriers, owner-held time, bytes copied, handoffs and write amplification;
  phase counters attribute a failure but do not replace exact readback or
  the representative OpenZFS throughput/p95 and timed xfstests gates.
  A design that preserves correctness but only scales queue depth, moves
  the pressure cliff, or loses to the unchanged path stays off master.

This proposal does not authorize an old/new runtime selector or a new
on-disk version number. Before a format-changing cutover, inventory every
active producer, importer, checker, replay and repair reader, and each named
operator-owned data boundary. Regenerate disposable fixtures; preserve or
provide an explicit approved path for real operator data under the
[Unreleased Authority Policy](../UNRELEASED_AUTHORITY_POLICY.md). Until then,
keep experiments on isolated media. Back out by retaining the installed
product, not by asking an older binary to import experimental media.

[zfs-txg]: https://github.com/openzfs/zfs/blob/zfs-2.4.1/module/zfs/txg.c
[zfs-zil]: https://github.com/openzfs/zfs/blob/zfs-2.4.1/module/zfs/zil.c

[ceph-architecture]: https://docs.ceph.com/en/squid/architecture/
[ceph-mds]: https://docs.ceph.com/en/squid/cephfs/multimds/

### Measure the extent overlap check during mounted recovery

The V2 extent tree checks every pair of incoming ranges before it sorts
and merges them. Cold allocator hydration calls the same insertion path
with the rows from each decoded extent map. The trial reuses the sort
and checks only neighboring ranges. It retains the existing checked
ends, merge, rebuild, and disk format. V1 and V3 are unchanged.

The trial exercised the new check on mounted writes and compared both
checks during read-only import of the same selected images after owner
loss. All 24 imports verified exact live bytes, block counts, and prior
snapshots. The old and new checks processed the same row counts. The
median sort and overlap check for 102 rows fell from 35.8 to 3.7 µs.
Full mount medians were 510 and 502 ms; the three runs per arm varied
more than that difference. The comparison does not establish a mount
speedup or measure power-loss recovery.

The extent-map suite passed 441 tests. The Rocq model checks that a
sorted chain of positive, non-overlapping neighboring ranges contains
no overlap, and that a failed neighbor check identifies an overlap.
It does not prove the Rust implementation or measure recovery cost.
Keep the change private. The result points to larger work in decoding
and replay, not further tuning of this check.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Private V2 change and model | `94e507a672828e33e1d6bff00be15d1788ab267b` |
| Private same-binary comparison | `ed393d1e6c05bacd1d4c9652de25570e2a8442ec` |
| Mounted results | `2fcdd7a2c0ddf1cce119f5a7af0596a90f89d4644b93a93d25ca3177bca8013f` |
| Extent-map test log | `18a638b9ccdd9783ea7345a43736530b6d6c190ae309cfd19c45e81398c10838` |
| Model compile and check | `35c752bee262c7fd989b2bb94a7dc3512ee9168fb5bb32ca98c4d76c1c4ae053` |

### Measure selected content verification during mounted reopen

For the dense 96 MiB image, TideFS spent 453 ms checking the selected
transaction against file content during a 519 ms read-only reopen.
The raw member scan took 13 ms and live allocator hydration took less
than 0.1 ms. The two 32 MiB logical files show why file size alone is
not a useful predictor: the dense file took 158 ms for the content
check, while the sparse file took 11 ms.

| Image | Mount ready (ms) | Pool open (ms) | Raw scan within Pool open (ms) | Manifest content check (ms) | Allocator hydration (ms) |
| --- | ---: | ---: | ---: | ---: | ---: |
| 2 MiB dense | 43.7 | 4.6 | 0.8 | 12.7 | 0.028 |
| 32 MiB dense | 221.9 | 21.3 | 5.1 | 157.8 | 0.036 |
| 32 MiB sparse | 37.3 | 3.8 | 0.7 | 10.5 | 0.028 |
| 96 MiB dense | 518.7 | 29.0 | 13.0 | 453.4 | 0.086 |

Each row reports the median of three read-only mounts following an
owner kill after acknowledged writes. These are warm host-cache
reopens with a new TideFS owner, not uncached device latency. Each
96 MiB read-only reopen replayed 3,369 raw frames with 1,850 framed
scan reads requesting 14.9 MB. The counters exclude later payload
verification. The writable follow-up on each image scanned the member
twice: once to probe mount access and again for the actual writable
open. The read-only path scanned once.

All 96 bounded payload verification waves ran on the 96 MiB image.
None declined or fell back. In a separate instrumented repeat, the
sums across those waves were 13.5–14.4 ms for planning and 406–516 ms
for reading, verifying, and joining; these are wall-clock phases, not
physical media latency. Both passes and the split-phase repeat verified
live bytes, block counts, and prior snapshots after the process cut.

Keep fresh receipt and payload validation at the recovery admission
boundary. A narrower next test can compare the current wave against
one that reuses the compact checksum already verified by the raw
frame reader. Preserve the independent receipt digest, chunk identity,
length, and strict ordered refusal behavior. Test wrong receipts and
corrupt selected chunks before claiming a mount improvement. This
census does not establish a performance result against OpenZFS.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Private phase diagnostics | `9c32448abed1bd6d8c8c97f4feb2892f516dfa02` |
| Four-image mounted recovery | `d2b5c0e57d596f9236a773a50f711ef46acd4ca7b4e46fa00976608f7f74cc22` |
| Verification wave counts | `e3c9a36c30ab2de25ad61868e4ae52d724a82105fd0f3d21837fbb941e7dae78` |
| Wave planning and worker join | `12ca77213736f83728ffc80e14b05499340517d282bf7d158d327a39ac8844d0` |
| Private split-phase diagnostics | `bfc22fa0fe8d7c9a694db2a88f5bd444450c9548` |

### Bound recovery verification across short files

Short files can fill the selected content check without using its
existing parallel windows. At the pinned revision below,
[`validate_transaction_manifest_matches_loaded_state_pool`](../../crates/tidefs-local-filesystem/src/recovery.rs)
walks inodes in order. For each file it loads and validates the current
content layout before checking its chunks.
[`verify_recovered_chunks`](../../crates/tidefs-local-filesystem/src/content.rs)
opens a parallel window only within one manifest of at least 8 MiB on
the strict path. It skips holes and requires two eligible records before
issuing a window. The separate read-only erasure path is not a candidate.

On disposable Linux FUSE, four fresh 512 MiB file-backed singleton
images held the same 16 MiB of dense payload, in one file or in 32 files
of 512 KiB. Each also held a small guard and a snapshot. In order
`1, 32, 32, 1`, the writer acknowledged three aligned 128 KiB overwrites
and was killed. A fresh owner reopened each image read-only three times.
All 12 mounts checked exact names, live bytes and block counts. The
first mount on each image also extracted every retained file and the
guard. A whole-member hash before and after the read-only mounts matched
on all four images.

| Files holding 16 MiB | Body check route per reopen, excluding guard | Mount ready, median (range), ms | File-content checks, median (range), ms | Median share of ready time |
| --- | --- | ---: | ---: | ---: |
| 1 | 16 parallel windows, 128 chunks, no declines | 407 (186–787) | 304 (91–448) | 63% |
| 32 | 32 serial checks, four chunks each | 378 (180–632) | 140 (108–531) | 56% |

The file-content timer includes layout reads, manifest entry construction
and chunk verification; it is not raw I/O or CPU time. The 56% is the
median of the per-mount ratios. Different manifests, receipt lookups and
physical layouts make these shapes unsuitable as a parallel-versus-serial
speed comparison. The samples use warm host caches and an unreserved
host; they are not a power-cut test or an OpenZFS result.

**Test bounded work across files, not a lower per-file threshold.** A
lower threshold still cannot use the parallel reader for one-chunk
files and can spend more on joins. Compare the strict path with a
window assembled from successive validated file layouts. Start with
at most eight exact chunk records and the existing 2 MiB raw pin limit.
Account for staged layout rows as well as payload pins. Bind each row
to the same selected Dataset and inode, data version, chunk index and
placement receipt as the original check. Import retains the same Pool
custody until all work returns. The owner checks results in the original
order; an ineligible or failed window must preserve the strict path's
read/refusal semantics and cannot confer write or repair authority.
Keep erasure, redirects requiring a second Pool lookup, scrub and any
nonterminal provider outside the initial fast path. Do not retain bodies
for foreground reads, skip any selected check or start another executor
per mount. This is recovery work, not evidence of shared foreground READ
routing.

Before a trial can advance, reproduce exact live and snapshot recovery,
including a damaged selected body, a mismatched receipt and errors on
both sides of a file boundary. Require refusal without media mutation
when the original path refuses. Then compare the same short-file image
shape against stock in alternating same-build and candidate/control runs.
Record readiness, first full verified read, member reads, planning time,
and peak staged bytes. Drop the change if it cannot improve readiness
beyond the same-build spread without making the first full read worse.
Use matched OpenZFS for the complete ready-through-read outcome before
promotion; keep clean-export and owner-loss results separate and report
which integrity checks each carrier performs.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Stock source | `0452adb50ef8d0004cefdc7a827ca4a98966459b` |
| Private phase diagnostics | `c89d54320235b0b8b0897a4fade3456ff48ed4cf` |
| Linux kernel | `7.0.0-44-generic` |
| Diagnostic binary | `f7a0778d6b118810fa2d17d6e4c71872973002029e8f4d714b7f426d4ce5641c` |
| Mounted driver | `7c3fec6d35cdd4a584170c15b588d1395fd7f639295fcb5338c5971519ac343a` |
| Twelve-reopen log | `148022d8e2a09c8ebc09836e4b2880c02aa87fb95a70af2affd9a563143ccf52` |

### Pair strict recovery checks for two short files

Pairing two short files helped readiness on the four-chunk layout in one
controlled run. It did not establish a general win through the first
full read. Keep the prototype off `master`.

The trial is opt-in and limited to selected read-only singleton recovery.
The Pool owner reads both exact layouts through the strict path. Each
nonempty file is at most 512 KiB, with up to four plain, non-hole chunks.
The trial checks the layout size against a 512-byte indexed quote before
reading it. The existing member reader selects at most eight exact chunk
records within its 2 MiB bound. It checks placement, generation, raw frame
checksum and payload digest, re-observes the receipt, and returns bytes
for the filesystem identity check. The trial reuses the already existing
recovery workers. The owner joins them, accepts only a complete pair and
keeps the original order of inode metadata checks. If any speculative
check fails, the owner uses the original strict path; the second file can
then be the first file of another attempted pair. Neither the worker nor
the speculative result owns selection. No foreground route, media format,
or snapshot loader changes. `ColdContentPair.v` checks ordered acceptance
and first refusal assuming a successful pair supplies the same content
rows. It does not prove that the member or the Rust code meets that premise.

Two 512 MiB file-backed images each held 16 files with one or four 128 KiB
chunks per file, plus a guard and a snapshot. After two acknowledged
overwrites, the test killed the writer and reopened each image in separate
read-only owners. The route checks observed eight successful pairs per
image. Both modes returned exact live names, bytes and block counts, and
extracted the exact retained files and guard on each image. Three body
faults covered the first file, the second, and both files. Both modes
refused each cut with the same strict payload error. The candidate tried
one, two and one pair respectively and accepted none. A flipped byte in
the later file's receipt stopped both modes at Pool assembly, before either
could check file content. That cut does not test a different, well-formed
receipt or distinguish the order of two different closure errors. Each
of the eight damaged-image reopens left its image byte-for-byte unchanged.
The restored image reopened and returned the exact data.

The initial timing screen had large same-mode swings. For the retest,
we paused only the idle benchmark burner during each timed window on the
owned Linux guest's hypervisor. We restored the service after each window
and verified it remained enabled with all 16 idle-class workers and no
restart timer. Each binary invocation had the same build and image as
its control. `S` is the serial short-file route; `P` enables pairing.
Values below follow run order. Through-read adds the first full verified
namespace and file read to readiness. The media were warm in the host
cache, but each read used a new FUSE mount. All 40 timed mounts read exact
live data and both images kept their whole-member hash.

| File KiB | Order | Ready (ms) | Through-read (ms) | Guest steal (%) |
| ---: | --- | ---: | ---: | ---: |
| 128 | 1 SS | 24.16 / 23.74 | 42.64 / 43.16 | 64.79 / 0.00 |
| 128 | 2 PP | 23.65 / 22.08 | 48.19 / 50.72 | 0.00 / 0.00 |
| 128 | 3 SP | 35.36 / 21.57 | 53.31 / 40.80 | 0.00 / 0.00 |
| 128 | 4 PS | 23.73 / 24.02 | 42.10 / 42.16 | 0.00 / 0.00 |
| 128 | 5 SP | 23.89 / 23.97 | 41.85 / 42.70 | 0.00 / 0.00 |
| 128 | 6 PS | 24.13 / 40.48 | 43.55 / 59.70 | 0.00 / 0.00 |
| 128 | 7 PS | 33.27 / 24.10 | 60.67 / 49.98 | 0.00 / 0.00 |
| 128 | 8 SP | 33.33 / 24.71 | 52.77 / 44.56 | 0.00 / 0.00 |
| 128 | 9 PP | 24.03 / 31.18 | 42.78 / 49.39 | 0.00 / 0.00 |
| 128 | 10 SS | 24.72 / 24.11 | 51.35 / 42.02 | 0.00 / 0.00 |
| 512 | 1 SS | 52.44 / 49.47 | 101.17 / 94.01 | 0.00 / 0.00 |
| 512 | 2 PP | 35.61 / 42.67 | 80.04 / 88.48 | 0.00 / 0.00 |
| 512 | 3 SP | 46.98 / 37.47 | 98.05 / 82.54 | 0.00 / 0.00 |
| 512 | 4 PS | 35.01 / 47.02 | 83.25 / 92.66 | 0.00 / 0.00 |
| 512 | 5 SP | 47.08 / 35.04 | 91.81 / 79.17 | 0.00 / 0.00 |
| 512 | 6 PS | 36.71 / 49.41 | 82.05 / 92.34 | 0.00 / 0.00 |
| 512 | 7 PS | 34.33 / 49.13 | 89.47 / 93.40 | 0.00 / 0.00 |
| 512 | 8 SP | 46.42 / 44.02 | 93.01 / 92.65 | 0.00 / 0.00 |
| 512 | 9 PP | 40.69 / 45.26 | 90.20 / 90.15 | 0.00 / 0.00 |
| 512 | 10 SS | 65.31 / 47.12 | 111.49 / 90.90 | 0.00 / 0.00 |

With one chunk per file, pairing won four of six comparisons on readiness
and four of six through-read. The mixed-pair medians were 13.5% and 7.9%
lower respectively, with same-mode controls showing changes of similar
size. With four chunks, pairing won six of six at both endpoints: 25.6%
lower median readiness and 10.6% lower median through-read. The gain
narrowed at the endpoint, and the same-mode through-read changes ranged
from 18.5% lower to 10.6% higher. All mixed pairs recorded zero guest
steal; the first serial/serial control did not. Keep that control visible;
steal is not a correction factor for elapsed application time.

The follow-up below tests a valid but mismatched receipt and establishes
first-error order for that cut. The independent-image repeat did not
reproduce a reliable gain through the first full read. Do not widen the
worker count or weaken the serial verifier to chase the mount-only number.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Private runtime and model | `6fbce4c55c29514ba708f523e8833b45c7c709b6` |
| Linux kernel | `7.0.0-44-generic` |
| Same-build binary | `eb8e9fcd42a44becc5675d0c500b6f8201ad7500db20ea305e6d4e0b920b5f33` |
| Qualification driver | `4f85fecba7fd30de40cbd6cc5ea2cc30b5f78f20872842261904b9c44f08af33` |
| Qualification log | `21888f6191be18b3c3688cd0ec79775390454c934998bd100347142ccd0f7247` |
| Timed driver | `d6e6b6c130935e029b78e6d8a927c236daf121bc42a9e395384e9e0dd068b32d` |
| Timed log | `c0b8dbc62aa6978bbd54719ec2b28a2245520668b5e812ea42fb8af96f1f8711` |
| Rocq compile and kernel check | `74e2d92e481dc171dc108726e8d4279470bf56ad53ed015f86b50da6deaa4f39` |

### Preserve the earlier refusal across a short-file pair

Both read-only FUSE recovery paths refused a later chunk whose current
receipt had a different generation, even though its bytes were unchanged.
With an earlier selected body damaged too, both reported the earlier
body error instead. Neither mounted the damaged images.

The fixture seeded four files and a guard on each of two new 512 MiB
file-backed singleton images. One layout used one 128 KiB chunk per file;
the other used four. After a snapshot and two acknowledged overwrites,
the fixture exported each Pool. The serial and paired paths reopened
both images read-only and recovered the exact live names, bytes and block
counts. Both also extracted the exact retained data and guard. Pairing
accepted two of two pairs on each unmodified image.

Under the normal offline import claim for the named singleton, the
fixture wrote the later selected chunk's exact bytes with ordinary Pool
placement, synced and exported. It verified that the canonical Pool
root bytes and receipt did not change. A separate strict read-only Pool
open accepted the new receipt and returned the same chunk bytes.

| Chunks per file | Selected generation | Valid current generation | Stale receipt alone | Earlier bad body plus later stale receipt |
| ---: | ---: | ---: | --- | --- |
| 1 | 137 | 4100 | Stale receipt, both paths | Earlier body error, both paths |
| 4 | 150 | 4100 | Stale receipt, both paths | Earlier body error, both paths |

Across the 12 refusals, both modes left the member hash unchanged.
Restoring just the damaged body brought back the stale-receipt error.
This differs from flipping a byte in the receipt itself, which failed
before the filesystem could check the selected chunk. No performance,
power-loss, or foreground scheduling claim follows from this test.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Selected runtime, unchanged | `6fbce4c55c29514ba708f523e8833b45c7c709b6` |
| Private offline fixture source | `d4dde1b6e8ffcc12ddffbe87a69faeb955691609` |
| Offline fixture binary | `ad434c8093b8474e2797fe1dc0d636a80840cd9fc85e0a771fbf123af3782285` |
| Mounted driver | `b89fb07495203b46207214e634b7a5d09a7c43e33e7219d0a9df8b81bf1326eb` |
| Mounted refusal log | `4c381405f21cd9075593224c9f4525055a2ef9559dc90d7dbe86701af2d8c0f2` |

### Repeat short-file recovery on independent images

Pairing did not reduce time through the first verified read reliably
across independent images. Keep the two-file runtime trial private.

Four independently seeded 512 MiB singleton images each held 16 files
with four 128 KiB chunks per file, plus a guard and a snapshot. After two
acknowledged overwrites, the writer was exported, killed, killed, or
exported, in image order. On each image the same binary ran two serial
(`SS`), two paired (`PP`), and four mixed controls (`SP` or `PS`). Each
control has two mounts; the table preserves their execution order.
Readiness and through-read start at the import launch. Through-read ends
at the exact live namespace, block-count and content check. Host caches
were warm; every mount had a fresh FUSE owner. The benchmark burner was
paused during each timed window, restarted before diagnostic mounts,
and independently checked after each window.

| Image and closure | Order | Ready (ms) | Through-read (ms) | Guest steal (%) |
| --- | --- | ---: | ---: | ---: |
| 1 export | SS | 80.78 / 253.10 | 149.72 / 390.95 | 8.33 / 30.92 |
| 1 export | SP | 111.72 / 215.79 | 340.23 / 557.42 | 30.00 / 30.73 |
| 1 export | PS | 108.52 / 96.96 | 526.43 / 226.61 | 26.42 / 18.12 |
| 1 export | PS | 140.14 / 160.21 | 367.65 / 783.05 | 29.55 / 30.74 |
| 1 export | SP | 49.69 / 46.00 | 106.13 / 113.12 | 1.61 / 0.00 |
| 1 export | PP | 54.68 / 49.11 | 124.99 / 95.21 | 2.67 / 0.00 |
| 2 kill | SS | 61.15 / 66.75 | 134.49 / 135.80 | 5.95 / 2.44 |
| 2 kill | SP | 54.67 / 53.42 | 121.50 / 118.88 | 2.78 / 2.82 |
| 2 kill | PS | 56.68 / 69.75 | 128.56 / 137.13 | 3.80 / 2.41 |
| 2 kill | PS | 56.75 / 52.99 | 121.53 / 107.83 | 1.39 / 1.56 |
| 2 kill | SP | 77.96 / 63.36 | 169.72 / 448.29 | 0.98 / 25.86 |
| 2 kill | PP | 40.61 / 54.73 | 88.31 / 151.67 | 0.00 / 2.17 |
| 3 kill | PP | 51.81 / 56.06 | 124.35 / 126.48 | 9.76 / 2.67 |
| 3 kill | PS | 55.86 / 77.18 | 141.81 / 374.68 | 2.33 / 13.67 |
| 3 kill | SP | 59.76 / 55.84 | 122.37 / 122.98 | 14.63 / 7.69 |
| 3 kill | SP | 103.88 / 178.98 | 675.59 / 423.97 | 33.10 / 28.92 |
| 3 kill | PS | 224.73 / 75.85 | 381.57 / 140.09 | 28.99 / 1.20 |
| 3 kill | SS | 75.88 / 75.71 | 144.35 / 146.93 | 4.40 / 1.15 |
| 4 export | PP | 53.19 / 48.01 | 112.32 / 103.21 | 15.38 / 1.61 |
| 4 export | PS | 42.47 / 56.61 | 95.00 / 115.12 | 0.00 / 1.47 |
| 4 export | SP | 57.94 / 54.08 | 122.91 / 105.66 | 0.00 / 0.00 |
| 4 export | SP | 54.63 / 51.90 | 113.47 / 115.10 | 1.49 / 1.49 |
| 4 export | PS | 50.94 / 69.41 | 114.19 / 126.88 | 1.49 / 0.00 |
| 4 export | SS | 55.96 / 48.75 | 110.13 / 111.20 | 1.54 / 0.00 |

| Image and closure | Mixed-pair median readiness change | Mixed-pair median through-read change | Pairing wins through-read |
| --- | ---: | ---: | ---: |
| 1 export | +2.3% | +35.2% | 1/4 |
| 2 kill | −10.5% | +5.3% | 2/4 |
| 3 kill | +32.9% | −18.4% | 2/4 |
| 4 export | −15.8% | −12.0% | 3/4 |

Pairing won 11 of 16 readiness comparisons and 8 of 16 through-read
comparisons. The second clean-export image retained an apparent gain;
the first did not. Same-mode through-read changes ranged from 23.8%
lower to 161.1% higher. Even among the ten mixed pairs with less than
2 percentage points of steal difference, pairing lost four through-read
comparisons. Keep all pairs in the result. Steal identifies differences
in guest scheduling; it does not adjust elapsed wall time or explain all
same-mode variation.

All 48 timed mounts and eight diagnostic mounts verified exact live
data. Both modes recovered exact snapshot data on every image in the
diagnostic mounts. The paired route accepted all eight pairs in each of
its diagnostic mounts. No read-only reopen changed the member image.

In the separate diagnostic mounts, pairing added 53–92 owner read
syscalls by readiness and 728–1,724 KiB of owner resident high-water
memory. Owner read characters differed by less than 5 KiB against about
12.4 MB in each arm, and neither arm recorded storage read bytes in its
process counters. These counters include owner activity outside member
reads. They are not measurements of member operations, planning time,
or the actual high-water mark of staged payloads.

Stop tuning the pair window. It changes how recovery schedules work but
keeps the first foreground read separate and does not remove a material
amount of reading in the measured mounts. Revisit recovery only with a
mechanism that removes repeated work while keeping the selected root,
layout, receipt and body checks exact. A matched OpenZFS comparison
remains a whole-path gate for candidates that beat the serial baseline;
this trial did not reach it.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Private runtime, unchanged | `6fbce4c55c29514ba708f523e8833b45c7c709b6` |
| Same-build binary | `eb8e9fcd42a44becc5675d0c500b6f8201ad7500db20ea305e6d4e0b920b5f33` |
| Mounted driver | `feac6adeab867fbd397d21ef8279cc17fd2102fcfe1e51aacd347b6f33cb5576` |
| Timer and restore controller | `ee4e9884b4da2b780ae89cf98403c17e95194a61b962f6e55da886343c11e02c` |
| Repeat log | `14816ccc9c31e814f68cb76106c7b7c3684fffc3089f9d5075e672ed0cf5c9a6` |

### Count repeated bodies between strict reopen and the first read

Strict recovery and the first ordinary buffered FUSE scan each read
every selected chunk body on the three tested singleton images. In the
four-chunk layout, those repeated body reads account for about 99% of
the first scan's positioned member bytes. Parallel recovery alone cannot
remove that work.

At the pinned revision, `checked_pool_content_manifest_entries` reads
and validates each current file layout, then calls `verify_recovered_chunks`
before the selected root can serve. Recovery returns verified manifest
entries, not a retained payload view. Ordinary read-only singleton mounts
can retain a manifest for buffered reads. The foreground path still reads
and validates the requested chunk frames against their placement receipts.
The two consumers do not share verified bodies. The foreground carrier
can use an eligible detached member plan or fall back to the owner;
the syscall counts below do not distinguish those branches.

The fixture seeded 16 dense files, a guard, a retained snapshot, and two
acknowledged overwrites on each of three 512 MiB file-backed members. A
new read-only owner reopened after clean export or a killed writer.
The harness checked exact live names, block counts and bytes in each
of two ordinary buffered scans. No traced mount changed its member hash.
No `O_DIRECT` was used, and the host cache was warm.

`strace` followed the new owner and its tasks. The census counted
completed positioned reads of the member and matched their offset and
length to the full selected bodies and to the receipt prefix with the
corresponding object key. It includes vectored reads, which accounted
for all the body-covering calls. `Reopen` ends at mount readiness and
includes assembly; it does not assign individual receipt observations
to recovery subphases. The first and second scan windows follow readiness.
These are returned syscall bytes, not block-layer reads or timings.

| Image | Selected chunks | Positioned calls, reopen / first | Positioned bytes, reopen / first | Body-covering call bytes, reopen / first | Receipt-prefix observations per chunk, reopen / first |
| --- | ---: | ---: | ---: | ---: | ---: |
| 128 KiB per file, export | 16 | 924 / 102 | 3,073,274 / 2,140,624 | 2,101,440 / 2,101,440 | 3 / 2 |
| 512 KiB per file, owner loss | 64 | 1,214 / 246 | 10,302,427 / 8,494,192 | 8,405,760 / 8,405,760 | 3 / 2 |
| 512 KiB per file, export | 64 | 1,210 / 246 | 10,300,690 / 8,494,192 | 8,405,760 / 8,405,760 | 3 / 2 |

Each selected body had one covering read in each of the first two
windows. Reopen also recorded 15 ordinary member reads and 14 seeks
per image, outside the positioned totals. The second buffered scan
issued no traced member read. That does not predict retention on a
large ordered scan or in the presence of cache pressure.

**Keep verification boundaries explicit.** The follow-up below showed that
a first read can detect damage that occurred after strict recovery. Do not
replace that read with a recovery buffer. Look for savings that preserve
both observations, and require lower time through the first full exact
read before a matched OpenZFS run. This census does not add a queue,
worker, format, or publication authority.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Unmodified TideFS source | `582149185a73f25893dee21de369b240114500b9` |
| Linux kernel | `7.0.0-44-generic` |
| TideFS binary | `4ffa3b314f4d466292e4b0f5a749632795c17988839679e378e8bb2f9b5dc84c` |
| Extracted strace 6.8 binary | `28f957c227012de0b18d1bd7fff2d396cb693ea60ed8013be68de071e84b5001` |
| Mounted census and parser | `8d85fb3da4ac324706a59bb246564b8613e49415b28642cb9c8abfa04284ceeb` |
| Selected offset map and event log | `cf5192e7c804bcce036613c11a6720a8a6e003d3caf6b86897159da1f8be2133` |

### Keep the fresh body check on the first buffered read

An ordinary read-only singleton mount returned `EIO` when its first
buffered read met chunk damage introduced after mount readiness. A cache
of recovery buffers would mask that refusal if it replaced the fresh
body observation. Keep both strict recovery and first-read verification.

The fixture seeded three disposable 512 MiB file-backed members under
Linux. Each case kept a snapshot, synced the live overwrites, then either
exported the writer or killed it. After read-only mount readiness, the
fixture checked names and block counts and read only the warm control
file's body. It changed one byte in each selected test body on the backing
file and synced the damage. The placement receipts were left unchanged.
The cold, cross-boundary, warm, and unaffected peer controls used distinct
inodes. Reader handles used ordinary buffered I/O.

| File layout and writer closure | First 4 KiB in damaged chunk | 8 KiB spanning sound and damaged chunks | Previously read range after damage |
| --- | --- | --- | --- |
| One chunk, export | `EIO` | Not tested | Exact cached bytes |
| Four chunks, owner loss | `EIO` | Exact 4 KiB prefix; `EIO` on damaged range | Exact cached bytes |
| Four chunks, export | `EIO` | Exact 4 KiB prefix; `EIO` on damaged range | Exact cached bytes |

The unaffected peer and guard returned exact bytes in all three cases.
The existing mount neither repaired nor rewrote the damaged image. A
fresh read-only import refused each damaged image without changing its
hash. Restoring the test bytes restored the original member hash. A new
mount then read the exact live files and extracted the exact retained
snapshot.

A buffered cache hit did not observe the new damage. That warm behavior
does not make a recovery buffer equivalent to the first buffered read.
The test does not isolate Linux page-cache hits from TideFS retention,
exercise writable lifecycle changes, or measure performance. Retain the
fresh body check and the independent receipt checks in any later read
redesign. Do not make the pair window wider or move verification later
to hide its cost.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Unmodified TideFS source | `582149185a73f25893dee21de369b240114500b9` |
| Linux kernel | `7.0.0-44-generic` |
| TideFS binary | `4ffa3b314f4d466292e4b0f5a749632795c17988839679e378e8bb2f9b5dc84c` |
| Mounted driver | `063ad92ed7294c0024d580204d2b62f4083bb8ee604e124f6ef419032a06fc17` |
| Mounted fault log | `8caf5d57a26a691956eb410853ecd6c31c6e70adb5405deab4deb2d48e87c7f3` |

### End whole-frame reuse at the foreground read boundary

A buffered read of a different, uncached 4 KiB page in the same 128 KiB
chunk fetched and checked the whole frame again. Repeating the page that
Linux already held issued no member read. Retaining the entire verified
frame after a reply would change which media faults a later read sees.

The fixture used three ordinary disposable file-backed singleton Pools.
It saved a snapshot, overwrote a full chunk through the writable mount,
and waited for `fsync()`. It then reopened read-only after clean export
for a one-chunk and a four-chunk file, and after owner loss for a second
four-chunk file. It waited for the new live owner manifest rather than
using mountpoint visibility alone. Each healthy arm read pages 8, 24,
16, and 8 of the replaced chunk on one buffered descriptor. The default
and per-descriptor `POSIX_FADV_RANDOM` arms gave the same counts.

| Application read | Member positioned calls | Positioned bytes | Whole selected body transfers |
| --- | ---: | ---: | ---: |
| First 4 KiB page, healthy | 6 | 133,628–133,748 | 1 |
| Each different 4 KiB page, healthy | 3 | 132,326 | 1 |
| Previously returned page | 0 | 0 | 0 |
| Different page after damage | 6 | 264,652 | 2 |
| Different page after restoration | 3 | 132,326 | 1 |

The owner trace matched raw ranges to the selected body and its receipt
by offset. A healthy miss after the first page used two receipt
observations and a 131,340-byte vectored read, about 32 times the 4 KiB
reply in positioned bytes. These are owner system call totals, not
physical I/O or timings. The two body transfers on refusal are measured
work; the trace does not identify which layer retried.

In the fault arm, the first page completed before the fixture damaged
one byte **in that returned page**, outside the next requested page.
On all three Pools the different page returned `EIO` and the already
returned page still gave exact cached bytes. Restoring the byte made
the different page readable. The read-only owner changed no backing
bytes. After restoration every Pool's full live file, block count,
guard and retained snapshot matched.

Do not use a verified frame from an earlier reply to fill a different
cold page on the current format. The same constraint applies to a
whole-frame cache seeded during import. A possible batch can share one
fresh observation only among requests already admitted under the same
exact source before the transfer starts; this trial does not qualify
that path or establish that such batches arrive often enough. Do not
wait to collect more requests. If independent small reads need less
work, compare the [smaller verification units](#compare-small-read-verification-units-without-changing-allocation)
with the existing whole-frame contract. Give any new format an explicit
failure scope and retain strict import and scrub coverage; do not
silently exempt a sibling of a damaged current-format page. Count
positioned bytes and test the untraced mounted read and complete write
and sync costs against stock TideFS and matched OpenZFS before changing
which layout the writer selects.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Stock TideFS source | `582149185a73f25893dee21de369b240114500b9` |
| Tested CLI Linux binary | `4ffa3b314f4d466292e4b0f5a749632795c17988839679e378e8bb2f9b5dc84c` |
| Three completed image rows and member offsets | `fc831703e0eab76415c663e9cd37d05893b2b7b270fb470db3e42c4c02897daf` |

### Reuse the verified compact checksum on recovery waves

The candidate compares the compact checksum from the raw frame reader
with the signed chunk reference instead of hashing the same stored bytes
again. The wave still reads and verifies the raw frame, checks the
independent placement receipt and payload digest, then decodes and
checks the chunk identity. An unsupported or failed wave still goes
through the strict reader in manifest order.

The same-binary comparison alternated both paths on the same images.
All 32 read-only mounts recovered exact live bytes, block counts, and
snapshots. The 96 MiB image completed all 96 waves on both paths. Its
median reopen fell from 568 to 514 ms; the reading, verification, and
join phase fell from 431 to 377 ms. Three of the four paired 96 MiB
reopens were faster. The other images did not establish a repeatable
mount gain, and the 2 MiB image was below the wave threshold.

A flipped byte in an inherited payload blocked both mounts during
selected-content validation. In a separate cut, a flipped byte in the
same chunk's placement receipt blocked both mounts during Pool open.
Neither cut changed the selectors or witness. After restoring the test
byte, a read-only mount recovered exact live bytes and the old snapshot.
The receipt cut tests rejection of a damaged record, not substitution of
a different, well-formed receipt. The Rocq model checks equivalence for
the same verified bytes and keeps the receipt and signed-row checks
independent. Keep the candidate private pending broader acceptance and
a matched OpenZFS comparison.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Private checksum change and model | `63ca4ef309081844d15227b6c507b2827865f5f7` |
| Private same-binary diagnostic control | `dbd983fc4e1a2072a9cb6c70d008fad925d0cfbc` |
| Four-image mounted recovery | `b209a8dd5b384a376e2198a45a3c2ebcd0505df12088ef43221452bd53746e40` |
| Selected payload refusal | `0b6035f7e557e957b5d2c1357c717f45762e82392e24926f7cc89f08e0daa1e7` |
| Selected receipt refusal | `08326286e73a6ed94f14cc19e42fa1d5dffaea4e73c06fc7b4613f67916fda89` |
| Model compile and check | `fb540cfe222af8a7cc007d136a3c77059f5be70cc8925003ae58cd02557a2644` |

### Measure reopen through the first full read

Borrowing the verified plain chunk body removed a copy but did not show
an end-to-end win worth shipping. The same-binary control and candidate
both reused the raw checksum. They recovered exact live bytes, block
counts, and snapshots in 32 read-only mounts after an owner kill. On
the dense 96 MiB image, the candidate borrowed all 768 chunk bodies;
median mount time moved from 433 to 423 ms, with one of four pairs
slower. The 32 MiB dense image moved from 162 to 163 ms. Both paths
refused the damaged selected chunk before mount and recovered exactly
once the test byte was restored. Keep the copy-free case private.

A separate test measured two endpoints after a **clean export**:
read-only mount ready and completion of the first full read of the
96 MiB file. Each pair used the same deterministic seed, snapshot, and
three acknowledged overwrites, on the same VM with fresh 512 MiB sparse
file-backed members. OpenZFS used 128 KiB records, `primarycache=metadata`,
`compression=off`, and `sync=standard`. TideFS used ordinary native
FUSE, with 128 KiB chunks and no configured host foreground workers.
The host caches were not dropped. Each of six alternating pairs compared
exact live and guard bytes, stable per-filesystem block counts, and the
prior snapshot (extracted bytes on TideFS; stable send hash on OpenZFS).

| Pair | Implementation | Ready (ms) | First full read (ms) | Through first full read (ms) |
| --- | --- | ---: | ---: | ---: |
| Prototype | TideFS borrowed body | 542 | 1,072 | 1,677 |
| Prototype | OpenZFS | 362 | 178 | 559 |
| Stock | TideFS `b898065704` | 686 | 1,670 | 2,443 |
| Stock | OpenZFS | 765 | 182 | 947 |

Each cell is a median of six samples for that run. Compare only within
pairs of implementations, not between the runs: OpenZFS mount time
varied substantially. TideFS lost all six comparisons through the
first full read in each run, even though its median mount-ready time
was lower in the stock run. This benchmark does not equate clean import
with crash replay, or OpenZFS mount readiness with TideFS eager selected
content verification. Do not remove the integrity check to improve the
mount-ready number. Measure the foreground full read separately on
pinned stock code before spending more work on mount micro-optimizations.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Private borrowed-body change | `a43f9a4c83040583fbc733f70850352b051eacb6` |
| Same-binary borrowed-body control | `a262f1c7c032d799903d432a586e90f74627a1d3` |
| Same-image mounted comparison | `56f55964283370c814f1331991555fd401b8840375aff61f810b0f3b60b33e71` |
| Selected payload refusal | `d676496d29c08b761a2236b3fe16b7c903e15f6c54be76c9952d39791a0c0806` |
| Model compile and check | `7f6ff8c1e43bc09d43ed59ef214d75fb6b65f71731b04205fe9336ef502ad0b8` |
| OpenZFS and borrowed-body prototype | `0d6720ebeccd1255b9aff13f442e8ebe1b6fa73ceb90717b8bbb45a2d18a43f7` |
| OpenZFS and stock TideFS | `41252c1b74eaf3e4e7e100bc3ef6d142d0befc94861bd22e629d01bfda584bc1` |
| Stock revision | `b89806570470b9fea4523ebba721961563d08202` |
| OpenZFS user tools / kernel module | `2.2.2-0ubuntu9.5` / `2.4.1-1ubuntu5.1` |

### Attribute the ordinary first read to integrity verification

On the stock single-reader path, raw frame verification and the
independent placement payload digest accounted for 64–68% of the
measured request-thread CPU time. The census covered a 96 MiB file on
an ordinary native Linux FUSE read-only mount after clean export. No
host-wide foreground workers were configured in this test.

Each traced full read issued 768 aligned 128 KiB FUSE requests. The
owner requested 101,658,350 bytes across 2,308 positioned operations,
including 768 vectored payload reads. The buffered route reused the
retained content manifest after its first fill. It still performed a
fresh placement receipt read before and after each chunk payload. The
positioned-operation counters measure requests at the Store wrapper;
they do not measure physical device traffic or kernel syscall retries.

| Scoped phase across the 96 MiB read | Wall range in first trace (ms) | Request-thread CPU range in repeat (ms) |
| --- | ---: | ---: |
| Adapter, including the engine | 690–781 | 831–1,369 |
| Raw frame verification | 437–479 | 505–823 |
| Placement payload digest | 141–173 | 139–177 |
| Positioned reads inside the Store | 31–33 | 36–41 |
| First and second receipt observations, combined | 34–39 | 77–114 |
| Chunk decode | 11–12 | 15–30 |
| Pool owner lock and dataset selection | 0.8–0.9 | 1.4–1.6 |

Each column covers three traced reads in its own run. These spans nest:
receipt observations include raw receipt verification and positioned
reads, and the adapter includes the engine, which includes the Store.
In the CPU repeat, the raw frame verifier spent 143–216 ms on the
compact payload checksum, 148–222 ms on the trailer payload digest, and
175–338 ms on the trailer record digest. These are separate digest
inputs. The trailer and placement digests do not match just because
both are BLAKE3.

All 12 read-only mounts, including the untraced controls, checked exact
live and guard bytes, block counts, and the pre-overwrite snapshot.
Selectors and witness stayed unchanged. Guest-wide CPU steal ranged
from 17% to 33%; use these runs to attribute work, not to rank build
throughput. The small lock cost applies to an uncontended reader; it
says nothing about waiting behind a writer or sharing workers.

Use these results for two comparisons. First, measure wire-identical
verification changes, including reuse of hash setup and bounded
primitive batching, while preserving all digest comparisons and fresh
receipt observations. Second, repeat the workload with the real shared
READ pool configured across Pool owners, recording admission, process
handoffs, and useful parallel progress. Keep a wire-format change
separate: any proposal to cover the payload in fewer digest passes
must bind the same record, placement, and selected-version identities
and qualify recovery, scrub, and mixed-format imports before use.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Stock read path | `27b690ac76d78030d08ae2ed5b39d43173fac31a` |
| Private wall census | `d923c46e41c5fa75e90eedcd2ee913c4ed93e172` |
| First trace | `18e468dccce9f5504d8f7ef06f1e923d0ae64d7e0fcaf2467bbf8f8528337e3a` |
| Private CPU census | `95c95a7f9f0d894c751a59cc15a6b39c26d4ab0a` |
| CPU repeat | `d12a80b540b7003e1abdcff3449928c94293be5496152a35fda21abd034cc226` |

### Distinguish shared admission from shared read execution

Reusing the BLAKE3 context left the compact checksum unchanged at 18
input lengths, including the empty payload and raw frame boundaries.
It did not demonstrate a mounted gain. Four same-image pairs returned
exact file and snapshot bytes. Median CPU time inside the compact
checksum was 335 ms with the one-shot call and 355 ms with the reused
context. Median full-read wall time was about 4.9 s in both arms. Guest
CPU steal ranged from 33% to 36%, so these runs cannot establish a
throughput ranking. Keep this change private.

Stock can share admission across Pool owners without sharing the
executor. In the 96 MiB read-only scan, four host slot files and a Pool
worker limit of four let the local pinned route complete 768 and 764
of 768 reads in two reopens. The second reopen served four reads inline.
Both mounts without the Pool limit served all requests inline. The
admitted jobs ran on `tidefs-read-0` and `tidefs-read-1` inside the Pool
owner. The slot roster limits admission; it does not run READ jobs or
provide a separate host-wide WRITE pool. All four mounts returned exact
live and snapshot bytes, with no change to the selectors or witness.

The private shared READ service passed a separate direct-read capacity
check on two mounted Pools with distinct owner processes. With one lane,
Pool B submitted its request but its member saw no read until Pool A's
worker was released. The same service thread then read both members.
With two lanes, a second service thread returned Pool B's exact 128 KiB
while Pool A was still held. Both cases reopened with exact live and
snapshot bytes. This establishes cross-Pool execution for the tested
prototype requests. It does not show that ordinary buffered reads use
the shared executor.

The next comparison should route the ordinary aligned 128 KiB buffered
miss through that shared service. Count successful shared replies and
explicit refusals; an inline completion must not count as a shared reply.
Keep the exact selected birth and receipt checks, the bounded reply
lifetime, and the separate WRITE queue. Repeat same-mount and cross-Pool
progress and apply a guest-steal cutoff before ranking throughput.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Private checksum implementation | `41087f797fc2da12d4db02c8b979c05b9093f329` |
| Same-binary checksum control | `53fe6996fc0958df56993960a3c0e8b49c6d41f4` |
| Isolated checksum vectors | `64e481cfd09ed1d285b474cb9a6c0fca4d8f62152834de55128fad6f5edb6bcd` |
| Mounted checksum comparison | `b479d1ff7739268dde97b08f6a9648a689f72605460836cbc56be0ee9f65dccf` |
| Private stock route census | `0716ceb7d7f764b8c58f228968eeac65a9f99f91` |
| Configured versus unconfigured stock | `bfdde28be08a59124deed8bd20b23d12c4b6a429d42c1ae77c6fb476338e540b` |
| Shared-service mounted capacity repeat | `2ee523872d5077e6b199ae43a3819ae65cf2f886bf25394a79a9c87cc4c3a7f5` |

### Route aligned buffered misses through the shared read service

The private prototype routed every aligned 128 KiB buffered miss on
one fixed read-only singleton mount through the shared READ service.
It returned 16 of 16 such replies for a 2 MiB file and 768 of 768 for
a 96 MiB file; neither same-binary control submitted a READ job. The
owner checked the returned frames, receipt, and selected birth before
replying. The service performed the positioned reads; the owner still
performed the expensive verification. Both sizes returned exact live
and snapshot bytes after clean export, with unchanged selectors and
witness.

The mounted stall test confirmed cross-Pool capacity and exposed a
same-mount limit. With one lane, the second Pool submitted a buffered
read while the first worker was held, but its member saw no I/O until
release. With two lanes, a second worker returned the second Pool's
exact bytes before release. In both tests, a read of a different inode
on the first mount waited behind the held request. The adapter holds
one posted READ per mount. Both Pools reopened with exact live and
snapshot bytes.

Two fault tests exposed a gap in shared-only routing. With a corrupted
worker payload or a worker exit during the read, the owner replied with
an error to the original 128 KiB FUSE request. Linux then retried the
same range as 32 separate 4 KiB reads. This prototype serves that size
inline, so the application received the exact bytes even after losing
the shared attempt. No corrupted worker bytes reached the application.
The selectors and witness stayed unchanged, and a fresh mount read the
exact live and snapshot data. Do not count those retries as shared
replies or claim application-visible failure from the first FUSE error.

Keep this runtime private. In the single 96 MiB pair, the shared scan
was slower (12.31 s versus 6.64 s); both arms ran at about 37% guest CPU
steal. That run does not qualify performance. The next experiment must
cover the 4 KiB retry shape and admit independent read replies on the
same mount with fixed work and byte limits. Each reply needs its own
request identity, selected birth, cancellation, and terminal worker
state. Keep WRITE publication ordered and separate. Measure owner-side
verification and the two service round trips per miss before repeating
the matched OpenZFS gate.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Private aligned buffered route | `4c2e633865223c7a49496957e06d101c12d1f9ca` |
| Private FUSE retry instrumentation | `967d13979a84d1fb78bf9ca2da7e37569015cb1d` |
| 2 MiB mounted scan | `92605190b76719b1e57c10cfdafa8e2794da76b63cc1ab53d4381cc3038dad0b` |
| 96 MiB mounted scan | `5463b73c9b9e737d2d7862b4437b5ccb6a7ea5247f9b344dcc489cfefbfbee14` |
| One-lane capacity | `1201fff11097f816968befc6957cae349e5715ddd3a0ebeba6d182a260fae09c` |
| Two-lane capacity | `07afc65853030c28d2a1b51f60a83b210c374452ee1724c1ab0a3b6382d60213` |
| Corrupt result and Linux retries | `817b5cee8f6dbdcc2ecd50208d0f360325241ab9b568e7e33b0868cf52cbd165` |
| Worker exit and Linux retries | `88841df7a47be81b7b703e570359dc44027d5763349b2b21281c0405845920a8` |

### Admit two independent buffered reads and keep retries on the service

Two READ lanes let a second inode on the same fixed read-only mount
return exact bytes while the first read was held inside a worker. A
request from a separate Pool owner finished during the same hold.
With one worker, neither request finished until release; the peer
member saw no I/O before release. Both Pools reopened with exact live
and snapshot bytes in both cases. The earlier single-slot adapter
could serve the peer Pool with two workers, but not the second inode
on the first mount.

The prototype keeps two posted requests per fixed read-only mount.
The native FUSE poll loop tracks their sockets separately from the
Pool-owner wake and WRITE completion. Interrupting a request ends its
kernel reply without freeing its slot for another job. The adapter
keeps the pin while waiting for terminal worker status. The writable
path still admits only one posted READ. The writable regression tests
held back fsync and root selection during the owner wait and the READ
hold, then checked exact live and snapshot bytes after reopening.

Linux's 4 KiB retry also goes through the shared READ service. After
one corrupt worker result, all 32 page retries returned verified bytes
from the service. When the worker process exited, the first page retry
could not reach the service and the application received `EIO`. Neither
case completed a retry inline. The fault tests left the root selectors
and witness unchanged. Both files and their prior snapshots read back
exactly after reopening.

These tests qualify the specified aligned requests on disposable fixed
read-only singleton imports. They do not qualify writable buffered
reads, every request shape, or performance. Keep the runtime private.
The owner still verifies the worker's returned frames. Measure that
cost and the service round trips against the matched OpenZFS path
before increasing the number of slots or promoting the carrier.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Private 4 KiB routing change | `a1e3d63fc25aa5a3ad07be0eb0a7b684e33d34b9` |
| Private two-slot runtime | `75c067ad5b1fd78fabfe7dfa6d9c0169206c0203` |
| One-lane mounted control | `04cdd0528db61fac881163c997a3aae0b83f28328701187ea2b293c7300fd1e3` |
| Two-lane mounted progress | `bd29039a4e088f4348d2e5355aac187d37ee8bd8c99f0ef93fe03c4079331fb7` |
| Corrupt result and shared page retries | `1a2dc1a77a0bbd1dc1005c882804d75daa29ab48ce5bc62ee92cb65c13714611` |
| Worker exit and application error | `b573bf4563067b1ced725fc6827e9018993b01e8b2e46e63669857e31bff197e` |
| Writable owner-wake and ordered fsync repeat | `e5912d0c1a12bfb62bc335bc95362ed306e4290255dd2fd87ff2d1df1409e767` |
| Slot custody model and Linux poll tests | `5b34eddaec60f8a26222273ae665155639d937735d96611a17a0bc26d088bf2b`, `273b614eef0de7f8a8ce117777cbe062dc378d417b7e6dcafa8cd8bfe7b1f2bb` |

### Reuse of the checked manifest removes a post but does not qualify performance

A fixed read-only import can start subsequent requests at the chunk
stage. The private test retains the verified manifest under the
existing dataset cache budget. Each request still pins the selected
source and checks both the manifest payload birth and placement-receipt
birth. It derives the requested chunk row again and sends that chunk
through the shared READ service. The Pool owner checks the returned
frames and their placement digest before replying.

Each arm read 768 aligned 128 KiB ranges from the same 96 MiB file through
ordinary buffered FUSE. Each reuse arm skipped 767 manifest posts. Both
controls posted the manifest for every request. All four arms returned
exact live and snapshot bytes with unchanged selectors and witness.

| Arm in run order | Elapsed (s) | Guest CPU steal | Manifest reuses |
| --- | ---: | ---: | ---: |
| Reuse off | 3.185 | 34.9% | 0 |
| Reuse on | 4.190 | 39.5% | 767 |
| Reuse on | 2.891 | 35.1% | 767 |
| Reuse off | 3.828 | 36.3% | 0 |

The timings include tracing and cross over. This run establishes the
saved posts, not a latency or throughput improvement. It does not
qualify against OpenZFS. With a warm manifest, one corrupt chunk result
failed verification and 32 newly verified page replies recovered the
read. With a warm manifest and worker loss, the application received
`EIO`. Neither test used an inline retry. The tests reopened the live
file and its snapshot and checked exact bytes.

A small inline file in the control run returned `EIO` when Linux asked
for an aligned page. The measured run uses an aligned chunked guard
instead. The private gate must distinguish unsupported layouts from
worker or frame failures before it can cover ordinary buffered reads
across a whole mount. Do not promote this runtime. Measure the chunk
verification and data movement after removing the manifest post, on a
host with enough dedicated CPU to qualify a matched comparison.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Private runtime | `00c586101be00a94cbc31df77d00d1fdacd31989` |
| 96 MiB rotated pair | `9202fc56739bb5820935e367cf4cca78686a981662adcc6da10f7928821931a7` |
| Warm manifest, corrupt chunk | `bef876ccb4340dd18b5b6883dc693bd8ba5c8b67fb292bfbea8b1219ac2a6021` |
| Warm manifest, worker exit | `295e6e1003ab0f815f20bed85e03d22e4e890786cb68694acf0c8c8f1f2f173d` |

### Read small inline files and short tails through the shared service

The follow-up read the 20-byte inline file that failed in the earlier
control. Linux sent a 4 KiB aligned FUSE request. The READ worker fetched
its content and receipt, and the Pool owner verified both before
returning exactly 20 bytes. A separate 2 MiB file truncated by 37 bytes
returned a verified 131,035-byte final reply. An application read past
EOF returned zero bytes. That result alone does not show that Linux
sent an EOF request to the adapter.

When the worker returned a corrupt inline frame, the owner rejected
it and Linux retried the page. A new verified shared reply provided
the exact bytes. When the worker exited, the application received
`EIO`. The warmed chunk tests repeated both outcomes, including the
32 verified page retries after chunk corruption. No faulted request
succeeded through the owner-local read path. Reopening confirmed exact
live and snapshot data with unchanged root selectors and witness.

The mounted one- and two-lane controls repeated the same-mount and
cross-Pool progress results. This trial still covers only its aligned
requests on fixed read-only singleton imports. Sparse range handling,
writable buffered reads, and matched performance remain open. Keep the
runtime private.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Private runtime | `828de50ebf25d70e9221e486415b22593d15edaf` |
| Mounted inline reads | `701f88125defefd6c1d57b0f91e04a9d88f955cbea37203c86b71522d6a9186e` |
| Mounted short final chunk | `42266ce665ae190f6c87d83e631c3e6086fd32231cc064cb73946dcc422ffc3e` |
| Inline frame corruption and worker exit | `cacd17ba423579df7e8067bd74a55d557c51fbf8b76f1e72e8f2e79d6dd675f5`, `0deab1d25245427596a58ba5b5982e7dcd5d84e074e7b7975e187214b290aabd` |
| Warm chunk corruption and worker exit | `ae5f7c259736662873bc208866a89ab2bf7bf3f2e6215f49eed87c21d854b67c`, `a60d2bf3abde5b91acd95230039bb6db624b1a1cbc433e70e464c6d0942ba3a9` |
| One- and two-lane progress repeated | `52a9ebd22de35ef3e3226189decfd85b8289cbc3eeb042376e2b047d23ad7cea`, `01e06e6a99c22c37354fb4e4084f8991733b5e34f5ab012384e16dbdd82ac196` |
| EOF and short-reply bounds model | `f53a36032ab6a61993363543f66c1454f0fbea8602e0d98f48654d65a82a153f` |

### Fill verified sparse holes without masking a named chunk failure

A fixed read-only import now returns zeros for a verified hole row or
an omitted row in the sparse manifest format. A named row still requires
its exact chunk and placement receipt. The owner checks the entire
manifest before projecting the requested window. For a mixed window,
it combines the verified chunks with zeros and replies only after every
named chunk passes verification.

The 32 MiB fixture had 4,352 allocated 512-byte blocks, and used 64 KiB
chunks to exercise both hole/data and data/hole order inside a 128 KiB
request. All 256 aligned requests returned exact bytes in each of four
cold mounts. In each reuse arm, only 18 requests needed a worker post;
238 hole-only requests reused the manifest after checking its source and
both indexed births. With reuse disabled, each request posted at least
its manifest read. This counts posts, not throughput.

A corrupt named chunk failed the mixed FUSE request. Linux retried the
request in pages and the application recovered exact bytes. When the
worker exited, the original mixed request failed. The application read
returned only the 64 KiB hole prefix from separate page requests, and a
read at the start of the named region returned `EIO`. No named data
came from the owner-local read path. Reopen checks preserved the live
file, allocation, snapshot, root selectors, and witness. The short-tail
and one- and two-lane progress tests passed again.

Keep this runtime private. The test did not cover writable buffered
reads or qualify throughput against OpenZFS.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Private runtime | `9d1fbc6bec37c3a9b1a8e0ded95428c7e7786bf7` |
| Mounted sparse file and manifest reuse control | `7219d8e987611feb536f3459fced901d8ed8b0e3b3e6b4efce2ce57621e2bbb4` |
| Mixed range corruption and worker exit | `e9f8e57d60a785b930a6a7085c69985fdfc7768237203fd515f3dc572ef9582f`, `78085321e0992745cdaf9a20683ec7caa607847478c46b23d560a88c84704dab` |
| Tail and lane regressions | `27a0f753118691c8893c0f17b54fc21d0ad6f7b8ffb601e1e848a87e75570037`, `30d65d6973d3393c2ce280fcd44c3f7c4832a4ee4ec1e960d4c7bee20c62622a`, `071d80a08b65dfd99a4409df377e6243666ce525c031bae7e8625d5dca123e8b` |
| Sparse range result model | `40e5b80e67fc5350e8c3e948d2c800bdebce07ae08acfac42399012af4130724` |

### Retain the read slot until the worker finishes

A buffered request retained its slot after the two-second reply deadline
while a READ worker held its member payload. A different inode on the
same mount completed through the other slot. A separate Pool owner also
returned exact bytes before the worker was released. The Pool owner
reused the held slot for a new read after terminal drain. Reopening
both Pools preserved exact live and snapshot data, both selectors, and
the witness.

The live caller received verified bytes from a new 4 KiB request;
TideFS did not reply with the expired request's payload. In a separate
run, the caller exited before the deadline. The original buffered FUSE
request still expired by deadline and retained its slot through drain.
Neither an ordinary signal nor killing the caller established a kernel
interrupt for the original buffered request in this fixture. This test
does not qualify targeted buffered interruption or writable buffered
reads. Keep the runtime private pending the remaining carrier and
matched performance gates.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Private slot trace | `06ea9944306a5e766139f8ca7d20d31efddbf598` |
| Deadline and kernel retry | `5d96b9fbe2690d3c7363fd67c0bd6233229e16c58b7003c0748904ea090617e6` |
| Caller exit before deadline | `5d67090898892efe4768790976cf3121e2f9f6f7eb035983b89801ab53d8ab27` |

### Reusing the verified reply buffer did not show a repeatable gain

The shared READ collector already compares the verified raw compact
checksum with the manifest-selected chunk checksum. It still needs the
raw trailer checks and the placement digest. The trailer uses separated
hash inputs and binds the record framing. The placement receipt carries
an unkeyed digest of the stored payload. Matching one of these values
cannot replace the others.

The private trial kept all checks and returned the requested range from
the owned, verified frame buffer. This avoids shifting the frame body and
copying the selected bytes into a second reply allocation for a single
plain chunk. It still reads the sealed worker result into userspace, and
FUSE still sends the reply to the kernel. Mixed ranges keep their bounded
assembly buffer. The same binary could run the earlier copy path.

Each arm read the same 96 MiB file through ordinary buffered FUSE after
a fresh owner import. All arms returned exact live and snapshot data with
unchanged selectors and witness. The traced arms each had 768 shared
replies and 767 manifest hits. The untraced arms kept the same service and
manifest policy.

| Run | Arm order | Elapsed in arm order (s) | Owner CPU ticks | Guest CPU steal |
| --- | --- | --- | --- | --- |
| Traced | copy, range, range, copy | 3.125, 5.063, 4.456, 2.157 | 201, 321, 310, 156 | 35.9%, 36.6%, 35.7%, 32.9% |
| Untraced | range, copy, copy, range | 3.340, 3.062, 3.644, 2.895 | 215, 188, 236, 174 | 35.9%, 33.5%, 37.4%, 35.2% |

The range variant lost both traced pairs. The untraced results crossed
over in wall time and owner CPU, so these runs do not establish a gain
or qualify against OpenZFS. Short-tail, mixed sparse fault, and held-slot
deadline checks still passed. Keep the runtime private. A further CPU
trial should measure dispatch and verification separately on a less
contended host, while retaining verification of the bytes actually sent
to FUSE.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Private runtime | `b0ea2b71a409d9f9168868ac279b8fef64f57a27` |
| Traced rotated read | `4f5fa235d158eaf81b0b5f63edef548fb6164566e8c3401cb5675980b0d73540` |
| Untraced rotated read | `de10c4c5b16a464811af49bc364eac978d6b89d7efc090eab7609aa6fc9760de` |
| Short-tail regression | `c8529091e0683e5e78c64c4a477031cbd671eed3016bb543404bfec7d6acfe0c` |
| Mixed corruption and worker exit | `a8bc4770f1b3878bb3a791302b46b2a9c6c42838c25103f27f11299f65c605fa`, `f403e34f49b6635fc713dde04ff7f54e54dcf1fd6e58771378dc57d4e2f4ce1d` |
| Held-slot deadline | `c2bac2a7b4480beb9fd497993222bf1cecab6a8be3f4386e65b15d27f2b5dc22` |

### Scan sorted retirement rows without rebuilding their index

On the ordinary mounted patch path, the Pool owner compared the old and
new legacy manifests after the new layout had a receipt. The trial
walked the two sorted chunk lists instead of building a second index for
the successor. It kept the same key comparison: an old chunk remains
live when the successor names the same chunk index and data version.
The trial did not change the durable reclaim queue, snapshot protection,
or publication order. It still walked both manifests and rebuilt the
allocation map for the written file.

The traced test compared the entire ordered obsolete-key list for each
of 32 overwrites. Each list contained the replaced chunk and the old
manifest. The table shows medians of eight traced overwrites per TideFS
arm and three separate untraced runs per arm. Each untraced run issued
12 aligned 128 KiB overwrites, each followed by `fsync()`. The arms used
fresh 512 MiB file members and retained a snapshot. OpenZFS used a 128 KiB
record size and `sync=standard`. All 18 untraced runs reopened with exact
live and snapshot data. Guest CPU steal ranged from 27.6% to 37.6%.

| Retained file | Retirement step, index / merge (µs) | Full run, index / merge / OpenZFS (ms) |
| --- | ---: | ---: |
| 2 MiB | 12.88 / 5.76 | 1,178.31 / 748.61 / 266.74 |
| 32 MiB | 37.46 / 9.49 | 1,550.83 / 1,842.91 / 228.15 |

Both TideFS arms refused `fsync()` after a retained leaf was damaged.
The owner did not reach retirement classification or change the
selectors or witness. After a process cut and restoration of the test
byte, a read-only reopen recovered the exact predecessor and guard.

The merge sped up classification. The full run did not show a gain
across both sizes, and the trial lost all six comparisons with OpenZFS.
Keep the runtime private. Use this result to stop tuning flat-list
bookkeeping in isolation. The next design should bound the rows touched
by a change from admission through selection and replay.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Upstream base | `c0921884b9de72de07c020a77b76f90366ba1336` |
| Private runtime | `361e503c39a0f05523c7e7226101e2495fbb6ec9` |
| Mounted comparison and classification trace | `a4401c3292dca22a4b9b1fbcd8a76d9de4eeccb1ff966dd7f6619e108eb51b07` |
| Untraced rotated runs | `049f72757fa06da7f6b57f63eceeff5745b227b5503cadab502899b549304b47` |
| Retained leaf fault and predecessor reopen | `be849386f48af76fc1e63ebf5169a5363a6a9893629254a10b0c2b931496ca52` |

### Read one selected mixed frame on an ordinary mount

A private Linux build opened a signed mixed-layout root on a read-only
FUSE mount. The fixture selected a 4 KiB replacement for one page in a
128 KiB file. The mounted reader fetched the selected pointer and map,
then verified the exact frame named by the requested range. Both the
ordinary range path and the read-only buffered manifest path must
recognize the selected pointer. Updating only the ordinary path left
buffered `pread()` returning `EIO`.

| Buffered request | Data frames read | Raw reads for map and data pairs | Raw bytes charged for those pairs |
| --- | ---: | ---: | ---: |
| 4 KiB replacement page | 1 | 4 | 5,350 |
| 4 KiB retained page | 1 | 4 | 132,326 |

These counts exclude the pointer lookup and the import verification.
The selected root still verifies all its named frames during import.
The retained page still requires its entire predecessor frame. This
trial bounds the frames fetched per request; it does not establish a
proportional physical read cost, shared worker execution, or faster
replay.

After import, a one-byte fault in the retained frame left the
replacement page readable. Reading the damaged page returned `EIO`
with a frame checksum mismatch. After restoring the byte, the full
file, unrelated guard and old snapshot matched exactly. The member
image was unchanged after read-only unmount, snapshot extraction and a
refused writable import. The publisher was the offline fixture; the
mounted writer still cannot consume this layout. Keep the runtime
private pending a bounded mounted write, exact replay and retirement,
and matched performance.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Prior offline trial base | `979f0690873d06f2779009fe7d5fa545e89fd8de` |
| Private mounted reader and fixture tip | `6ede9e4a076a26558378ca918b1e4b2ae440fdd8` |
| Mounted range and snapshot | `5d7abf26af4fe69359f97f220330aad627843dfec3f5a12b0eb99a34c1526830` |
| Mounted frame fault and writable refusal | `6bd221e9f919db37ba56b06f33bf5d2f2439936feba3b6d298f9c7f81f967f4f`, `9b82f9bc424e1f4a7ce6f923b877c46b66086ce1df56c480415e93c7472d2e07` |

### Share one READ service across mixed-layout mounts

A follow-up private build sent aligned 4 KiB buffered reads from two
read-only Pool owners to the same READ service. The owner pinned the
verified pointer at open. One worker job fetched the map and its
receipt. The owner checked the full map digest and projected the
requested page. A second job fetched the named frame and its receipt.
The owner checked their births, the receipt generation and digest, and
the frame identity before replying. Both jobs shared one request
deadline. Import still checked the full selected dependency set.

| Mounted check | Result |
| --- | --- |
| Replacement and retained pages | Exact bytes; four member reads per request, transferring 5,954 and 132,930 bytes respectively, including raw framing |
| One READ worker | While one Pool's retained frame was held, the peer did not reach its member; it returned the exact page after release |
| Two READ workers | A different worker served the peer's exact page before release |
| Damaged retained frame | The owner returned `EIO`; after byte restoration, the retry and both member image digests matched |

Routing does not fix read amplification. In this run FUSE split a full
128 KiB buffered read into page requests; the worker path fetched the
same 128 KiB frame for each of the 31 retained pages. Do not extend the
per-page path to wider normal traffic without authenticating smaller
units or coalescing requests for the same verified frame. The adapter
still permits only one parked READ per mount. These checks do not
qualify same-mount parallelism, mounted publication, or performance.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Private shared reader tip | `06a71a0a8d348938f854b0a2c9503414dcf93fe1` |
| Mounted range and worker counts | `f6d51764b75eac7f63ade492cbc4911a3c7bbafa7065691627aac29e10a83d52` |
| One-worker hold, fault and retry | `9412544af5e511ff8423e3374f71bd6eacaee64098ba2dc8d30e0dfbb7fe422d` |
| Two-worker hold, fault and retry | `7a92e7bc2b228b5edb65a36076a738407392d826904d2045cbbb2ef4b88cd62d` |
