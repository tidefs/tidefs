# Reserve service for deferred storage work

A worker permit limits concurrency. It does not keep a shared device queue
or link available for foreground I/O, or guarantee that acknowledged ingest
can drain. Admit optional rebake work only if its next bounded step fits
alongside both obligations. If the two obligations no longer fit, stop
issuing optional work and stop accepting new durable debt. Keep existing
obligations and their recovery resources charged.

This is an admission design, not an enabled scheduler. The
[existing host roster](local-fuse-concurrency.md#shared-node-worker-budget)
limits extra workers, and the published
[executor custody model](local-fuse-concurrency.md#host-executor-completion-custody)
keeps issued work charged through terminal collection. Neither measures
service on the backing queues. In the [Linux ublk contention trial](../../validation/auxiliary-pack-zvol/README.md#share-one-guest-cpu-under-independent-read-load),
same-vCPU placement reduced foreground p95 in every loaded pair but also
reduced aggregate bandwidth. Do not use pinning, queue depth, or one
throughput score as a substitute for two service objectives.

## Set the budgets where work competes

Start with fixed reservations on one mounted Pool and its real backing
queue. Keep these classes separate:

| Class | Reserve for |
| --- | --- |
| Control | Completion, fences and recovery actions that must run even when data admission is closed. |
| Foreground | The offered demand envelope and the declared latency objective at that load. |
| Durable drain | Already acknowledged ingest and mandatory repair; reserve progress through the recoverable outcome, not just scouting or encoding. |
| Optional | Rebake, cache fill and moves with no outstanding durability obligation. Use only remaining capacity. |

Use a small vector of native units. Include CPU, submitted commands and
service time, actual read and write traffic, and barriers on the device
that will perform them. Keep read/write classes separate where needed,
**and** charge their common device queue if they interfere. For transport,
charge each direction and any common link, uplink or endpoint budget.
Independent receive capacity cannot pay for congested send. Sum charges
at the smallest known shared bottleneck; if several logical Store paths
share one device, they do not have independent service budgets. Keep
pinned bytes, result slots, durable space, and the existing per-attempt
rebake ledger as independent limits. Do not translate one into another
with a weight.

For each resource, start from a conservative capacity bound for the
current owner, route, topology, workload mix and window. Withhold control,
foreground and durable-drain reserves first. Admit only if the upper
bound on the next step plus already issued discretionary charges fits the
remaining capacity on **every** resource. If the path or its interference
bound is unknown, refuse the optional step. Do not borrow the foreground
reserve while it is idle. Serialize the debit with issue against all
charged resources. The first implementation needs only one device/owner;
a later multi-resource implementation must take all the tentative credits
or none, without parking on a partially held set. Counters must fail
closed on overflow. Avoid adding a global lock on the request hot path.

Bytes in a window do not bound an individual stall. Also cap the worst
non-preemptible delay of already issued work plus the proposed step at
each shared bottleneck. Bound the total added blocking on each affected
foreground path as well: sum the bounds for delays that can happen in
sequence instead of giving each queue the full end-to-end slack. Use the
tightest applicable slack after allowing for base service and other
interference. The first trial allows at most one optional step in flight
and never starts one while
foreground demand is queued. A command or barrier with no credible bound
gets no optional admission on a shared queue. A measured idle p95 is not a
worst-case bound. If a credible bound cannot be established, require proven
queue isolation or keep that step off the contested route. Independently
serviceable queues can still have a common CPU, memory or link limit.

The [paced mounted scrub trial](../../validation/mounted-scrub-workers/README.md#measure-read-deadlines-while-scrub-runs)
shows why the foreground-only run matters: its tighter 3 ms deadline
already failed without scrub. Completed background work and a similar p99
do not rescue that envelope. Reject it before estimating a discretionary
share. Keep read-service measurements separate from the delay bound for
a non-preemptible staging or selector barrier.

## Defer idle work when a mounted request is readable

The current FUSE receiver sets a demand flag around dispatch. On Linux
it can miss a request that the kernel has queued but the receiver has
not read. The [mounted probe](../../validation/performance/hosted-singleton/FUSE-MAINTENANCE-READINESS.md)
observed a readable channel before dispatch, then saw an error on the
old handle after export even when the new mount reused its connection
number. A new mount must not inherit the old sample.

For a first implementation, check only the ordinary local Linux mount
with one live root FUSE session and no other carrier sharing its Pool
owner. Use a zero-timeout `POLLIN` check on the current session's own
channel at the existing pre-tick admission point, after work planning.
Keep the active-dispatch flag. Bind the probe to the carrier instance
in the existing mount inventory, and discard the sample on root detach,
replacement or a roster change. Use a short-lived borrow rather than
retaining a device handle across unmount. Keep the existing scheduler
unchanged outside the trial's single-carrier scope. In the trial, defer
the optional tick if the roster cannot be checked, or if the current
channel is readable, reports an error or hangup, or cannot be polled.
Only a quiet sample preserves eligibility. Do not retry a probe inside
the tick or use its result to bypass a resource or quiescence check.

A request can arrive after the check or be between dequeue and the
dispatch flag. Neither sample observes all asynchronous work or sets
a bound on an admitted barrier. Keep the existing pressure path,
mandatory repair, acknowledgments and export drain independent of
optional idle admission. Count retirement or checkpoint work still
owed when optional ticks are deferred. Do not create a new worker or
scan `/proc` on the product path.

[MountedMaintenanceDemand.v](../../proofs/local-root/MountedMaintenanceDemand.v)
checks that only a quiet, current sample with complete carrier coverage
and no sampled active dispatch can preserve eligibility. It does not
model kernel queue internals, admission races or a service bound.

The [private scheduler pilot](../../validation/performance/hosted-singleton/FUSE-MAINTENANCE-READINESS.md#the-private-scheduler-pilot-defers-before-dispatch)
deferred a test tick on both the original and the replacement root and
resumed it after the queued request. It also deferred while no root was
attached. The result qualifies only the sampled admission decision. An
enabled version must still handle a roster change between the sample and
issue; the sample does not grant custody of the mount roster.

Under [matched mounted load](../../validation/performance/hosted-singleton/FUSE-MAINTENANCE-READINESS.md#the-gate-did-not-improve-the-mixed-reclaim-workload),
planning overlapped foreground I/O, but only two samples vetoed work and
no idle slice handed off entries or wrote a checkpoint during the offered
wave. The gate did not consistently improve wait or time through export.
Keep the existing policy. Before revisiting this gate, require actual
handoff or checkpoint overlap and report debt still owed at export.

**Is this good enough?** One probe per eligible maintenance admission
adds no syscall to the ordinary request path. It can still suppress useful
retirement under steady demand, so compare foreground wait and verified
drain against the existing scheduler before enabling it. For checkpoint
bursts, do not poll a growing set of carriers at every tick or infer
queue isolation; use bounded per-bottleneck admission instead. A smaller
dispatch window alone is not an equal-guarantee performance result.

## Issue one step and keep existing authority

1. Prepare immutable input off-owner where the current path permits it.
   Quote the complete next indivisible step, including readback, its
   barrier and completion. Do not count a smaller prefix if the owner
   cannot yield before the rest of that step. Start at the existing
   `PreparedChunkMove::seal` and `SignedSuccessor::stage` boundaries in
   [bounded rebake](../../crates/tidefs-local-filesystem/src/recovery/bounded_rebake.rs).
   Keep the Store staging credit as well as the service debit. The
   [Linux seal timing](../../validation/performance/hosted-singleton/REBAKE-SEAL-TIMING.md)
   observed millisecond-scale barriers on the loop carrier; it supplies
   no safe sub-millisecond bound for either seal. Keep the two-seal path
   as the comparison arm and the rejected
   [combined seal](rebake-combined-staging.md) disabled.
2. At issue, recheck freshness, owner and exact attempt identity,
   foreground pressure, and current service and custody credit. Take
   unpublished reservations immediately before submission. A refusal
   starts no member I/O and releases unissued reservations. Do not wait
   for service credit while holding the Pool owner. Let optional work
   defer and refresh its quote at the next eligible boundary.
3. Charge submitted work for the window. A short write, failed barrier,
   or uncertain submission does not refund attempted service or allow
   a retry through another lane. Do not reset credits on policy change
   or window rollover if a command can still run. Carry its remaining
   upper bound forward; if unavailable, carry its full charge and refuse
   new optional work. Terminal provider release and collection end buffer
   custody; they do not return service already charged this window. A
   restart with unknown outstanding effects starts with optional work
   disabled until the existing drain and recovery path establishes custody.
4. Verification and selection stay with the Pool owner. Actual service
   completion is not an acknowledgment, placement proof, or a published
   successor. Count durable progress only once the successor is recoverable
   at the promised floor and the owner can release the exact debt it
   replaces. A rebake that only stages an object leaves that debt unchanged.
   Preserve existing selector order, exact frame checks and refusal paths.

### Refuse a signed move that cannot finish on its grant

Before opening a detached member source or taking a copy slot, the signed
acceptance path refuses an attempt if its staging grant cannot pay for two
barriers or its separate selection grant cannot pay for four writes and
two barriers. Even an exact restage takes a barrier. Source preparation
does not spend either balance, so checking the floor again at the first
seal adds nothing. Both seals and selection still check and debit their
exact costs. The floor neither reserves space nor predicts service time.

In the Linux loop-device trial (`tidefs/tidefs@09fcd231a`), a grant one
staging barrier, one selection write, or one selection barrier short issued
no member calls at capture and did not start a copy worker. Read-only
reopen found the predecessor and retained snapshot intact, with no newly
staged chunk or layout. The funded control selected and reopened the
successor. This does not qualify mounted admission, queue isolation, or
a non-preemptible delay bound.

Loop trial log SHA-256:
`0d350e857662bbfdc9a35acb83f6358a8550fb39051c7340f6f334b63bb51bcd`.

## Run the first signed move under exclusive Pool custody

Do not register the serial signed rebake as mounted idle work. The
current mounted reclaim scheduler limits items and planning time, but
cannot interrupt a synchronous member barrier. On the private mounted
carrier, an unrelated 4 KiB read waited for the held first dependency
seal in all four trials. The [hold](../../validation/performance/hosted-singleton/REBAKE-SEAL-TIMING.md#hold-the-first-dependency-barrier-on-a-mounted-owner)
was before the barrier syscall, not a latency measurement. The scoped
read-view work protects some reads; it does not bound writes waiting on
the same frontier or a read waiting on the same physical queue.

Start with one explicitly requested move of one chunk on an exported,
plain raw singleton. This is a proposed operator path, not an enabled
command. It brings the signed publication path into a real consumer
without changing the serving scheduler or weakening the acknowledgment
floor. It is not a fallback for mounted requests.

1. **Admit the exact member.** Under the ordinary Pool import claim,
   check the selected labels on the retained member handle. Refuse an
   active or recovering carrier, pending provider custody, uncertain
   labels or selectors, or unsupported topology. Do not route an
   already-imported request to the live daemon. Reuse the deferred-label
   import and exact-member open machinery; the path-reopening offline
   dataset wrapper is not a substitute. Its unconditional export after
   the operation is not the error path for a fenced owner either.
2. **Do one funded move.** Resolve one dataset, inode, range, and
   predecessor from the authenticated root. Derive the new layout and
   signed successor from those exact bytes; the operator does not supply
   receipts or a signed replacement blob. Preserve file bytes, holes,
   inode attributes, namespace, and snapshots. Cap the work by the
   existing source, staging, validation, and selection credits; include
   retained old and new occupancy. Keep the two staging seals and the
   existing selector and final barrier. Run the first command in its
   existing process, with bounded scratch and no new worker or queue.
3. **Report what was selected.** A clean refusal before possible write
   issue leaves the predecessor. If unselected staging wrote bytes, keep
   that occupancy charged; do not report no effect or retry automatically.
   After an uncertain write, stop on the existing reopen fence. Resolve
   prior I/O custody, then use strict fresh recovery to compare exact
   predecessor and successor references. A recovered successor is a
   recovery result, not retroactive success for the interrupted request.
   A clean success requires verified selection, final seal, and normal
   release of the import claim. Report a failed release separately from
   a failed move so the operator does not repeat a selected operation.

Deferred singleton admission now reselects the label copies on the open
member under the import claim. A change in the selected offset or Pool
state refuses admission. This prevents a stale exported observation in
these cases; it does not yet admit an offline rebake.

Offline singleton `pool integrity-check` now passes a read-only Pool
opened under that claim into authenticated filesystem recovery. That
consumer does not reopen the device path. It verifies the read side of
the planned handoff; it grants no writable recovery or rebake admission.

A cold writable open burns the unused part of the old receipt reservation:
the next generation starts above the durable high-water mark. Both signed
stages already defer without enough reserved generations, and the final
selector will not refill. A foreground write used to warm a test Pool is
not a valid way to start an offline move.

For offline rebake, fund one separate reservation before the first seal.
Count the leaf and layout, the bounded successor metadata and typed root,
and the final canonical receipt. Exact reuse can reduce what the stages
consume but cannot spend the generation held for selection. The reservation
needs its own append bytes, marker readback and barrier. Verify the same
authenticated predecessor and member under the claim before issuing it.
Reserve room for the planned move as well as the marker; do not extend the
ceiling if the marker would leave the move unable to fit its raw window.
If marker issuance fails, fence the owner until reopen. If the marker
succeeds but staging later refuses, the predecessor is still selected, but
the reservation changed durable state and its space is not refunded. Do not
enable a refill in either mounted staging route.

The raw singleton now has this marker operation. It verifies the current
selector, predecessor receipt and payload, and old marker before issuing
one framed write, one data barrier, and exact readback. It extends the
ceiling only through the requested final receipt. The Linux carrier tests
verify marker admission and fencing, not the authenticated offline move.
The signed fixture now derives the bound from the prepared encodings and
the Runtime's canonical successor size. It reserves a receipt for every
potentially new object, including both roots. A cold test used the whole
reservation without a priming write. Each stage still checks its own I/O
grant before it writes.

The signed fixture now runs under the ordinary import claim on an exported
singleton. The retained writer skips mount activation, label publication and
startup writeback. It refuses pending Pool deletion recovery or an unsettled
selector rather than repairing them. The fixture authenticates the committed
filesystem, requires an absent raw intent head, then runs the move.
The import helper reports release separately from the move result. The
operator command still needs to enforce these checks and report both results.

Nominate the source by inode ID, not an object key. The signed fixture
finds one matching record in the bounded inline manifest using the same
read balance as the copy. An inherited inode may keep a key from an older
transaction. The resolver charges the actual signed rows it reads and
rejects an absent or duplicate match. It does not need a full filesystem
load to find the inode. Before issuing a marker, check the dataset's exact
raw intent head in the retained singleton index. Ordinary raw recovery
loads only the prefix named by this head; an absent head names none. Refuse
any present head, even if its entries might already be covered, rather
than reading or retiring the prefix. This is not a replay check for a
separate log device or another carrier.

Validate the full predecessor graph before the first write. The exported
fixture reuses the authenticated envelope and the remaining source grant
with the same graph validator used after staging. It carries the observed
record identities into the seal and compares the signed reservation with
the Pool ledger before reserving receipts. The graph walk can reread source
rows, but pays for each read. A short grant or inherited damage stops the
move without reserving receipts. This bounds signed graph reads, not total
import time or inspection of recovery state outside the graph.

Refuse orphan recovery on either authority. The signed predecessor must
contain no zero-link inode: ordinary mount recovery can find one even if
the derivative orphan index was never published. Check the source
dataset's orphan index in the retained raw member index before receipt
reservation and before staging. Refuse any present record without reading
or retiring it. The fixture does not run orphan cleanup. This does not
establish that other recovery paths are idle.

A prepared inode reservation is an allocation floor, not work for rebake
to replay. The one-chunk move allocates no inode IDs. Preserve the signed
allocator state and leave the separate floor record and receipt untouched.
On writable reopen, ordinary recovery takes the higher of the signed
counter and that floor. Do not refuse solely because the record exists.

The current fixture preserves the selected reclaim index and all its
entries. It does not record new debt for the objects it displaces. This
checks continuity for a healthy queue, not retirement of a moved object's
predecessor. `PoolRuntime::next_dataset_root` selects the new filesystem
reference without changing the queue. The Pool's historical retirement
walk deliberately skips historical filesystem roots and descendants;
its ability to retire superseded reclaim-index pages does not make
receipted file and transaction objects free.

### Select retirement debt with the move

Use the existing per-filesystem reclaim queue as the only selected
retirement input. Select its immutable successor reference and the new
filesystem root in the **same canonical Pool root**. Keep the queue's
existing entries and add only keys used by the authenticated predecessor
but not by the successor. For this single-chunk move, that delta can be
emitted as the encoder replaces rows: old chunk and layout as extent
debt; replaced inode, superblock, snapshot catalog rows, transaction
manifest, and old typed filesystem root as metadata debt. Do not nominate
inherited chunks, unchanged pages, or the snapshot roots themselves.
If the shape widens, derive the delta from the exact predecessor and
successor edges rather than expanding that list by assumption. Keep an
identical existing obligation once and refuse a conflicting row. The
delta supplies candidates, never permission to delete.

Keep preparation bounded by the changed keys and queue depth, not the
number of outstanding obligations. This bounds queue updates, not the
read coverage of an acknowledgment. The present flat index rows contain
counts and digests, but no key bounds. An index digest alone cannot route
an insertion. Replace that index in place with a copy-on-write keyed page
tree; keep its single per-dataset reference in the Pool root. Share the
reader and writer with ordinary reclaim. Authenticate internal child
references and leaf ranges so insertion can read and replace only paths
for changed keys, preserving all other subtrees by reference. Use packed
ordered leaves split by occupancy over the full 32-byte key, with bounded
internal separator pages. Do not assign a leaf to every occupied prefix:
the [idle turnover trial](foreground-storage-redesign.md#trial-idle-debt-turnover-on-a-mounted-singleton)
needed 91–92 pages for 113 rows. Reject overlapping ranges and verify
the visited child's bounds against its parent. Bound depth, node sizes,
splits, total reads and writes, and bytes before issue.
Use the same routing and page rules for insertion and acknowledgement;
do not add a second rebake queue, a whole-queue clone, or a full scan under
exclusive release admission. An absent queue starts empty only if there
is no active inline queue. If an inline queue is still the selected
authority, convert it through ordinary reclaim under its own bound before
admitting the move; never select a tree that drops inline debt.

A checked path or unchanged birth does not show that an unread page is
healthy. Keep the [fresh damage check](foreground-storage-redesign.md#preserve-file-sync-damage-refusal)
for mounted `fsync`: a candidate that skipped inherited pages acknowledged
a write and then refused both reopen modes. Require the exported selector
to preserve that fail-closed behavior too. Until an equivalent check is
demonstrated, validate every selected queue page the successor depends on
within an explicit grant before the marker, and refuse if that coverage
does not fit. Do not count this separate validation as bounded path work
or move it behind acknowledgment.

The exported fixture now checks the existing flat queue with a separate
read grant. It reads the selected index, quotes every page, and refuses a
short grant before reading any page body. It verifies exact receipts and
ordered rows, then rechecks the captured queue's record identities before
the first seal. Without a selected index, it checks the inline record or
requires absence of both raw slots and any pending retirement. This does
not implement the packed queue or select new retirement entries.

Bind the candidate update to the exact captured Pool root, prior queue
reference, and checked path receipts. A changed capture refuses without
restaging from a different predecessor. Before the marker, price the
changed queue pages, both seals, the canonical encoding (including first
queue-row insertion), rereads, and retained overlap. Seal queue pages
with the successor transaction objects. A cut before selection leaves
the old root and old queue; unselected appends remain charged under the
[staging custody protocol](#recover-abandoned-rebake-staging). A cut after
selection leaves the new root and all the new obligations. No second
checkpoint is needed to make those obligations durable. Keep uncertain
writes fenced and recover the two references together. A selected move
does not itself retire objects or return space.

Ordinary reclaim consumes these rows with current reachability and exact
receipt evidence. Protect retained snapshots and clones, the current
filesystem graph, and any admitted readers that still pin old storage.
Do not delete or acknowledge a protected key. After unreachability is
proved, complete the durable Pool handoff before forgetting the queue
row; retry an already absent pair without freeing the wrong incarnation.
Report selected debt, logical retirement, and independently verified
reusable bytes as separate outcomes.

**Is this good enough?** A separate post-selection append leaks debt at
the most important crash cut. Copying all queue entries in the move makes
latency and memory depend on snapshot age and backlog; it is a poor
choice for a small CPU and for many checkpointing clients. Shared keyed
paths spend more metadata for a sparse insertion, but batch adjacent
updates and reuse unchanged pages without an extra device or a second
durability barrier. At scale, shard by filesystem and batch moves against
one freshness check and selector per Pool, rather than serialize a Pool
publication for every cold chunk. A single Pool selector remains a
contention point, not a basis for a throughput claim. Give ordinary
reclaim a reserved service share; stop admitting optional moves when
unretired overlap or failed staging exhausts the bound. Otherwise any
claim of beating equal-guarantee systems would depend on hiding that
backlog or charging it to applications later.

For acceptance, use the retained Linux loop-member route with preexisting
queue rows, a retained snapshot, and untouched inherited data. Cut after
the queue objects become durable and at canonical selector issue and
verification. On cold reopen accept only the two complete root/queue
pairs. A short queue-path credit or a stale receipt must not reserve
generations. Verify prior and new rows exactly, reject retirement while
retained, release the snapshot and verify ordinary retirement with current
bytes intact. Compare narrow and wide queues with the same changed paths,
and exercise an additional split. Report mandatory validation separately
from path update reads and writes. Flip a byte in an inherited page and
require refusal before the marker. Reject the design if path work grows
with untouched queue width, if cuts lose debt, or if reclaim can free
anything still reachable. Qualification also
requires demonstrating cleanup of abandoned staging and measuring
exclusive downtime separately from steady-state retirement cost. No
operator or mounted path is enabled by this design.

`RebakeSelection.v` models the paired selection and the independent
retirement check. It assumes verified in-order media recovery and exact
reachability at retirement; it does not prove the page codec or either
assumption on a real member.

### Recover abandoned rebake staging

Keep one outstanding attempt on the exported raw singleton. The receipt
ceiling is not its inventory. The current 64-byte marker stores the Pool
ID and highest reserved generation, with a checksum. Both userspace and
native paths read it. Unused generations burn on reopen, exact restage can
reuse an older pair without appending one, and the final selector also
consumes a generation. Neither a generation interval alone nor a final
manifest written after staging accounts for a cut during the first seal.

Before issuing either seal, write a separate Pool-internal attempt record
in the funded raw prefix that also writes the ceiling. Keep the ceiling
wire format unchanged. Write the ceiling first and the inventory last in
that prefix, then read back both after the same barrier. Do not issue
staging unless both validate. When no ceiling advance is needed, a new
attempt still needs a durable inventory record and a fresh ceiling check.
Use a fixed lookup key and the digest of the verified record as its ID.
Bind the record to the Pool, member, placement epoch, exact predecessor
selector, raw append-span birth, and a checked window of record sequences
and bytes.
Include the allowed new object roles and receipt generation interval.
The current two seals admit at most 34 non-selector objects (two in the
first seal and 32 in the second); refuse a larger inventory. Each seal
still has its own payload limit. Exclude the inventory and the selector
records from candidate ownership even when they share the same span.
Before each append, check that its actual end and sequence fit the window.
Quote the widened prefix, its stop header and readback, both seals,
selector, and enough cleanup space before issuing it. This requires no
unbounded member scan and puts no new record on ordinary file sync.

The claim must exclude every other writer to that append window, not
just other rebake workers. Recovery reads the inventory through the same
retained member and fences unresolved attempts before another owner can
write, relocate, consume the window, or replace its inventory. Put this
check at Pool admission, including native admission, before ordinary
replay can mutate the member. Read-only inspection can report the outcome
without changing media. Do not copy live-process location handles to
disk. Recover durable record identities from verified
frames with exact member, epoch, sequence, role, subject, and receipt
binding. Strictly walk only the admitted sealed prefix. Never turn an
unused generation, an exact reused pair outside the window, or an
unverified tail into owned staged data. An exact older pair may be reused
only if independently admitted; an unresolved attempt cannot donate it.
A partial write can leave a payload without a receipt; pass it to the
raw orphan path only after proving the prefix and receipt absence.
Corrupt or ambiguous inventory, receipts, or a selector fence mutation
rather than authorizing reclamation. A missing inventory lookup is not
proof of absence if the raw replay stopped at an ambiguous prefix.

Exported rebake now reads a complete zero stop at the recovered replay
frontier on the retained member before granting a rebake Pool. Userspace
replay can recover the preceding prefix even if this check refuses;
read-only inspection and ordinary replay keep that behavior. A zero stop
is only one admission condition. It does not prove that earlier records
contain no unresolved attempt.

Userspace raw Store open now refuses writable admission if replay finds
the fixed attempt key. The check precedes receipt and deletion recovery
and does not decode or clear the record. Read-only open can still recover
the predecessor. This covers visible records only; native admission and
cases where a damaged prefix hides the key still gate inventory writes.

#### Make the write guard independent of the object log

Keep the attempt record as the authority for which frames an attempt owns.
It cannot also serve as the only write guard: malformed framing before
that record can make ordinary replay return a prefix that omits it. Do not
change ordinary recovery to reject all torn tails, and do not infer safety
from an absent key, an empty-looking header, or the ceiling high-water mark.

Use a guard in a dedicated, aligned member control sector outside the
replayed append spans and their checkpoints. Bind it to the guarded format,
Pool and member identities, and a checked monotonic guard revision. A valid
record says `Clear`, `Preparing`, or `Armed`. Both held states bind the
expected attempt digest and the same attempt identity.
An unreadable, missing, zero, or invalid sector never means `Clear`. Use
one sector for the first implementation. A tear may require offline repair,
but there is no alternate stale `Clear` copy to select. Do not share a
physical write unit with a discovery label, receipt selector, span selector,
or destruction witness. Extend the shared raw member geometry rather than
borrowing apparently unused bytes between the existing selectors.

Make the guard mandatory under `REBAKE_GUARD_INCOMPAT` (bit 11 in
`features_incompat`). The reservation does not add the bit to any supported
mask or enable creation.
Start on newly provisioned, opt-in singleton members; do not activate it in
place on an existing member. Initialize the guard and bind its location
before publishing any usable discovery label. Every discoverable label
copy for this format must require the feature. Change the raw format
identity too: label-free Store opens must reject the new raw format, not
fall back to an old append layout. Verify both refusals with old binaries.
Trace low-level import, checkpoint, and administrative paths that can
overwrite or invalidate protected bytes. Do not enable the feature before
both the native and userspace writers have passed these checks.

##### Put the guard before the trailing discovery label

Keep the Store header, selector offsets, first append offset, and trailing
label offset unchanged. For the guarded format, reserve `[L - 4096, L)`,
where `L` is the held member's capacity minus `POOL_LABEL_SIZE`. The append
and checkpoint region ends at `L - 4096`; the legacy format still ends at
`L`. Do not choose the layout from the guard contents. Choose it from the
validated raw format header at the existing `FORMAT_OFFSET` and require
matching label features on labeled paths. Decode capacities with checked
arithmetic. Refuse a member unless its usable capacity and actual backing
offset permit a separate 4 KiB write unit, and the reduced log still fits
the existing minimum segment and stop. Start with carriers whose logical
and physical block sizes and alignment are known to fit that unit; do not
round a misaligned label down or infer physical isolation from a path.
Alignment does not make the guard write atomic; an invalid readback must
still fence writers.

Userspace now recognizes the `TFSBLK3` raw header at the existing format
offset. It checks the fixed header length and version, checksum, nonzero
identities and capacity-derived guard range. It then reads a single
`TFSRBG1` sector on the same descriptor. The checksum binds the sector to
the exact raw header and byte offset. A clear sector has a nonzero revision
and no attempt or digest. `Preparing` uses its revision as the attempt ID;
`Armed` keeps that ID and advances the revision by one without wrapping.
Both held states carry a nonzero expected inventory digest. The decoder
checks a single observation, not its persistence or order against earlier
observations. Ordinary opens still refuse every guarded state. This does
not qualify physical alignment or enable guarded creation. The legacy
shared decoder still refuses the new raw magic.

Derive one immutable geometry on the retained descriptor. Pass its data end
to Store replay, span recovery and rollover, checkpoint inventory verification,
record and stop-header writes, raw readback and compaction, and capacity
accounting. Native `Member::clean_identity` and its append and checkpoint
callers must use that same end. Keep the whole-member size for label lookup,
retained ranges, and topology identity. Reject any descriptor, record,
or readback range that crosses the new end. Test a valid last stop ending
at the bound and a one-byte overrun, including during checkpoint reuse.
Using the tail rather than shifting `DATA_START` preserves the genesis
span and predecessor rules. It reserves one fixed block per member, not
per span, and needs no search or per-write format probe.

Userspace now retains the replay end with the whole-member size. Direct,
leased, and receipt-wave reads use that end rather than subtracting the
label size again. Write-space checks may narrow the admitted end if the
backing shrinks, but cannot widen it.

The explicit raw Store guarded inspection opens a read-only descriptor and
requires exact Pool and member identities, a clear guard, and matching span
and receipt selectors. It accepts a genesis span or one selected checkpoint,
not a serial span chain. It checks the descriptor, inventory and record ranges
against the guard start and requires a complete zero stop inside the active
window. A visible attempt key contradicts a clear guard and refuses inspection.
The caller must keep the member stable; this is not a Pool import or recovery
owner. Ordinary Store, bootstrap and native paths still refuse guarded media.

##### Publish guarded creation only after the member is complete

At `tidefs/tidefs@2fd480860`, `PoolCreator::create_pool_inner` holds the
creation handle and checks Store bootstrap before `--zero`. It publishes
both discovery labels, calls `bootstrap_labelled_pool`, and writes the
initial commit region and system area. The final writes touch only the
encoded label: the leading label's reserved padding overlaps separately
owned root regions. Preserve the legacy order for unguarded creation.
The guarded variant cannot use labelled bootstrap as its admission gate:
either label can expose an incomplete member after a cut.

Start with a fresh, unencrypted, non-clustered singleton. Before issuing a
write, hold exclusive custody of the retained member and verify its stable
identity, capacity, and physical write geometry. Use checked offsets on
that descriptor, not a path or a separate device open. For the first
release candidate accept only an independently qualified, directly backed
Linux block device with a known start and no unverified mapping layer.
Require positive, power-of-two logical and physical units that divide 4096,
logical no larger than physical, zero alignment offset, and a member start,
guard start, and label boundary aligned to 4096 on the actual backing.
Revalidate before publication or retry; membership or geometry drift
fences. Do not infer this from logical sector size, file size, or an
advertised atomic-write capability. Files, loop, mapper and remote carriers
can test refusal or cut handling, not qualify physical writes. Qualification
must verify that a guard write preserves both adjacent regions and that a
flush survives power loss. A torn guard is still invalid, not clear.

`probe_guarded_block_geometry` supplies only the reported-geometry check.
It compares capacity on the retained descriptor, resolves the backing
range, and checks logical and physical units and alignment. A loop can
report zero alignment offset even when its backing range starts at byte
512; compare the resolved offset as well. A successful result grants no
custody, physical qualification, or write authority.

Use the following order on the held descriptor. Sync and compare exact
readback at each boundary before issuing the next write group:

1. Verify both label headers and the bootstrap-owned ranges are blank.
   This includes the raw format, guard, selector slots, the exact initial
   marker and stop ranges, and the fixed root regions. Do not zero an already
   started guarded member. Bytes beyond the initial stop confer no authority.
2. Persist the exact guarded raw identity, then the initial `Clear` guard
   with revision 1. Do not submit a later write while either is uncertain.
3. Persist both genesis span selectors, the initial receipt selector
   copies, generation-zero marker and zero stop. Verify them using the
   reduced log end. Persist and verify the initial userspace commit record
   and native-readable root structures before making either label usable.
4. Publish and verify the trailing label first, then the leading label,
   both with the guarded incompatible feature. Preserve each label's exact
   owned byte range. Return creation success only once both copies and the
   genesis evidence match. Do not allow staging or ordinary writes just
   because a label became discoverable.

`verify_guarded_store_genesis` checks the Store part of that sequence on the
retained descriptor. It requires the exact identities, clear revision 1,
initial selectors, no zeroing witness, and the complete uncompressed
generation-zero marker frame followed by a full zero stop. It compares
fixed ranges below the guard without replay or repair.

`verify_guarded_singleton_publication` adds exact initial root and discovery
label checks on the same retained member. It requires the caller's expected
Pool name and identities. It checks the full initial commit reservation,
including the system area, and treats the leading label as blank only if
the entire label-owned range before the commit region is zero. It reports
an exact trailing label with a blank leading range, or two exact labels.
Neither observation grants custody or permission to write, repair, or
import. It supplies no evidence about physical durability.

On retry, a wholly blank observation can start. With an exact trailing
label and blank leading label, fill only the leading label, and only after
independently verifying the exact initial identity, geometry, clear guard,
genesis and roots. Two exact copies with those prerequisites need no write.
Refuse all other cuts, including raw-only with a valid guard, leading-only,
a missing, torn or held guard, and valid labels with contradictory roots.
Refusal leaves the media unchanged; recovery of unlabeled partial creation,
in-place conversion and automatic repair are outside this slice. These
rules do not grant any ordinary write or read-write import authority.

The ordered writes require bounded fixed-region work at creation, not a new
per-append flush, full-device scan, or replicated coordinator. A label-first
shortcut saves no necessary durability work and cannot give equal recovery
guarantees after a cut. On an inexpensive disk each barrier raises create
latency; keep that cost off ingest. At scale, qualify independent devices
in parallel with bounded workers, but do not extrapolate singleton label
completion to a roster: multi-member discovery needs a separate authority
rule. This is not a throughput or OpenZFS/Ceph performance claim.

[`GuardedCreatePublication.v`](../../proofs/local-root/GuardedCreatePublication.v)
checks retry decisions under verified observations and retained custody.
It does not prove that the carrier preserves adjacent writes or reports
durability honestly. Before enabling a writer, run a disposable singleton
through successful create and existing read-only inspection; cut before and
after every barrier including short writes, recreate custody, and compare
whole member bytes on every refusal. Include aligned and misaligned
carriers and reject any recovery that rewrites verified evidence or treats
a partial publication as blank. The real-device gate also checks guard and
neighbor survival across a flush and power cut. A loop test alone cannot
pass that gate.

The legacy Store checks the raw header before replay or bootstrap mutation,
including `LocalObjectStore::open_block_device_writable_unbound`. The native
admission path checks label compatibility and the raw header. Those are
source observations, not old-binary evidence. Raw-header rejection is also
needed in legacy creation: its preflight runs before `--zero`. When the
raw header is blank and the guarded layout fits the member, current
creation preflight also checks the guard magic at its computed offset. A
recognizable orphan guard contradicts a blank member, even if it cannot be
authenticated without the raw header. This check is one fixed read, not a
search for lost signatures or authority to resume provisioning.

Offline label-only administration can bypass Store open. Current userspace
export and destroy now check the raw magic on each retained member before
any label update. A recognizable guarded magic fences even a corrupt header
or a legacy-compatible discovery label. Zeroing resume already requires a
legacy Store identity before it can read a zeroing witness. These checks do
not establish what an already shipped binary does or authorize guarded
administrative mutations.

Start validation with disposable guarded images built by the fixture,
without an inventory writer: decode and check ranges, then test refusal by
an unchanged legacy binary. Use labeled, raw-only, and contradictory copies,
and compare entire images after refusal. Keep a legacy-formatted success
control. Run new userspace and native opens against the last valid append
and a crossed bound before permitting guarded provisioning outside QA.

Under the retained exclusive claim, a rebake precomputes the expected
inventory digest and verifies its credit. Persist and read back `Preparing`
before writing the ceiling/inventory prefix. Only after verifying the
durable prefix may the owner persist and read back `Armed`. Neither seal
may issue before that readback. If custody is lost, the next owner uses
only durable evidence. On guarded members, ordinary writers check for a
valid `Clear` on their held descriptor before any repair or append. Neither
held state grants a read-only opener permission to repair. Only a separate,
bounded recovery path may resolve an attempt.

| Cold observation | Permitted action |
| --- | --- |
| Valid `Clear`; no visible attempt | Continue existing ordinary admission checks. |
| Valid `Clear`; visible attempt | Refuse writes. The two records disagree. |
| Valid `Preparing` | No stage could have issued. Verify the predecessor and settle the ceiling prefix without reusing burned generations. Clear any exact matching inventory; if the prefix cannot be settled, keep the fence. |
| Valid `Armed`; matching durable inventory | Resolve the exact predecessor or installed successor as described below. An ordinary writer still refuses. |
| Valid `Armed`; missing inventory without an exact terminal record, or mismatched digest | Keep the fence. Do not reconstruct ownership from the ceiling or reclaim by key. |
| Invalid or unreadable guard | Refuse writes independently of the object log. Read-only inspection may still recover the predecessor if its own checks pass. |

A zero stop before the expected inventory does not prove it was never
published; it might hide durable bytes. `Preparing` supplies independent
evidence that no stage could have issued, not that no inventory was written.
Qualify loss of the guard, cuts through each guard write, and damage before
a durable inventory on disposable Linux media. Separate crash-ordering
guarantees from arbitrary rollback of an earlier valid sector, which this
one-sector design cannot detect alone.

Clear the guard only after the stage issuer is terminal, the selected
transfer or exact retirement is durable (or `Preparing` proves there were
no stages), and the inventory is verified absent or durably cleared. Write
terminal evidence bound to the attempt before clearing its inventory. Keep
that evidence until the guard clear is durable: a cut after inventory clear
but before guard clear must not make a damaged inventory look like a cleared
one. A torn guard clear still fences normal writers. Recovery may retry a
proved clear, not repair an ambiguous guard by fiat. Account for the terminal
record and guard transitions in the recovery reserve.

This adds a bounded read to cold writable admission and three durable guard
transitions per offline attempt, not per file sync or stage object. It
requires no extra device and keeps ordinary crash recovery on unguarded
members unchanged. Measure the additional offline time on inexpensive
media; if repeated barriers dominate a maintenance window, batch work
inside the already-bounded attempt. Do not exchange the write fence for a
throughput win, or extend this singleton protocol to multi-node tiering.

#### Resolve the selected attempt

Publish an installed-attempt digest in the same canonical selector as
the successor filesystem and reclaim references. Before selection, check
that every newly sealed data or queue object transfers into the exact
successor graph; there are no unused authenticated stage objects on a
successful attempt. The canonical selector's own frames remain under
existing Pool selector recovery, not file reclaim. Keep the digest until
the inventory has been durably superseded or cleared; a later checkpoint
cannot discard the only witness first. Recovery distinguishes these cases:

| Verified result | Recovery action |
| --- | --- |
| Verified `Preparing`, with the exact predecessor and a settled ceiling prefix | Burn reserved generations; no receipted stage cleanup. |
| Exact predecessor still selected and no in-flight issuer | Start bounded cleanup of only the verified newly written pairs. Keep reachable or changed pairs; do not infer abandonment from age. |
| Exact installed-attempt digest selected | Keep its payloads and queue pages. Clear bookkeeping in a later funded checkpoint; never retire them as abandoned. |
| Neither selection can be verified | Keep custody and the write fence. A reported failure or an expired claim is not a selection result. |

Before the first cleanup append, durably close the abandoned attempt's
stage window at its verified end. The cleanup record binds that end to
the attempt, so a restart never parses cleanup records or unused window
space as more staging. Price this recovery-only write and barrier in the
cleanup reserve. If recovery cannot verify the end, leave the fence in
place. Do not advance span geometry while the inventory still needs the
original frames for classification.

Use the existing exact Pool retirement path for abandoned receipted pairs,
with independent current and retained reachability checks. Recheck the
observed birth under the same retained owner that issues retirement;
a key-only cleanup list is not sufficient. Keep the inventory until the
handoffs are durable and any unreceipted tail has separate durable
ownership. On a retry, an exactly absent pair may finish the handoff;
a different birth must never be deleted. Clear bookkeeping
last, after verify-and-retire or verify-and-transfer, and count capacity
only when the allocator admits reuse. No recovery error restores the
spent receipt generations. A verified selection can be reported before
clearing custody, but ordinary writers remain fenced until the inventory
and guard clears are durable. Count that time as part of the outage. The
first exported carrier serializes inventory admission and does not permit
automatic retry after uncertain selection.

**Is this good enough?** The bounded inventory avoids a full extra log
scan, but the guard and terminal evidence cost durable writes. Reject the
design if the extra inventory and cleanup reserve make
steady retries consume capacity faster than an ordinary checkpoint can
return it. The single inventory slot is a correctness limit, not a
supercomputer design: wider placement needs independently owned
inventories per member or append lane, batched candidate transfers and
the same selector decision. Do not put an inventory-wide scan on the
foreground path to make the offline trial look competitive.

On Linux loop members, cut after each marker-prefix record, after each
seal, on either side of selector verification, and after closing the
window and before clearing inventory during cleanup. Include exact
restage reuse, an unused generation gap, a bad inventory frame, a changed
placement birth, and an unrelated receipted guard. Verify that a new
writer cannot bypass unresolved custody. Check
both cold outcomes, exact live and snapshot bytes, the guard, and repeat
cleanup after another cut. Verify physical reuse separately by allocating
over a retired range without disturbing selected data. This is a design
for the next carrier; the existing fixture does not yet write inventory
or resolve abandoned stages.

`RebakeWriteCustody.v` models the additional cold decisions. Exact
selector recovery, reachability, and verified frame ownership are inputs,
not guarantees established by the model.

Start with the format and admission boundary on disposable members.
Test old binaries against both labels and the raw format header. Under the
real import claim, exercise `Preparing` with a torn prefix, `Armed` with no
staged objects, and a damaged frame that hides an `Armed` attempt's key.
Verify both writer paths refuse and read-only inspection writes nothing.
Keep staged append and retirement disabled until the decoder, both
admission checks, and the verified window close agree.

Test this path through the real import owner on a disposable Linux
member. Try it while another owner holds the Pool, and replace the
member's pathname after admission: refusal or all work on the retained
member are the only allowed outcomes. Include exact-fit and one-short
credit, a cut after each staging seal and before final selector readback,
and a failed release after verified selection. Check the exact file, holes,
guard, snapshot, selected receipt and outstanding occupancy on fresh
read-only import. Count time from exclusive admission to normal release,
and report it as service downtime, not improved foreground latency.

**Is this good enough?** It is a useful first correctness carrier and
does not impose a separate device or permanent copy on cheap hardware.
It is not a competitive online tiering design: taking a Pool offline
per chunk would lose to a system that can move work without stopping
service. Do not scale this path by widening its exclusive scope or
silently invoking it from the mounted scheduler. The online successor
must keep eligible reads independent and place its seals on a proven
independent route or under an actual blocking bound. Compare at the same
durability and availability floor; report downtime and withheld capacity
alongside bytes and throughput. No OpenZFS, Ceph, or scale result follows
from an offline move.

## When a floor does not fit

On a healthy queue, service durable drain from its reserved share with
bounded work; do not depend on a permanently quiet foreground. Classify
repair as mandatory only when a live protection obligation requires it.
Keep optional work paused if foreground misses its objective, durable
progress misses its floor, or estimates expire. Completion and control
still run. Preserve existing foreground durability and already acknowledged
recovery obligations. Throttle admission before promising new drain work;
requests that cannot be accepted at their requested floor wait outside the
owner or fail according to the current carrier contract. Never acknowledge
a lesser floor to relieve pressure.

A device outage or common queue stall can make both service objectives
impossible. At that point keep completion/recovery runnable, fence or use
an already authorized route under the existing rules, and report which
obligation is stalled. Do not promise bounded data completion through the
stall. Report the bottleneck, the oldest outstanding debt, and whether the
floor was missed, its bound expired, or an issued operation still holds
custody. Restart optional admission only after fresh viable observations
for the current scope and after its existing recovery/backpressure cuts
clear. The [durable ingest reserve](../../proofs/local-root/IngestDrainReserve.v)
still pays for the **whole** drain, not just the next service quantum.

## Qualify the first implementation

[DeferredServiceBudget.v](../../proofs/local-root/DeferredServiceBudget.v)
checks the arithmetic for each named resource, excessive blocking and
stale-scope refusal, cumulative admission, carrying an outstanding
charge, and leaving durable debt unchanged without verified selection.
It assumes the caller enumerates the real bottlenecks, serializes debits,
and supplies trustworthy bounds and release evidence. It does not prove
queue scheduling, bound a barrier, or verify a Linux carrier.

Test the mounted signed path on the same release build, keeping the
acknowledgment floor and barrier sequence fixed. Start with two existing
seals. Compare the current policy with bounded admission under the same
paced foreground and offered background load. Report foreground p95 and
misses from scheduled offer, verified background completions or retired
debt per second, oldest debt, longest owner hold and full drain time.
Charge attempted I/O; report refusals and unfinished attempts separately.
Validate one-short credit on a write or barrier budget with spare read
credit, and a long step that fits in bytes but fails the delay bound. Hold
an issued operation across a window boundary, verify it hasn't regained
credit, and show that control and eligible independent work continue.
Check exact manifest and snapshot bytes and the selected root after a
fresh reopen. Test loss of the queue separately from ordinary overload.

**Is this good enough?** On inexpensive hosts, fixed reservations and one
optional in-flight step keep overhead low, but can mean no safe rebake
window on a single busy disk. Prefer deferral to borrowing from a known
uninterruptible barrier. Wider hosts should assign separate queues only
where backing service is independent; keep shared uplinks charged to
avoid a checkpoint storm starving recovery. The design protects both
objectives without assuming a faster device, special accelerator, or
unbounded queue. It qualifies neither objective in production. Repeat on
physical storage and representative checkpoint and repair workloads, with
matched OpenZFS or Ceph guarantees as applicable, before making performance
or scale claims. Do not add scheduling machinery if it cannot recover its
cost against the existing mounted path.
