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

Keep the selected reclaim index and its existing pages when replacing the
filesystem root. The move neither services those obligations nor uses
them as retirement authority. Ordinary writable reclaim still checks
snapshot reachability before deleting an object. This checks continuity
for a healthy selected queue, not recovery of a damaged queue or
retirement of objects superseded by rebake itself.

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
