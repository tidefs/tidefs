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

### Find the work required by one sync

**Proposed Pool rule.** A file sync and a volume FLUSH can share work
without waiting for all dirty datasets. Each carrier states what its
request covers. File code includes the metadata needed to recover the
requested bytes. Volume code captures the ordered writes covered by the
barrier, including writes from other queues. A FUSE close `FLUSH` is not
a block FLUSH. Neither carrier decides which physical writes can be skipped.

Capture the request under the owner against a verified base. Number the
outstanding replay units so every dependency points to a smaller number.
Keep an atomic operation such as a rename in one unit. Include dependencies
from overlapping writes, metadata and allocation changes, and the actual
log and selector format. In a contiguous log, a record needs the prior
uncovered record even if the operations touch different files. A covered
predecessor can leave the graph only with proof for this base and the
requested durability. Do not rank units by worker completion time.

For example, unit 0 changes shared allocation state, 1 installs a file
extent, 2 writes a volume block and 3 updates the file's retrieval metadata.
Units 1 and 2 require 0; 3 requires 1. With independent replay prefixes,
the file needs `{0,1,3}` and the volume `{0,2}`. If unit 2 is held, the file
can still sync. If the selected representation requires 3 to follow 2 in
one unbroken prefix, add that edge: the file now waits too. Omitting that
edge to speed up the file would leave a hole on import.

```text
mark the units named by this request
for i from newest to oldest:
    if marked(i): mark every direct predecessor of i
```

[SyncDependencies.v](../../proofs/local-root/SyncDependencies.v) checks
that the result contains the request and all its predecessors, and that
every sufficient closed set contains it. For two requests on the **same
view**, marking their union gives the union of the separate results. Share
the physical work, not the replies. Keep each request's membership and
durability requirement: an eligible replay record for one request does
not satisfy a final-placement requirement for another. If a joint seal
fails, require independent durable evidence before answering either one.

For `n` pending units with `e` edges use an inline mask for a small group,
then a bitmap and predecessor lists. The backward pass costs `O(n + e)`
time and `n` mark bits beyond the lists. For sparse requests in a large
window use a bounded stack and mark on insertion. Visit only reached units
and their edges. Compare against the backward pass before switching. Keep
the stack and marks within admission credit. Do not allocate a bitmap of
the whole Pool per waiter or per remote node. At a remote boundary use an
authenticated covered prefix for the exact authority or resolve its real
dependencies. A remote queue position is not coverage.

If the sparse walk runs out of scratch, restart the bounded dense pass
on the same snapshot. If ranks, dependencies or base evidence are missing,
do not guess a smaller set. Revalidate or use the existing complete
checkpoint path before effects. Once publication starts, preserve the
selected chain and reconcile uncertainty. Recheck the base before issuing
the decision; a concurrent fold cannot just clear a bit. Persist exact
covered cuts and validate the same dependencies on replay. The proof
assumes a complete graph and a stable base. It proves neither assumption
nor the durability of any selected prefix.

**What can improve?** This can remove waits for unrelated work in the
[mixed comparison](adaptive-storage.md#compare-file-and-volume-sync-on-the-same-mirror).
It cannot shorten an unavoidable chain of device barriers. The serial
[installed mirror run](../../validation/sustained-mirror-zvol/README.md#offline-verified-b9c0b688-phases)
had no second caller to group with. Keep that control. If every sync still
needs the full group, measure which edges force it before changing the
scheduler. Revisit the durable representation if prefix order dominates.
Reject a shortcut that moves the same work to export or cold replay.

### Separate the write producer from the publication turn

A [mounted census](../../validation/performance/hosted-singleton/READY-FILE-SYNC.md)
found no extra selection to remove by gathering consecutive ready file
syncs. Stock FUSE already publishes buffered peer writes that enter before
that commit. The next local trial should test the opposite boundary: keep
one commit sealed and deliberately hold its member barrier while a later
ordinary, disjoint write enters a bounded successor group. The first
publication must neither read that later buffer nor pay for its allocation.
A covered sync can finish without a second selection. A successor sync
must wait for its own durability boundary.

Use the existing owner and Pool admission. The host write lane may prepare
immutable images for the sealed or successor group, but the owner alone
assigns allocation and selects roots. Initially allow only writes to
precreated disjoint files and exclude mutations that change either group's
namespace, allocator identity, or protected extent geometry. Keep the
successor in memory until its exact placement is granted; worker completion
must not expose speculative records at the ordinary replay frontier.
If the successor charge or dependency check fails, keep the current
ordered path or wait within the existing request bound. Do not add a
per-mount executor or a gather timer.

The [chunk encoder split](../../validation/chunk-payload-binding/README.md)
lets a worker choose stored bytes without selecting an inode version. The
next producer trial must still keep the request's input lease and policy
until collection. A plain or rejected-compression result should name that
same input instead of sending a second plaintext copy. The owner checks
the live request and binds the final identity before checksumming or
sealing the full frame. Do not treat a codec result as a placement receipt.
A [private close-path trial](../../validation/host-chunk-codec/README.md)
routed chunks from separate Pool processes to one service and checked
exact bytes after worker loss and wrong replies. Its per-chunk socket
handoff and owner-side decode cost more than local encoding. Trial a
bounded request handoff at ingress, not another per-chunk round trip at
close. A primitive worker is not the foreground write producer.

The [combined persistence path](../../validation/mounted-successor-ingress/README.md#same-candidate-for-the-synchronous-publisher-and-the-private-carrier)
now returns the bounded candidate before the strict reclaim check. The
ordinary caller retains its queue guard through selection; the private
carrier uses the same candidate construction. This split does not let the
normal FUSE callback return to receive another request. A parked route
must replace held locks with checked, single-owner settlement before
using this handoff across turns.

A [Pool credit control](../../validation/mounted-successor-ingress/README.md#price-the-checkpoint-and-successor-together)
held a file claim against the same combined checkpoint plan used by the
publisher. The Pool refused the joint plan when it was one byte short,
even though ordinary admission accepted the file claim on its own. The
checkpoint and exact-fit claim both survived settlement. This test does
not keep the checkpoint's own credit across a parked media operation or
admit a new write through FUSE.

A [gated member test](../../validation/mounted-successor-ingress/README.md#retain-both-claims-until-the-member-barrier-settles)
held the checkpoint debit and transferred one precharged successor slot
before submitting the member sync. The original slot became a normal
payload claim only after the Pool installed the exact checkpoint. A failed
prepare left the owner fenced; reopen selected the predecessor. This
internal test did not acquire the filesystem's dirty-write permit or run a
FUSE request.

The [filesystem engine test](../../validation/mounted-successor-ingress/README.md#keep-the-later-write-out-of-the-closing-group)
kept the later write's permit out of the closing group's inode map. The
first checkpoint then cleared its own permits without releasing the later
write's charge. After the first barrier, the normal buffer took the same
permit and claim. The later file still needed its own `fsync`. This test
called the engine directly; it did not send a kernel request.

A [Linux FUSE fixture](../../validation/mounted-successor-ingress/README.md#receive-a-write-before-the-earlier-sync-replies)
then charged a real kernel `WRITE` during the held member barrier.
It kept the original reply until the closing sync settled and the buffer
accepted the same claims. An injected prepare error returned `EIO` to
both calls. The fixture uses a private receiver and one preselected
file slot. It does not qualify daemon routing or host-wide worker sharing.

A [kernel cancellation test](../../validation/mounted-successor-ingress/README.md#interrupt-only-the-admitted-write)
interrupted the admitted write before the member sync proceeded. The write
returned `EINTR` without entering the file buffer. The earlier `fsync`
succeeded, and reopen recovered the new earlier file and the old later file.
The private receiver tracks this interrupt by request ID; ordinary daemon
routing still needs its own test.

The [native Linux receive-loop test](../../validation/mounted-successor-ingress/README.md#collect-deferred-replies-without-another-request)
collected a parked reply without waiting for another kernel request.
A lost completion source still let `close()` receive its `FLUSH` error.
The daemon does not use this route yet. To do so, split its existing
file-sync dirty capture from storage and terminal settlement. Keep
same-inode write and close ordering without holding the inode gate or
engine mutex across the parked wait. A completion source may notify the
receiver; it must not select roots or retire dirty ranges.

A [real-adapter probe](../../validation/mounted-successor-ingress/README.md#hold-an-adapter-reply-after-the-storage-barrier)
let a write to another inode finish while the first `fsync` reply was
held. The member barrier had already finished. The same-range hard-link
write did not finish before the reply in these mounted runs. A separate
adapter test forced that order and showed why byte offsets alone cannot
identify the dirty state that a completion may clear. Keep range
settlement under the owning sync until it has an exact operation identity.
Do not apply a delayed success or error to a later write by offset.

The [raw witness barrier trial](../../validation/mounted-successor-ingress/README.md#separate-member-sync-from-root-selection)
separated one member `fdatasync` from staging and verification. While the
syscall was pending, the normal selector copies still named the predecessor.
An `EIO` or witness readback failure fenced the owner. The next cut must
keep the exact staged prefix and its charge under the same Pool owner while
passing only the member operation to the shared write lane. Match the return
to the original owner, member and attempt before running tail and witness
readback. Neither a syscall completion nor a timeout can release custody or
authorize root selection on its own.

An [owned-barrier probe](../../validation/mounted-successor-ingress/README.md#bind-the-member-result-to-one-attempt)
passed a duplicate of the admitted member descriptor to a worker while
keeping the checkpoint at its owner. Without the attempt check, a success
from a different member moved both selector copies even though that
worker had never synced the staged member. The local probe joins the
worker. A shared service must carry exact owner and attempt identity
across the process boundary and preserve custody on timeout or lost
transport until the previous operation is terminal.

In the [cross-process probe](../../validation/mounted-successor-ingress/README.md#keep-the-pool-fenced-when-the-worker-disconnects),
the worker shut down its reply stream while it still held the exact member
descriptor. The owner fenced writes and kept custody until it reaped the
worker. A shared service cannot treat EOF as the end of I/O. It needs a
separate way to establish terminal status before admitting a new writer.

The [owned checkpoint trial](../../validation/mounted-successor-ingress/README.md#retain-a-checkpoint-after-its-inputs-go-away)
keeps the dependency bytes and the staged debit in the same Pool-owned
value. Clean cancellation restores the debit. Losing the value with the
staged debit still in it fences the writer instead. The native receiver
can use this lifetime once the Store has a separate submit and collect
boundary; holding an owned checkpoint does not itself split that call.

The [split singleton trial](../../validation/mounted-successor-ingress/README.md#keep-the-pool-with-the-owner-during-member-sync)
puts that submit and collect boundary in the Store. The Pool keeps the
staged prefix, its debit, and the authority to select; the worker runs
only the member sync. The private FUSE fixture admitted one disjoint
write during the wait. In the [native adapter trial](../../validation/mounted-successor-ingress/README.md#dispatch-a-native-read-during-the-member-wait),
a peer file read completed before member sync began. The adapter kept
the original reply and collected it from its completion descriptor.
The [successor write trial](../../validation/mounted-successor-ingress/README.md#hold-one-native-write-for-the-next-checkpoint)
admitted one disjoint overwrite with the same receiver. Its reply and
debit stayed outside the closing checkpoint. The ordinary mount still
needs a host-wide service and admission rules for the other requests,
close, and maintenance.

The [shared member-sync trial](../../validation/mounted-successor-ingress/README.md#share-member-sync-capacity-across-pool-processes)
put two Pool processes through one bounded service. Each owner kept its
own selection and completion reply. The service refused a third
reservation while both slots were held. Closing the result stream did
not release the Pool with the held member. This qualifies the member
barrier in the test carrier. It does not route ordinary reads and writes
through separate host-wide foreground pools.

The [shared read trial](../../validation/mounted-successor-ingress/README.md#fetch-native-read-payloads-through-a-shared-service)
let two Pool processes use a separate service for positioned reads of
already selected frames. The Pool owner kept the raw generation pin,
verified the returned frames and receipts, and replied to FUSE.
The trial covers one qualified direct-read shape. It leaves manifest
and receipt preparation in the owner and does not qualify buffered
read routing or ordinary foreground writes.

The [combined trial](../../validation/mounted-successor-ingress/README.md#settle-a-checkpoint-while-the-read-service-is-full)
ran both services on one FUSE receiver. Filling the read service did
not prevent a checkpoint for a disjoint file from settling on the
same mount. Losing the read reply stream did not disable checkpoint
completion. The owner still held the raw read pin until the reader
released its member descriptor.

The [paired lane witness](../../validation/mounted-successor-ingress/HOST-FOREGROUND-READ.md#hold-one-service-while-the-other-completes-across-pools)
ran separate READ and dirty-close WRITE services across two writable Pool
owners. Releasing one lane completed its operation while the other stayed
held, in both directions. The normal `pwrite()` still entered native
admission. Do not treat the witness as a route for ordinary writes.

The [positioned WRITE ingress trial](../../validation/mounted-successor-ingress/HOST-FOREGROUND-READ.md#route-a-positioned-fuse-write-before-dirty-admission)
put the kernel write itself behind one bounded slot per mount. Two Pool
processes used the same WRITE service. With the first request held, the
second Pool synced with two workers but could not with one. Worker loss
refused the pending write and retry. Owner loss did not free the slot
while the worker still held a descriptor.

Keep this route experimental. It returns an exact packet before native
dirty admission, so it proves routing and custody but removes no storage
work from the receiver. The next cut must carry useful, bounded write
work without giving the worker authority over the predecessor, extent
checksum, or selector. Keep native close and sync error boundaries.
The [interrupt trial](../../validation/mounted-successor-ingress/HOST-FOREGROUND-READ.md#reply-to-an-interrupted-write-without-releasing-its-slot)
separates the kernel reply from slot release before dirty admission.
Keep that distinction when introducing member work. Test same-mount
write progress and interruption across the new dirty and publication
boundaries. Price the complete persistence boundary against current
FUSE and matched OpenZFS. Do not retain an extra copy or round trip solely to
show that a host worker saw the request.

The [on-demand read trial](../../validation/mounted-successor-ingress/README.md#measure-on-demand-read-handoff)
removed the pre-reservation for repeated reads. It measured higher
latency in all six matched pairs, even without contention for service
slots. Keep the existing path by default. A replacement needs to
reduce admission and transfer overhead while keeping verification
with the owner.

The [shared write-body trial](../../validation/mounted-successor-ingress/README.md#prepare-a-mounted-write-in-the-shared-service)
used one service for codec work from two Pool processes. The owner
verified the decoded bytes, ran ordinary buffered write admission,
and selected the root. The test only covers one full-chunk overwrite.
The [fault trial](../../validation/mounted-successor-ingress/README.md#fence-failed-writes-before-root-selection)
kept the previous root after faults on either side of materialization.
The owner was clean before each request and required reopening after
such a fault. General mutation concurrency and performance remain open.

In the [pre-admission fault trial](../../validation/mounted-successor-ingress/README.md#retry-a-write-after-codec-reply-loss-or-interruption),
transport loss and kernel interruption left the old bytes visible and
allowed a retry on the same handle. The service kept its worker slot
until the worker stopped holding the request, even after reply loss.

The [matched write timings](../../validation/mounted-successor-ingress/README.md#measure-shared-write-handoff)
showed that codec handoff and early materialization lengthened every
paired run's median `pwrite` without a consistent `pwrite` plus `fsync`
gain. Keep this route off by default. The next comparison needs to
amortize transport and let a Pool keep more than one prepared request
without giving up ordered admission and selection.

The [persistent connection trial](../../validation/mounted-successor-ingress/README.md#reuse-the-write-connection)
removed per-write connection setup and the separate grant round trip.
It kept worker capacity independent of idle sessions, but did not
consistently improve the serial write-and-sync cycle.

The [two-write trial](../../validation/mounted-successor-ingress/README.md#prepare-two-writes-in-one-mounted-pool)
kept two writes to different files outstanding on one mount. The later
result arrived first, but the owner admitted it only after the earlier
write was selected. In a separate run, kernel interruption discarded
that ready result without changing the selected prefix. This is a
clean-owner fixture with one `fsync` per write. In the [service-death trial](../../validation/mounted-successor-ingress/README.md#preserve-an-acknowledged-write-after-service-death),
losing the codec process after that `fsync` preserved the selected
prefix. The pending write and retries on dead channels returned `EIO`.
Reconnect and request replay need a separate contract and test.

The [grouped overwrite trial](../../validation/mounted-successor-ingress/README.md#group-two-writes-behind-one-sync)
removed the barrier between two admissions. Both writes staged against
one selected predecessor, and one explicit `fsync` used the existing
mount-wide barrier to select both. A corrupt successor could be refused
before admission without invalidating the first write. A fault after
staging the successor fenced the owner and left the old root selected.
The fixture still serializes staging and publication. In the [matched
pair benchmark](../../validation/mounted-successor-ingress/README.md#measure-grouped-write-throughput),
worker preparation moved work out of sync but did not make the durable
cycle faster. Keep the fixture off the default path. The [stage timings](../../validation/mounted-successor-ingress/README.md#measure-staging-and-publication)
showed that materialization dominated the measured owner-side write work.
Publication remained a large cost in both arms. The [staging breakdown](../../validation/mounted-successor-ingress/README.md#count-member-barriers-within-staging)
found two strict member seals for the two files, even though the group
selected one filesystem root. A [multi-parent trial](../../validation/mounted-successor-ingress/README.md#seal-two-overwrites-together)
reduced that to one strict seal and retained exact readback. The trial
improved compressible throughput, but dense throughput and tail latency
varied against ordinary writes. Keep it experimental. The [root timings](../../validation/mounted-successor-ingress/README.md#measure-reclaim-verification-during-root-publication)
showed that the largest step was rereading the previously selected reclaim
pages. The [adjacent-frame trial](../../validation/mounted-successor-ingress/README.md#read-a-reclaim-page-with-its-adjacent-receipt)
verified the same frames in fewer reads, but kept the work on the Pool
owner. Keep both selector barriers. Bound the total verification work
before widening the route.

A [private ingress fixture](../../validation/mounted-successor-ingress/README.md)
exercised both orders: a shared worker completed the later request before
selection, and the first `fsync` returned while the worker was still held.
The later write stayed outside the Pool until both events succeeded. Both
read-only and writable imports recovered the expected bytes after each
cut. Repeat those checks on the production route, with the same exact
lease and a defined outcome for cancellation or provider loss.
Measure throughput, file p95, publication count and remaining drain work
against current FUSE and matched OpenZFS. If there is no
same-mount progress, or moving preparation leaves the cost in serial
allocation and publication, do not widen the worker path.

#### Seal the ready prefix without waiting for a peer

The two-overwrite probe waits for both prepared bodies before its shared
seal. That is a benchmark condition, not a dispatch policy. An ordinary
write must reach its reply and its next `fsync()` if no second write ever
arrives. Use the existing single-body path when only the head can run.
Use the multi-parent seal only for a contiguous, already-ready prefix
that fits the current claim. Do not start a timer to collect a pair.

The shared WRITE lane returns a prepared body under the original
request's lease. An uncompressed result can refer to that lease rather
than echo plaintext. The Pool checks the live handle, expected version,
range, and available credit before binding that result. A partially
covered chunk or a changed predecessor needs the existing guarded path;
worker completion grants neither dirty admission nor a placement receipt.
A lost or cancelled later request must not keep an independent head from
progressing. Its charge remains until custody is terminal. A failure
inside a shared physical seal is different: fence the uncertain group
and recover from the last selected root.

Test a lone writer with no peer, a ready head with the next worker held,
and a ready second body while its predecessor is held. In the last case
the second body must not enter the predecessor's selection. Include a
second Pool sharing the WRITE lane and an ordinary read that still
finishes on the READ lane. Count copies and strict seals through the
last explicit sync and drain. Compare the ready-prefix route with both
ordinary FUSE and matched OpenZFS; a lower seal count alone does not
qualify it.

The [mounted ready-prefix trial](../../validation/mounted-successor-ingress/README.md#let-a-prepared-write-run-without-a-peer)
verified the lone writer, held worker, reverse preparation order, and
corrupt tail in the private two-slot adapter. Keep production routing and
matched performance open.

### Share a content seal across ready FUSE closes

Start with consecutive, already-ready `FLUSH` requests on one local
mount and one Pool owner. Take only a bounded prefix for distinct files
with complete, eligible dirty images. Stop at an intervening operation,
a repeated inode, or an unsupported handle or image. Do not start a timer
or delay a singleton. Keep the existing transport access checks and
request order; gathering requests gives the transport no storage authority.

Use the existing small-file preparation and immutable Pool seal, but
separate sealing from installing per-file state. The filesystem-wide
drain can finalize a whole admitted group. The close path must instead
retain each dirty overlay and claim until its own exact completion. Under
the owner, match the dataset incarnation, inode, data version, dirty image,
and receipted placement before finalizing that close. Consume the seal
evidence once; do not make a successful close re-append or re-seal those
objects. Keep the ordinary close's error mapping, view invalidation, and
lock release. The shared seal does not select a root. If close-time
commit becomes due, finish the ordered commit before advancing to the
next close. Admission alone cannot rule that out: the time-based trigger
can become due while the members sync. A commit can itself drain a later
file or fence the owner. Revalidate each remaining close against that
result instead of treating its earlier seal evidence as a reply.

The Pool, not the caller inspecting `errno`, decides the batch outcome:

| Outcome | What each close may do |
| --- | --- |
| Refused before any persistent write or unsettled authority change | Dispatch the original requests individually, in order. A conflict or capacity limit for the group is not an error on an unrelated close. |
| Failed after a possible member write, without verified completion | Return the mapped error to the affected closes and fence that owner until reopen. Preserve the affected overlays and claims; do not retry inline or reuse apparently current receipts. |
| All members sealed and strict readback verified | Give each close only its own exact evidence. Retire only that file's matched overlay and claim after owner-side completion. A failed reply transmission does not undo a completion. |

Mark the first possible persistent write before reserving receipt
generations, not when the file payload is appended. Extending the
generation reservation can write to members. The existing batch API
returns an error but does not generally tell the close dispatcher whether
that attempt was clean. Expose a typed outcome at the existing Pool seal;
do not infer clean refusal from an `ENOSPC`, an immutable-key conflict,
or the absence of a reopen fence. Initially decline groups that would
extend the reservation or cross a root, span, or topology transition.
Unknown outcomes after admission use the conservative failure path.

Sharing an already-required member barrier reduces I/O even on shared
backing; it does not depend on parallel sync calls, extra threads, or
an accelerator. The upside is fewer barriers at equal checks for
concurrent closes, not faster serial extraction. Bound the group by
requests and charged bytes, reuse the existing leases and owner, and
leave later requests and other datasets a turn. High fan-in may make
that owner the bottleneck; distribute independent work by existing Pool
authority rather than adding a second publisher. No OpenZFS or Ceph
advantage is established until matched tests include the same close
errors, explicit sync, recovery, and deferred work.

[ReadyFileClose.v](../../proofs/local-root/ReadyFileClose.v) checks the
routes out of the seal and which overlays and claims may retire. It
assumes the Pool classifies failures correctly and supplies exact seal
evidence; it does not prove transport or forced-commit ordering.
Before enabling the path, test ready distinct closes and a serial control,
a clean refusal that leaves another close able to succeed, and a member
write, barrier, or strict-readback failure that refuses retry. Use a synced
guard and reopen after owner loss; also check exact files after successful
file and directory sync. Measure saved barriers and tail latency without
adding a gather delay or moving `fsync` obligations into close.

#### Pool outcome trial

The private prototype `tidefs/tidefs@52b91eb81` used the existing Pool
seal on Linux with two disposable file-backed members. It declined a
group that needed more receipt generations without advancing either
member's append position. An independent write then succeeded. A healthy
group returned exact parent receipts in the original order; presenting
the occupied keys again declined without another append.

A member append that returned `ENOSPC`, a member `fdatasync` that
returned `EIO` after append, and an injected readback error each required
reopen and refused an inline retry. The previously selected root and
synced guard bytes remained exact after reopen. These tests exercised the
Pool result, not mounted close replies, filesystem commit ordering, or
power-loss recovery. Keep the prototype private until the mounted path
uses the result and passes those applicable checks.

Pool trial log SHA-256:
`75e12ea4ac9932072d19235e913d0520c3043aa4c97594056ee5ae37e668ba3f`.

#### Ordered close trial

In the private Linux trial `tidefs/tidefs@18999cdb6`, each close used its
seal only while the selected root, dirty image, and mirrored record
locations still matched. Sealing alone left both write buffers and
reservations in place. Without a checkpoint, the first close released
only its own reservation. When the first close forced a checkpoint that
drained the second file, the second close inspected live state instead
of using its old seal. It made no additional append. Both files and
the previously synced guard matched after reopen.

This trial did not send FUSE requests or cut power.

Ordered close trial log SHA-256:
`3d5ca28d6092cb31360a38c85fc858a808e2917af86d01c3205dcc13c5a7e66c`.

#### Mounted ready-prefix trial

An installed private build (`tidefs/tidefs@feef8a974`) served 16 queued
Linux FUSE `FLUSH` requests on two disposable file-backed members. In
three runs per mode, the same binary issued 32 member sync calls with
grouping off and two with grouping on. All 16 closes succeeded in both
modes. After explicit file and directory `fsync`, all names and bytes
matched on two passes after killing the daemon and remounting. The
fixture queued the requests before releasing the daemon; the dispatcher
did not wait to fill the group. This measures a ready wave, not serial
extraction or a result against another filesystem.

A separate run injected one `EIO` into the second member's `fdatasync`
after append. All 16 closes returned `EIO`; the fenced owner refused a
new file, and the previously synced guard matched after remount. This
first prototype computed the engine results before running the adapter's
per-close completion.

Fault/recovery log SHA-256:
`3a293b45dc3eca39b164cbcaba5886b88321fd06c5f0fc7752c0ded30b2c385d`.
Matched barrier-count log SHA-256:
`d38509a4032a772285ae267401b60a082ade3888e7db35fdee851cb4e0715ec5`.

#### Mounted checkpoint between replies

The next private build (`tidefs/tidefs@02611c033`) passed single-use seals
into the ordinary adapter loop. The loop rechecked the handle and file
state, finished the adapter work, and sent each reply before finishing
the next close. The mounted fixture matched the reply trace with each
`close(2)` result by inode.

A test hook forced a checkpoint in the second close. With no fault, all
16 closes succeeded. With an injected canonical-root sync error, the
first close returned success before the checkpoint began; the second
and all 14 later closes returned `EIO`. The mount then refused a new
file. After killing the daemon and remounting, the previously synced
guard matched twice. The fixture did not require the unsynced files to
survive or disappear. The earlier real member `fdatasync` failure still
returned `EIO` for all 16 closes.

With the checkpoint hook unset, three matched waves per mode still
issued 32 member sync calls with grouping off and two with it on. This
trial did not test lost replies or physical power loss.

Ordered checkpoint/fault log SHA-256:
`48d75a6bf73ac3ea70dd9c0315733a56fb069d97a42481d6dd9e0a0d8196731a`.
Ordered barrier-count log SHA-256:
`0d8464fa655ecf7821bed4db013d553ad5ea9afaf7bf3b77da40ba6bab2c69a4`.

#### Unpaused workloads

Keep grouping off by default. The private build `tidefs/tidefs@02611c033`
showed a repeatable gain for concurrent small-file creation, but not a
consistent gain for mixed traffic. The same binary ran both modes on a
Linux FUSE mirror with two disposable file-backed members. Clients
started together, but the daemon ran without pauses, artificial queues,
or the checkpoint fault hook. Five alternating pairs measured timing
without the syscall counter. Two additional pairs per workload counted
successful member `fsync` and `fdatasync` calls.

| Workload | Paired elapsed change with grouping on | Member sync calls per run, off → on |
| --- | --- | --- |
| One client, 128 × 4 KiB create/write/close | 1.7% faster to 3.7% slower; no groups formed | 256 → 256 |
| 12 writers, 288 × 4 KiB create/write/close | 16.7–27.5% faster in all five pairs | 576 → 366–482 |
| Same writers with reads and renames, plus two clients issuing file and directory `fsync` | 15.9% faster to 3.6% slower | 2,752–2,839 → 2,737–2,834; the paired changes disagree |

In mixed traffic, directory-sync p95 was higher in four of five timing
pairs. Each run had only 16 directory-sync samples, so this is a reason
to investigate, not an estimate of a production tail. All 42 runs
matched the expected names and bytes twice after explicit file and
directory sync, daemon kill, and remount. These are local results, not
comparisons against another filesystem or tests of physical power loss.

Do not add a gather delay or choose grouping from client count alone.
The serial path has nothing to combine, and mixed traffic can have
ready closes without saving total barriers.

Unpaused run log SHA-256:
`adcaad648a008f50b85204c72721c5151f546e0f5ed08150717e92ef94f98eba`.

#### Barrier attribution and bypass decision

In three unpaused mixed count runs per mode, the instrumented build
`tidefs/tidefs@43e190360` attributed 432–450 member sync calls to closes
with grouping off, and 286–364 to closes and shared seals combined
with grouping on. Checkpoints drove 74–79% of member sync calls across
those runs, mostly under file sync and rename. No counted sync call
was in a checkpoint triggered by a close. Even though the close path
saved calls, the total still varied in both directions across pairs.

A proposed bypass checked the existing commit trigger before doing
group preparation. It never triggered in the instrumented writer or
mixed runs, so timing differences cannot be attributed to it. Do not
ship the bypass or enable grouping by default. Keep the candidate for
ready-close-heavy workloads; revisit it only with a workload that can
show a mixed-traffic gain without worsening directory-sync tails.
For this mixed workload, checkpoint work is the larger opportunity.
All 36 measured runs matched the expected names and bytes twice after
explicit sync, daemon kill, and remount.

Attribution run log SHA-256:
`51c0bb3a02503feb8ebdac46fd40d22c75c3be22994de3f7a7bdd9d500c13c6e`.

### Preserve the close failure boundary before moving the seal

The [stock held-close control](../../validation/mounted-close-member-write-failure/README.md#an-ordinary-close-blocks-the-mount-dispatcher)
found both an unrelated `READ` and a `WRITE` queued in the kernel while
`FLUSH` waited at the member barrier. The same owner received both only
after release. A separate Pool wrote and synced during the hold. A
candidate must free the receive loop before waiting, as well as avoiding
the engine and Pool owner locks across that wait. Cross-Pool progress
alone is not evidence that the carrier shares workers or that one mount
can use two lanes.

The [hosted close trial](../../validation/mounted-close-member-write-failure/README.md#park-the-close-while-a-shared-write-worker-crosses-its-barrier)
let an unrelated read finish on the same mount while the WRITE worker
held the exact member barrier. An injected barrier failure still reached
`close` as `EIO`. The append reservation rejected an unrelated write.
The [queued successor trial](../../validation/mounted-close-member-write-failure/README.md#queue-one-disjoint-write-behind-the-parked-close)
retained one disjoint write without changing the live inode or append
stream. It ran normal admission only after close success. The
[plain preparation trial](../../validation/mounted-close-member-write-failure/README.md#prepare-the-successor-on-the-shared-write-service)
computed one successor checksum during the hold and reused it for the
same bytes. Two Pool owners also shared the service's worker limit. The
trial still pays for a copy and an owner-side comparison. The
[follow-up controls](../../validation/mounted-close-member-write-failure/README.md#serial-archive-and-incorrect-checksum-controls)
kept the same flush count and did not speed up serial extraction. The
owner also persisted an injected wrong extent checksum. Mounted content
scrub did not detect it. Do not extend that result path. The next write
slice needs Pool-owned successor admission and an explicit seal boundary,
with the owner deciding which bytes and checksums reach recovery.

On the SSD archive, 2,495 member sync calls came from sealing content
and its manifest inside `FLUSH`. The explicit sync phase issued five.
Ready-close grouping cannot remove the serial wait on this workload.
[See the stock archive trace](../../validation/source-tree-slice/ssd-archive-comparison.md#attribute-the-stock-close-barrier).
A [member-shaped replay](../../validation/source-tree-slice/ssd-archive-comparison.md#a-synchronous-positioned-write-did-not-remove-the-flush)
found that substituting `RWF_DSYNC` for write plus `fdatasync` left about
one guest flush per request and no material latency gain on the same
ext4 file-backed carrier. The [mounted loop control](../../validation/source-tree-slice/ssd-archive-comparison.md#a-direct-io-loop-member-retained-the-close-flushes)
also kept the same median flush count despite writing fewer sectors.
Neither change addresses the serial per-close durability wait.

[A dedicated virtual block member](../../validation/source-tree-slice/linux-7.3.8-close-profile.md#a-raw-member-shortens-the-wait-but-still-flushes)
roughly halved time in the member sync calls in three archive pairs, but
kept about 4,100 guest flushes per extraction. All six runs recovered
exact bytes after explicit sync and owner loss. Keep the raw member as a
comparison for carrier cost, not a way to remove the close barrier.

The [8,192-file trace](../../validation/source-tree-slice/linux-7.0-full-owner-cut-comparison.md#measure-member-waits-inside-close)
measured 27.51 s in member syncs inside ordinary close. Keeping those same
serial waits at their observed durations would exceed the 1.82 s OpenZFS
result through explicit file and directory syncs, even if all other work
were free. Two full untraced TideFS runs issued 94,281 guest-carrier flushes
each, but overlapping block counters do not measure serialized close time.
The two full trace attempts did not establish that time. A candidate that
removes one of the observed waits must still return the same close error,
preserve acknowledged file and directory syncs, and pass the same loss
tests. CPU and copying work can proceed separately without changing that
boundary. The [positioned I/O repeat](../../validation/source-tree-slice/linux-7.0-full-owner-cut-comparison.md#separate-positioned-io-from-the-close-barrier)
joined 0.15 s of positioned reads, 2.80 s of positioned writes, and
16.65 s of sync calls inside the close callbacks. Removing a positioned
read is not a substitute for reducing the serial durability wait.

The [mounted close controls](../../validation/mounted-close-member-write-failure/README.md)
persisted both a complete append and a torn prefix, then killed the
owner before it could finish `FLUSH`. Neither cut exposed the new file
through recovery. A fresh writer could replace and sync the same file.
Failing the actual member barrier produced a different result: close
reported `EIO` and the owner fenced following work. A recovered old
root does not make these two failure policies interchangeable.

A candidate must carry the exact leaf/manifest dependencies to one
Pool-selected root, without presenting them as durable receipts before
its barrier. The close reply must still report immediate write, space
and verification errors. If the design moves the storage barrier past
close, it changes which operation can report a failed barrier. Keep the
current default unless the changed contract has its own acceptance and
real consumer tests. Do not elide the barrier in the existing receipt
path; its checked result is used as durability evidence by other paths.
Compare a separately selected close policy against the stock cut
controls, then measure through file and directory sync and cold reopen.

The detached arena gives the Pool a way to discard a provisional
placement without changing the selected file. In three mounted trials,
an interrupted write returned `EINTR` after the worker completed, yet
its bytes stayed out of the selected root. The Pool reused the same
slot with a new allocation birth. A fresh owner recovered the new
bytes after `fsync` and owner loss. Timeout and owner-loss controls
still refused takeover while a worker held custody
(tidefs/tidefs@c143a265). This is an ownership and recovery check for
one experimental arena. It does not show that the extra transfer or
its barrier belongs in the archive fast path.

The retained-close trial kept already-admitted data and its Pool space
claim in the owner across both FUSE `FLUSH` and `RELEASE`. It issued no
durable receipt at close. In the focused Linux tests, a live reader saw
the dirty bytes after close. Killing the owner before sync recovered the
empty predecessor. Killing it after file and directory sync recovered
the exact new bytes. The injected member barrier failure moved from
ordinary `close` to explicit `fsync`; the failed sync fenced subsequent
syncs. Changing only `FLUSH` was insufficient because last-handle
`RELEASE` could still issue the barrier after close had returned.

In three alternating archive pairs on the same binary and SSD-backed
carrier, median time through file and directory sync fell from 10.450 s
to 7.062 s and median guest flushes fell from 2,514 to 134. All six
recovered the exact archive after an owner kill. These results compare
different close contracts. Keep the trial off `master` and do not infer
physical power-loss behavior or OpenZFS or Ceph parity
(tidefs/tidefs@d2d0d62a).

Clean writable export drained a retained file without a prior file
sync. An injected member barrier failure during FUSE teardown made
both the CLI and the owner fail export, leaving the labels `ACTIVE`.
Read-only import recovered the previously synced file and guard. A
subsequent writable owner verified the prior bytes and exported cleanly.
Both cases passed twice (tidefs/tidefs@65a9fb217).

A clean guard's `fsync` did not touch the retained file. Syncing a
separate dirty file drained the group and persisted both files. A
barrier failure on the retained file instead made the peer's `fsync`
return `EIO` and fenced later syncs on both files. Recovery returned
the two empty predecessors and the synced guard. Each case passed
twice (tidefs/tidefs@4297c20f).

On the mounted singleton, 2,048 retained 4 KiB files filled the
per-filesystem permit limit. A cut at the limit recovered the empty
predecessors. The next write drained the old group before accepting
its bytes. A cut after that write recovered the prior group alone;
clean export also persisted the new write. A barrier failure during
the drain returned `EIO` to the new writer without accepting its bytes.
Recovery then found the previously synced empty files and guard. Each
case passed twice (tidefs/tidefs@e0bd46741).

Snapshot creation drained a retained file before selecting the
snapshot. After owner loss, the live filesystem and `snapshot extract`
returned the exact target and guard. A barrier failure during that
drain failed creation; the CLI refused direct-device fallback on retry.
Recovery found the empty predecessor and synced guard, with no snapshot.
Both cases passed twice. The test did not inject a failure during the
later snapshot publication (tidefs/tidefs@5a16a5f27).

Keep the opt-in trial off `master`. Before proposing a supported
option, specify who observes a failed group after the original handle
closes. Test background and other administrative errors, byte and
physical capacity limits, cross-dataset credit, and mixed namespace
operations.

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
   transaction or overwrite a live record. The first protected singleton
   may [retire a whole frozen head in the completion root](recovered-ingest-drain.md#retire-the-frozen-head-in-the-completion-root);
   the same selection does not authorize physical reuse.

### Can one wait protect the last overwrite?

**Trial for a raw singleton, not a change to the acknowledgement rule.**
At `47f11c544` the [mounted owner](../../crates/tidefs-local-filesystem/src/lib.rs)
routes `flush_mounted_volume` through [Pool Runtime](../../crates/tidefs-pool-runtime/src/lib.rs)
to checkpoint publication. Even the shortest mean sync in the [serial
comparison](../../validation/standalone-zvol-read/README.md#repeat-with-two-barriers)
exceeded the longest mean zvol write plus sync. There is no second ready
writer to batch. Test a different unit of publication: one complete inline
record acts as its own log boundary. Do not remove a wait from an ordinary
checkpoint or publish a pointer alongside data it needs to be durable first.

Use the [canonical pair](../../crates/tidefs-canonical-frame/src/intent_wire.rs)
as the control. `Pair::publish` stores two full images, stabilizes once
and reads both back exactly. `scan` can stage one intact image after a cut.
That codec admits a single volume in the window. It does not encode file
dependencies or authorize a shared-owner reply. The Pool must bind the full
transaction above, including the dataset incarnation, base and position.
Admit only an overwrite whose retrieval metadata and ordered dependencies
are inline or already protected. Otherwise use the ordered path. Fence on
uncertain completion. Never issue different bytes for the same binding.

**The last slot is special.** A verified later record or an independent
durable lower bound can prove a position is required. Neither is guaranteed
for the last acknowledgement. Suppose a crash left two incomplete images
and no evidence of a required append. Now suppose both copies of a successful
append silently lost their checksums. If the scanner sees the same empty
slot in both cases, no deterministic rule can both open the former at its
predecessor and prevent silent rollback in the latter.

For each loss the dataset promises to handle, include shared dependencies
and the storage behind both offsets. To **serve**, an entire exact record
must survive. To **detect loss and refuse**, an independent surviving fact
that the position is required suffices. Two offsets on one disk do not
survive loss of that disk. If any admitted fault can hide both records and
the obligation, reject this design for that layout before accepting work.
An extra checksum in the same failure domain does not help. An unknown
roster or failure model is not a reason to narrow the dataset's promise.

| Cold observation for this binding | Pool decision |
| --- | --- |
| No current image in two successful reads | End only if the position is optional and the rest of the scan proves no gap. Otherwise refuse. |
| One exact image, other absent or a localized media error | Stage once, even if the reply was lost. Finish validation before any repair. Preserve the source until protection is restored and verified. |
| Two identical exact images | Stage once. Check coverage against the selected checkpoint before replay. |
| Conflicting current images, invalid binding, ordinary I/O error or media error without an exact mate | Refuse. Do not treat an error as absence. |

[IntentWindow.Tail.boundary_exact](../../proofs/local-root/IntentWindow.v)
proves the visibility condition necessary and sufficient for this decision
under silent erasures of otherwise exact copies. `stage_exact` and
`finish_exact` check the local choices. They assume correct classification
and a trustworthy required-position bit. They do not prove the codec,
hardware fault bounds, prefix discovery or authority after a second cut.

**Price the control before copying it.** For a 4 KiB update the pair writes
16 KiB. [The live append](../../crates/tidefs-local-member/src/volume_intent.rs)
also confirms all prior pairs. Filling 24 slots from empty reads back
`16 KiB × (1 + … + 24)` or 200 KiB per update on average, before folding.
Scanning both banks reads 768 KiB. These are requested bytes, not measured
device traffic. Bound active windows by Pool memory, device service and
restart budgets, not by the number of datasets. Keep the existing publisher
if the trial cannot fund those checks and still win through drain and replay.
Do not extend this local rule to a mirror or a remote quorum.

#### One wait needs untorn whole images

The [offline inline trial](foreground-storage-redesign.md#gate-an-inline-intent-window-on-exact-cold-authority)
preinitializes both slots with authenticated empty records. That avoids
reading arbitrary zeros as absence, but a power cut can still tear both
replacements before either becomes a complete record. The same two
invalid records could be the result of losing both copies of a write
that already succeeded. Returning the predecessor in the first case
without distinguishing evidence would also return it in the second.
Even one torn copy beside an authenticated empty is ambiguous if the
member can restore that same slot's old bytes after acknowledgement.
Rejecting an empty from a different epoch does not detect this case.

A stronger member contract need not atomically update both copies
as a group. It must keep **each complete image** either the exact empty
or the exact bound overwrite through an interruption. At least one
complete record then supplies the successor; two exact current empties
end an optional, gap-free suffix. After the wait and both exact
readbacks, losing copies must not restore authentic empties at that
same binding. One surviving record supplies the successor; loss of
both must refuse. An unresolved I/O error still refuses. Whole-image
atomicity alone does not provide non-rollback or truthful durability.
The current 4 KiB control uses an 8 KiB image per copy; preserving just
an untorn header or a 4 KiB payload sector is not the required contract.

[AtomicInlineCut.v](../../proofs/local-root/AtomicInlineCut.v) checks
one already bound position under those assumptions. Rocq 9.3.0 and
`rocqchk` checked eight closed obligations. Both changes that treated
a pair with a tear as empty failed the intended proof. Check list:
`538aa30ce66121dc861ba5c99f2243e8ce392f54b09e86a0ed818d986e8ab5d2`.
This is not a native writer, replay-chain proof or device result.

Do not start a new layout on that assumption. First demonstrate whole
replacement, truthful stabilization and no restore-on-loss for the
exact admitted member stack, with destructive cuts only on approved
scratch media. Then test the complete 4 KiB native write with a
retained view, a lost reply, repeated wrap and a second cut in fold or
recovery. Cold native block and ublk must agree. Price both images,
arming and the worst-case fold against the reference at steady state;
refuse the design if either throughput or p95 misses parity. The
ordinary owner keeps both waits in the meantime.

### Fold selected native block overwrites as one volume graph update

**Candidate, not yet implemented.** The matched Linux ordinary-block
comparison in the [backlog](../PRODUCT_BACKLOG.md#m3m7-native-block-versus-openzfs-on-the-same-linux-kernel)
failed at 3.20 versus 5.61 MiB/s and 1.205 versus 0.891 ms p95. Changing
QEMU's backing cache and reversing run order did not remove the gap.
Across the diagnostic windows, 12,288 acknowledged overwrites caused
605,088 lower sectors written and 24,609 flushes. Native already
persists before completing `pwrite`; it cannot recover the needed
seconds by making `fdatasync` a cheaper no-op.

**Screen the two durable member waits before changing the graph.** On
`b347e143b` the matched zvol run left 0.996 ms mean per operation and
1.149 ms p95 for the entire write and sync. A private native module timed
both `Member::sync` calls and binned their sum for each of the 12,288
successful overwrites. It used the stock 7.3.8 kernel and 64 MiB
forced-reuse fixture, not the 128 MiB comparison fixture. The two waits
averaged 1.379 and 1.358 ms; their nearest-rank p95 fell in the
[1.450, 1.500) ms bin in both runs. Two stock controls bracketed the
instrumented runs. All four passed the cut and complete cold native and
ublk readback. This is a fixed-wait design screen, not a component bound
on different I/O or another parity run. Diagnostic SHA-256:
`f7b17c7fe26df2931d6c9f6ef5441b401434601dcb8ee2b0d8d875f72e49514b`.

A smaller mandatory transaction cannot pass if it retains those wait
costs, even at zero graph, readback and fold cost. Do not start a
compact-graph-only runtime change. First show a cheaper **durable**
prepare and selection pair on the intended backing, including exact
readback, or a protocol whose different physical publication proves the
same independently selected recovery obligation. The existing scoped
I/O probe does not qualify the emulated backing. Do not shorten a wait
by assuming a ready second operation at depth one, acknowledging a
prepared witness as selected, or retiring evidence needed after a second
cut. Then charge graph, caller completion and repeated folds in the same
paired trial before deciding whether to adopt the candidate below.

Switching the QA backing to file-backed `scsi-hd` is not evidence of
cheaper scoped durability. In upstream QEMU 8.2.2, the
[emulated SCSI class](https://github.com/qemu/qemu/blob/v8.2.2/hw/scsi/scsi-disk.c#L2907-L2925)
submits plain data writes, then [handles write FUA by issuing a backing
flush](https://github.com/qemu/qemu/blob/v8.2.2/hw/scsi/scsi-disk.c#L273-L327)
before reporting success. This is a source review, not a local SCSI
trace, a physical persistence result or a performance bound. A device
reporting FUA is not sufficient. To screen the two-stage alternative,
use an approved disposable raw namespace with end-to-end scoped
persistence and observed device completions. Test power removal after
acknowledgement and during recovery. The file-backed ext4 power-cut
fixture cannot establish that the raw namespace primitive is cheaper.

Keep the current raw-member custody, two-phase receipt choice, and
independently selected mandatory boundary. Change what is prepared. An
eligible aligned 4 KiB overwrite of allocated bytes on a raw singleton
would append only the exact block, a volume-typed range entry, and the
next authenticated intent head. Bind the entry to the volume UUID,
covered base, span birth, ordinal, and exact predecessor. Each complete
append still prepares and verifies its frames and witness before normal
selection, and acknowledges only after both normals persist and verify.
Do not treat a complete data record, an unwritten slot, or a cache hit as
selection. Failed I/O after effects fences the owner. Successful plain
writes stay durable; FUA and FLUSH do not acquire a new meaning.

Admit at most 32 entries behind one covered root and only one selected
prefix under the existing Pool owner. Price records, placement, memory,
rollover and the **largest possible** covering checkpoint and cleanup
before adding an entry; refuse cleanly if the reserve cannot be held.
Reads use the newest applicable entry; recovery verifies every selected
entry, even an overwritten one. Fold using the ordinary immutable volume
map and allocator. Under exclusive custody select a volume root that
binds the exact complete coverage, then retire only that bound. The
old root plus valid prefix and the exact folded root plus still-held
prefix must expose identical bytes. Reuse starts only after exact
retirement and the existing retained-view checks. A different or
unreadable prefix is not an older clean view. No new worker or allocator
is needed. Count memory for the installed index and outstanding work, not
just the 128 KiB maximum logical prefix data.

Use the existing raw intent selection rules, but do not reinterpret a
filesystem entry or assume every consumer refuses a new volume entry.
Before new writes are enabled, require typed admission across mounted,
native, offline and administrative entrypoints. An unsupported reader
must refuse before selecting any root; a previously unused value in an
otherwise accepted selector is not a guard. Before changing the layout,
show that this refusal is enforceable without incrementing any format
version or keeping two TideFS development decoders. Otherwise stop this
candidate. Use fresh disposable media and follow the
[unreleased authority policy](../UNRELEASED_AUTHORITY_POLICY.md): change
all active producers, consumers and fixtures together. No conversion or
native-only recovery decoder is authorized.
An exact-root request must not confuse a covered base with the effective
view. Resize, snapshot, clone, destroy, and custody transfer need an
exact fold first or a pre-mutation refusal. A read-only reopen is not a
writer and must not require repairing or folding the member.

Reject the candidate unless a full installed singleton run can:

- Write and sync through native block, cross repeated prefix exhaustion
  and physical reuse, and reopen through **both** native and ublk after
  loss with the entire volume exact. Check disjoint and overlapping blocks,
  holes, and an unchanged retained snapshot. Kill before selection,
  after acknowledgment, during the fold, and during cold recovery.
- Refuse a damaged older selected frame even after a later overwrite,
  a missing selected tail, a wrong dataset/span/base, and insufficient
  fold credit. A prepared-but-unselected append must not replace the
  predecessor. Check held I/O failure and no mutation by read-only or
  unsupported readers. Do not copy the failed shared-owner inline shortcut.
- Meet the same matched OpenZFS gate on fresh equal-sized media with
  the same durability calls: target at least reference throughput and
  no worse p95, allowing only measured run-to-run noise capped at 5%
  under the [performance policy](../TEST_SIGNAL_POLICY.md#performance-acceptance).
  Report total work through verified fold and drain too; a faster first
  window or special cache setting is not a result. Test wider working
  sets and pressure before extending scope.

[`OrdinaryVolumePrefix.v`](../../proofs/local-root/OrdinaryVolumePrefix.v)
models the visibility and credit properties after exact media admission.
[`OrdinaryIntentBound.v`](../../proofs/local-root/OrdinaryIntentBound.v)
models the independently selected obligation. Neither proves decoder
correspondence, device ordering, upper Linux completion, or performance.

### Fold at most two acknowledged mounted overwrites together

The rolling singleton experiment uses one barrier but still writes two
8 KiB copies and a full prepared root and dependencies on each 4 KiB
FLUSH. Its mounted paired trials reached about 54% of OpenZFS throughput
in both profiles. Shortening a read or overlapping selector calls does
not change those recurring bytes. Do not remove either barrier from the
ordinary selector or assume two callers are ready at the same time.

Try using the two banks as the replay authority without issuing an
ordinary append on each reply. A warm owner may use only the exact pending
chain it verified on that same selected member. It cannot grant an
ordinary Pool edit while any reply depends on the chain. Start with one
volume, one complete 4 KiB overwrite of allocated data, no competing
publisher, and a chain of at most two. Admission must hold the full
ordinary selecting work for those edits and the independently funded cold
path before writing either copy. A fixed pair alone cannot make arbitrary
new namespace, topology, or feature operations durable. Settle the chain
before the third edit or an operation that needs ordinary authority.
Only reuse a bank when the exact coverage in the selected root permits it.

The fold must apply the verified writes in order, even to the same block.
It must select a root that covers the complete chain, not install a
second recovery source or treat unselected appends as votes. If the owner
exits after a reply and before any canonical append, read-only import must
read the whole exact volume without modifying the member. Writable import
and a second cut during fold must preserve the same bytes and existing
filesystem guard. Neither selected damage nor an I/O failure may justify
an older acknowledged view or issue new ordinary work on the old owner.
After verification, compare 192 single-client direct writes and `fsync`s
in both mounted profiles with matched OpenZFS. Include all fold, retirement,
and clean-drain work and an unchanged pressured capacity control. Keep the
prototype private unless the whole path meets the gate. Native, offline and
userspace consumers would all need the same cold interpretation before
changing the unreleased format.

The [shared-owner trial](../PRODUCT_BACKLOG.md#shared-inline-batch-rejected)
recovered one acknowledged pair before selection but did not meet the
mounted handoff or throughput gate. Do not split off another paired
format around the same serial fold. Any successor must account for the
body and receipt writes, the required-position witness, and the number of
member barriers through clean close.

### Make one mirrored overwrite durable without a root per sync

**Proposal, not a measured improvement.** The serial [mirror comparison](../../validation/sustained-mirror-zvol/README.md#offline-verified-b9c0b688-phases)
at `b9c0b688` delivered 189.445 writes/s against 392.376 for zvol. At
those rates the elapsed cost per operation was 5.28 versus 2.55 ms. The
gap was 2.73 ms per operation, with p95 at 5.783 versus 2.866 ms. These
are historical targets, not stage timings. Rerun both sides on the same
host. A single client waits for each `fdatasync` before the next write.
It cannot supply a second ready FLUSH to share the cost.

**Trace the control.** At `359ca6cb7` the [guest](../../validation/sustained-mirror-zvol/init)
attaches one named volume on a two-member raw mirror. The [adapter](../../apps/tidefs-block-volume-adapter-daemon/src/storage_backend.rs)
can prepare an unpaired flush outside the owner. For an eligible shared
checkpoint, [Runtime](../../crates/tidefs-pool-runtime/src/lib.rs) supplies
the dependencies and encodes the Pool root with the new member frontiers.
[Pool](../../crates/tidefs-local-object-store/src/pool/mod.rs) verifies
both prepares in `select_shared_checkpoint`. The two member selections
can already overlap. `finish_shared_checkpoint_barrier` can reuse their
durability when both Stores prove coverage. Count actual path choices,
including fallback. Do not assume one redundant final sync per write.

**Do not add another staging batch to the mounted mirror.** The current
Pool enters `begin_prepublication_append_batch` once per authority member.
For the contiguous raw case, each dependency's payload and receipt frame
extend the same Store buffer. The prepare path installs the buffered
prefix and its stop together. This does not coalesce the separate witness
and selector writes. The per-object helper in the
[mounted trace](../../validation/sustained-mirror-zvol/README.md#attribute-the-dependency-append-cost)
is not one positioned member write per dependency.

Use the trace as a rejection screen, not a speedup estimate. Holding the
rest of that run fixed and making the entire measured post-file append
helper free would leave 26.217 s of its 30.520 s volume tail. The
[earlier OpenZFS loop diagnostic](../../validation/sustained-mirror-zvol/README.md#same-guest-loop-device-check)
finished the whole workload through export in 15.421 s. These were not
matched acceptance runs. The calculation does not bound a change that
also removes earlier work or changes overlap. It rules out treating just
this measured saving as sufficient.
[LocalRemoval.meets_budget_only_if_ceiling_covers_gap](../../proofs/local-root/MixedMirrorTail.v)
checks that reasoning for any fixed-other-work interval.

On a small host, keep the existing buffer rather than add another copy
or a worker per dependency. On a wide system, parallelize across
independent queues with funded completion, not across calls that feed
the same two members and must publish in order. A worthwhile successor
must remove work from the prepared graph or the recovery decision, not
just submit the same graph through another interface. Price that change
through fold, export, and cold recovery at equal durability. Keep a
local staging change only if a separate matched test isolates its saving
without extra memory, a longer owner hold, or weaker refusal behavior.

**Change what must be published.** For a bounded overwrite of allocated
bytes, try a self-contained replacement in the dataset log above. Use the
same Pool decision for a volume block and an eligible file range. Keep the
file's required metadata in its record. Start on a fixed, healthy pair
with one owner and one unresolved successor at most. Use the dataset's
required targets, never a mirror chosen by the adapter. Keep the existing
checkpoint for unsupported edits, new extents, explicit final placement
and changes of roster or policy. It must include any selected log prefix.

1. **Prepare on both members.** Bind the exact prior head and covered
   checkpoint, sequence, slot incarnation, logical range, expected version,
   bytes, integrity and placement evidence. Persist and verify each whole
   record. Keep the old head and every uncovered record readable. Never
   assemble one good record from two partial copies.
2. **Select on both members.** Only after both prepares verify, advance
   the protected head on each member to that same successor. Reuse the
   existing two-copy decision rules, not a single sector assumed atomic.
   Require both durable choices, verification and all remaining caller
   barriers before success. A failure after effects fences the publisher.
   Do not issue an alternative checkpoint as though nothing happened.
3. **Fold later.** Serve reads and later edits through the selected overlay.
   Fold a contiguous prefix into one verified checkpoint, preserving its
   sequence and digest. A later suffix must still authenticate against
   that cut. Start by draining through the head before changing the base.
   Hold admission during that transition. Do not recycle a slot until both
   members prove coverage and retirement, including all retained views.

Keep preparation separate from selection. With an inline record alone,
one valid new copy and one old copy do not show that the writer ever
verified both. Treating the first complete copy as a decision would change
the existing rule. Do not claim a one-barrier path or assume that these
two logical stages cost two device flushes.

| Cold observation after resolving each member's own selectors | Required outcome |
| --- | --- |
| Both still select the old head | Keep it. A prepared tail alone is not a decision. |
| Only one selects the successor | Require both exact prepares for the unique direct successor and the exact parent. Finish that decision under exclusive recovery before more writes. |
| Both select it, possibly before the caller saw success | Recover it once. Verify the covered cut from the selected root, not from recycled slots. Replay only the uncovered suffix. |
| Missing member, damaged selected data, conflicting histories or uncertain slot identity | Do not infer the old head from a missing response. Refuse an unproved view. Before enabling this path, demonstrate the existing survivor and replacement guarantees, including a member lost immediately after success. |

[MirrorCheckpointPrepare.v](../../proofs/local-root/MirrorCheckpointPrepare.v)
checks the prepare and split-selection rule for the current checkpoint.
It does not prove a mirrored log. Before implementation, extend that
argument through the record codec, a second cut during completion, fold,
slot wrap, lost reply and survivor recovery. Older readers must reject the
new layout. Do not turn it on for existing media without a verified cutover.

**Reject a short-lived win.** Reserve log space, fold space and retirement
progress independently on each required member. Limit the overlay by both
bytes and record count. On a small host cap the scan at that limit and
throttle before consuming the last fold credit. At high concurrency share
folds across ready work, but charge each dataset for its outstanding
records. A slow member limits the pair. Do not extrapolate to remote
placements without pricing their decision and recovery paths.

Run the unchanged sustained comparison. If it does not wrap the log
several times, also extend both arms to the same longer trace. Report
per-member bytes, verification reads, barrier waits, fold stalls, maximum
uncovered bytes and final debt. Start and end a separate timed interval
at equal debt, including enough folds to pay for its writes. Check the
guest cut without a preparatory drain, then separately time clean export
and cold recovery. Reject a design that misses either performance target,
depends on growing debt or weakens the mirror failures. If the measured
critical path of the required durable stages alone exceeds the reference
budget, revisit the decision format before tuning the adapter again.

#### What must survive the last sync?

**Reject a decision recorded only on the leader.** Keep the same parent,
overwrite and dataset policy. Stop once both members have the verified
prepare but neither has selected it. Now compare a cut immediately after
success. If only A changed, losing A leaves B with the same evidence in
both histories. Rebuilding the new bytes from B would publish a prepare
in the first history. Refusing or keeping the old bytes in the second
would lose the [rebuild guarantee](../../validation/power-cut/README.md#rebuild-from-either-member-after-ublk-acknowledgement).
The caller's reply cannot help a cold reader. Reverse A and B as well.

Pool must check each recovery route the dataset relies on, for both file
sync and volume FLUSH. For one route, remove unavailable members first.
Count independent locations on that route whose contents differ between
the two cuts. Count two fields lost together as one location. To tolerate
up to `f` further **detectable erasures** while distinguishing these cuts,
the count must exceed `f`. Check every forbidden and required pair, not
just a typical write. With correlated failures, check that every allowed
loss leaves at least one difference. Evidence on a remote service only
counts on routes that can still consult and authenticate it.

At `b0e69e679`, [Pool](../../crates/tidefs-local-object-store/src/pool/mod.rs)
seals the receipt witness during `prepare_shared_checkpoint`. After both
prepares verify, [activation](../../crates/tidefs-local-object-store/src/store/raw_receipt_selection.rs)
writes the two normal selectors. For exact bodies and no other difference,
one member's `(old, old, new)` becomes `(new, new, new)`. The witness
already matched. One lost normal leaves a difference. Losing both leaves
none. The [selector reader](../../crates/tidefs-local-object-store/src/store/raw_receipt_wire.rs)
can use the witness when neither normal authenticates. The existing
[activation cut](../../validation/power-cut/README.md#cut-at-the-receipt-decision)
with a verified mate does not establish that a lone witness distinguishes
those histories after arbitrary damage before activation.

[SurvivorDecision.separation_exact](../../proofs/local-root/MirrorCheckpointPrepare.v)
checks the bound in both directions for finite sets of exact images.
Erasing all differences makes the observations identical. Otherwise a
decoder can distinguish the two sets by matching surviving evidence.
This is a test of the format, not a lookup table to build on import.
It does not prove payload recovery, authorize a rebuild, resolve a split
selection or cover stale but authentic sectors. Keep the existing
[witness fault assumptions](../../proofs/local-root/PreparedReceiptWitness.v).

This rules out a single independent append per member if each append
can already reach its final state before the peer verifies. It does not
give a minimum number of system calls. A faster proposal must name what
durably changes on **each** required route after verification and price
that work through [both writers, export and cold access](../../validation/sustained-mirror-zvol/README.md#three-matched-mixed-trials-on-0c2830283).

#### Trial: select an overwrite body in the ordinary raw stream

**Not selected for delivery.** A closely related trial put the bounded
prefix in the current body and retained immutable replacements as
separate Data objects. It worked through live folds and a two-member cut,
but [did not reach sustained OpenZFS parity](../../validation/sustained-mirror-zvol/README.md#compact-selected-overwrite-trial).
The exact-parent variant below was not tested. If revisiting it, first
identify a change to the critical durability path, not just fewer bytes.

For one aligned 4 KiB overwrite of
already allocated bytes on the fixed, direct two-member mirror, replace
per-sync graph materialization, not the Pool decision. The selected
canonical body is either a full checkpoint or one immutable overwrite.
The overwrite binds the exact parent receipt and checkpoint, the volume
and incarnation, expected block identity, logical address, and inline
bytes. It is not a second dataset head or an arena that recovery must
search. An owner that cannot interpret the body must refuse before any
change to media. Keep the existing format generation unchanged; do not
introduce a migration or a compatibility writer.

At `tidefs/tidefs@7bef47d98`, `prepare_shared_checkpoint` writes the
next graph and its canonical receipt, seals a witness on each member
with the prepare, and verifies both prefixes. `PreparedActivation`
already writes both normal selectors in a single subsequent sync for
those prepared receipts. Keep both stages and all existing checks. The
first prototype should replace the graph in that prepared prefix with
one overwrite body and its ordinary receipt. Reuse the normal ordered
selector activation; do not add another selection lane or infer an ack
from a witness or a prepared record. Finish the exact durable selection
before letting a successful FLUSH escape, and fence uncertain results.

The runtime first resolves the Pool decision (`read_canonical_root_for_open`).
Only then follow exact previous receipt births back to a checkpoint. Do
not use latest-by-key reads or accept two damaged copies as one good
record. Load the live overlay in sequence and verify expected block
identity and incarnation. Read-only open does not repair or fold it;
repair of an interrupted choice must replay the same chain after another
cut. The existing member-predecessor route must independently provide
one exact chain after success, and rebuild must copy and validate its
live data and all snapshot dependencies before selecting a replacement.
Separate logical identity from the location that a rebuild verifies or
changes; never reinterpret an obsolete physical offset as a new birth.

The physical obligation is larger than keeping the previous selector:
keep the base and **all** uncovered generations, the matching placement
receipts and all exact read pins through inventory and rebuild. Old
canonical bodies share a key. The current canonical-current lookup alone
does not hold a history for this candidate. Charge the held prefix and
fold/recovery credit on both members before admitting the first append.
The trial can start with one active volume and one held prefix of at most
32 records. At the limit drain through the head before starting another
prefix. Snapshot, range-changing edits, export, roster changes and
unsupported operations must drain through the head before selecting new
metadata. A fold cannot release the old chain until the new selection is
verified on both members and all old custody is terminal. Do not retain
unbounded history to make the cold oracle pass.

Price the full physical prefix before implementing a fast path. A 4 KiB
payload plus the existing 96-byte frame already exceeds one 4 KiB I/O,
before the separate receipt, stop, and witness. The normal selector stage
still writes two slots. The [bare two-write probe](../../validation/sustained-mirror-zvol/README.md#two-ordered-member-writes)
left 0.48–0.80 ms of mean cycle time in noisy paired runs; it measured none
of this extra I/O, verification, dispatch, or recurring folds. Measure an
actual standalone ublk candidate with equal starting and ending debt,
several wraps, the current full publisher as control, and matched zvol.
Reject the path if p95 or throughput still misses, or if it depends on
delaying a required recovery check. This rules out using another short
raw-write fixture as a product comparator.

[`SelectedOverwrite`](../../proofs/local-root/MirrorCheckpointPrepare.v)
refines the selector decision with exact ordered logical replay, a count
bound, snapshot preservation, refusal of a missing selected suffix, and
fold credit and custody. Its logical identities stand for authenticated
bytes; it does not establish exact birth lookup, rebuild retention, codec
compatibility, or disk behavior. Require a pre-selection cut, a split cut
with and without an exact mate, a second cut during completion, and the
[rebuild after acknowledgement](../../validation/power-cut/README.md#rebuild-from-either-member-after-ublk-acknowledgement)
before exposing a candidate.

#### Price the entire serial mirror write

The [stable paired comparison](../../validation/sustained-mirror-zvol/README.md#exact-installed-db0f1a7c-on-stock-linux-70)
on the offline `db0f1a7c` CLI put the throughput threshold at 2,104
writes/s, or about **475 µs per whole write and sync**, and the tail
threshold at **532 µs p95** under that run's measured reference
variation. These are comparison budgets, not fixed SLOs. The current
TideFS median trial took about 2,097 µs per write and sync including the
consumer loop. That workload offers no next operation while this one is
waiting for a reply.

Use the joined per-operation spans from the
[three short traces](../../validation/sustained-mirror-zvol/README.md#where-the-standalone-sync-waited)
to screen proposals. Subtract the named spans on each of the 64 syncs
before calculating the median. These are hypothetical removals from the
recorded **sync**, not from the untraced sustained workload:

| Work left inside consumer sync | Stage trace median (µs) | Side-port trace medians (µs) |
| --- | ---: | ---: |
| Everything but all member `fdatasync` spans, counted once when concurrent | 1,251 | 1,199; 1,148.5 |
| Everything but the entire Pool prepare bracket | 1,056.5 | 1,071.5; 1,029 |
| Everything outside both Pool brackets | 468.5 | 488.5; 482 |

These are not additive or causal estimates: a different publisher can
change the remaining work, and the short traces do not estimate the
sustained p95. For example, the last row's p95 was 523 µs in the stage
trace *before* paying for any member work or the consumer's write. The
screen rejects a proposal that leaves the rest of the serial path intact
and only shortens a flush, compresses the prepared record, or moves
verification into the same client's next request. It does not show that
two ordered member stages are inherently too slow.

For a successor, compare the ordinary publisher with one Pool-owned
bounded run of overwrite records whose admission **and** selection use a
small exact predecessor, instead of making a root-shaped plan for every
4 KiB overwrite. Before the run opens, ordinary Pool admission would
need to reserve placement, space for the complete bounded run, all pins,
a covering fold and its recovery on both members. Each admission must
bind the volume incarnation, current head, changed block and two live
member placements; a stale plan, outstanding conflicting edit or unknown
credit cannot turn into a selected write. The input copy, preparation and
verification triggered by this request still count toward its sync. The
selected chain must still become independently distinguishable on both
member routes **after** joint verified preparation, as above. Do not
let a pre-reservation, prepared record or in-memory plan recover as
selected authority. Keep the existing publisher until an alternative
passes; do not enable a second recovery decoder for just ublk.

Before implementing, give each phase a budget: work before prepare, the
two ordered member stages, publish and reply, and the full cost of folds
through equal ending debt. Authentication of already selected, immutable
dependencies may be reused only where its exact custody and freshness
can be shown; current member read failures and corruption checks cannot
be replaced by a warm in-memory record. The oldest unpaid fold and space
on the more pressured member bound sustained admission; fast-path
measurements that stop before either is reached are not useful. Reject a
candidate whose complete serial path cannot meet both paired metrics or
whose cold singleton, rebuild and second-cut histories disagree with the
ordinary selector. This is a design constraint, not a selected format or
an implementation result.

#### Can the existing two member waits fit?

Reprice the same three `db0f1a7c` short traces, this time keeping only the
`prepare_store_fdatasync` and `activate_store_fdatasync` spans. Count the
union across members within each of the two serial stages, then add the
two stages for each sync. Leave out the first write in each trace to
separate warm operation from startup. The 63 remaining pairs per trace
have these budgets against the separately measured stock-kernel zvol
comparison above:

| Trace | Mean for the two waits (µs) | p95 for the two waits (µs) | Mean budget left for everything else (µs) |
| --- | ---: | ---: | ---: |
| Stage trace | 463.9 | 595 | 11.4 |
| Side port 1 | 541.2 | 703 | −65.8 |
| Side port 2 | 510.2 | 642 | −34.9 |

Use the nearest-rank p95 of the per-call sum, not a sum of percentiles.
Seven, 18 and 16 calls respectively spent more than 532 µs in the two
waits alone. This is diagnostic: the traced runs are short and the device
and host may schedule different I/O differently. It is not a bound on
media or on a candidate's waits. It does reject a *fixed-wait* proposal:
even if all dispatch, map work, verification, selection bookkeeping and
folding were free, keeping these measured waits would miss the p95 target
in every trace. The earlier [bare two-write probe](../../validation/sustained-mirror-zvol/README.md#two-ordered-member-writes)
ran on a noisy backing and cannot establish how much time a real
publisher has left.

Keep the two logical decisions. The next viable comparison would need
**both** a bounded Pool admission path **and** a cheaper durable member
path. Test them together as one complete ordinary standalone ublk
transaction. In the member path, price a scoped durable append and a
scoped durable choice, not a wider device barrier whose cost is presumed
constant. Obtain the durability guarantee from the actual backing; a
synchronous write flag or a reduction in issued calls does not prove
that the backing used a cheaper operation. The choice still follows
verification of both prepares and carries the same independent evidence
on each authorized survivor route. Keep the two selector locations in
independent recovery units, even if submission can be shared. Account for
any other dirty bytes the stage is obliged to cover and reject stale
pre-reservations before issuing. This is a feasibility test, not authority
to change the production format or weaken claims on other backings.

On small systems the slow member's ordered waits, not available worker
count, can consume the whole budget. At scale more independent Pools
can improve throughput, but cannot shorten this client's serial wait
or defer its debt to an unbounded fold queue. Require matching cold
recovery, both survivor slots, the second repair cut and repeated folds
at equal ending debt. If measured stage savings don't leave room for
transport, readback and fold work at both thresholds, keep the current
publisher and revisit the durability mechanism rather than shipping a
compact-body patch on its own.

#### Check scoped durability on the raw backing

Test an aligned direct write with asynchronous durable completion as a
candidate *member primitive*, not an alternative to the joint decision.
On the pinned [upstream Linux v7.0 block path](https://github.com/torvalds/linux/blob/v7.0/block/fops.c#L28-L35),
DIO with data-sync intent can put `REQ_FUA` on each write bio. Do not
infer scope from the syscall: a synchronously returned raw write can
also go through `generic_write_sync` and the block device's `fsync`.
The [v7.0 virtio-blk driver](https://github.com/torvalds/linux/blob/v7.0/drivers/block/virtio_blk.c#L1407-L1416)
can expose a volatile write cache without native FUA. Linux can then
[implement FUA with a post-write flush](https://github.com/torvalds/linux/blob/v7.0/Documentation/block/writeback_cache_control.rst).
The [v7.0 NVMe driver](https://github.com/torvalds/linux/blob/v7.0/drivers/nvme/host/core.c#L925-L935)
can encode FUA in the write itself. Verify what actually issues on the
pinned guest; neither an `RWF_DSYNC` flag nor a shorter syscall trace is
evidence that a separate flush went away.

Use a cold-verified 8 KiB body and a disjoint 4 KiB witness on each
member, followed by two disjoint 4 KiB choice writes. Keep separate
addresses and data patterns. Join and check full completions from both
members after the first stage before submitting any choice. Run the
same shape with explicit `fdatasync` after the body and witness and
after both choices. Join each choice write separately but do not add a
barrier between them. Repeat on virtio-blk as a transport control.
Record top-level completions and block issue/completion flags, and
verify the exact ranges after VM death. Use equal backing and cache
settings within each comparison. Measure time for the joined stages
with tracing off as well; do not treat a change in issued request count
as saved wall time or claim physical persistence from the VM.

The [installed-kernel raw diagnostic](../../validation/raw-mirror-durability/README.md#december-17-2026-the-emulated-stack-does-not-qualify)
found two different reasons not to proceed on this QA backing: virtio-blk
issued extra flushes, while the NVMe emulator dropped FUA on its path to
the backing writes. Do not time the unequal NVMe arms or use exact VM
reopen as a physical durability result. A future backing must preserve
scope through the controller and media, not just at guest submission.

There is no use for this primitive if it cannot avoid separate flushes
on the target backing, or if both stages already exhaust the whole-write
budget. A positive diagnostic only says to price a complete trial.
A real Pool candidate must stage every required range with the same
durability, check exact preparation before selection, keep the current
per-member choice ordering where recovery requires it, and verify
again before acknowledging. It cannot cover other dirty bytes with a
write that names only its own range. Admission must refuse the scoped
path if it cannot prove such coverage; file, loop or unqualified raw
members keep the existing barriers. Require the existing one-survivor,
second-repair-cut, bounded-fold and matched ublk gates before enabling
anything. On cheap devices with no qualified FUA the existing software
path stays necessary. At scale, limit in-flight bytes per Pool and do
not let scoped writes displace repair or fold service indefinitely.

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
