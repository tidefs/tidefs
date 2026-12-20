# Pool writeback and space reuse

This is the implementation design for sustained local writes. It does not
add a storage mode or say that TideFS can sustain load today. The
[product contract](../../README.md#product-contract) and the
[product backlog](../PRODUCT_BACKLOG.md) define the outcomes and their order.

## Native block reuse beside an unchanged filesystem

On the ordinary native writer, the lower-device claim is exclusive. A
publication updates one volume root and the member frontier; it copies
all other catalog rows unchanged. The existing volume-only rollover can
follow all volume and snapshot roots, but cannot interpret filesystem
roots. Keeping every record in a mixed Pool stops a one-block working set
at about 5,900 synced writes on the 64 MiB control.

In a mixed Pool, follow the exact selected receipt ancestry back to the
oldest verifiable root in the suffix with identical non-target authority.
Compare the catalog, properties, all sibling dataset rows, reclaim indexes
and member identity. Stop at a changed sibling or missing ancestor. A
closed sibling view only refers to births present at that suffix boundary,
so keep them. Protect the current and previous target-volume graphs; both
the body and placement receipt of an omitted pair must be younger than the
boundary. A live pin ledger, pending deletion or unsupported Pool authority
still vetoes this projection. No filesystem manifest decoder or new format
is needed. Volume-only catalogs still walk all retained volume views.

The reservation high-water record is different: Pool admission already
verifies the exact current marker. Receipts are bounded by its value, not
by a prior copy of the marker, so superseded copies need not pin old spans.
Stage the inventory and stop outside predecessor data, and reuse removed
addresses only after both span selectors are durable and verified.

The 64 MiB mixed-Pool tests require 12,288 synced writes both in one
attachment and across 24 attachments, and check the same cold views after
QEMU SIGKILL. A second reattachment arm rewrites and syncs the sibling FUSE
file between attachments. Preserve both selector-failure controls and the
volume-only case. This is bounded volume retirement: repeatedly changing
sibling roots can still accumulate protected history. It does not qualify
physical power loss or equal-durability OpenZFS performance.

## Retire the native suffix before a changing sibling takes ownership

A clean unload releases the lower-device claim, but it does not necessarily
retire obsolete births. After FUSE changes its root, the next native owner
can no longer use the preceding attachment's unchanged sibling history.
The 64 MiB mixed control reaches `ENOSPC` after 6,500 acknowledged writes;
keeping the same file or changing it just once hides this failure.

Use the existing explicit `tidefsctl block checkpoint-native` command while
writers are quiescent and the native module still holds the member. For an
ordinary raw singleton, select the existing bounded retirement projection,
not a retaining rollover. If no projection can place both metadata and a
useful successor window, return `ENOSPC` before any store. Reuse starts
only after the existing selector protocol succeeds; an I/O failure during
selection fences the native writer. Do not retry under that attachment.
The command changes neither the selected Pool root nor the acknowledged
volume bytes. It does not interpret filesystem manifests, authorize
retirement across a changed sibling, or run on regular flush or unload.
The replayable native checkpoint retains its existing behavior.

The explicit boundary makes the maintenance cost visible and avoids writes
hidden in unload, which cannot report a failed selector. On small members
the inventory still needs a staging gap outside all predecessor bytes.
The existing bounds on ancestry, rows, read bytes, and allocation remain;
this is not general compaction or a new format. The release gate is 23
checkpoint/handoff cycles with distinct synced 128 KiB FUSE values and
12,288 synced native writes, exact cold recovery of all four views, a
second empty checkpoint that leaves the member unchanged, and fenced cuts
at both selector writes. This is a capacity and recovery gate, not a
performance result. See the [carrier fixture](../../validation/ublk-to-native/README.md).

## Pay for a reclaim window with exact retired bytes

A projected inventory may fit its descriptor but leave a smaller append
window than the selected span's unused tail. While the predecessor is
still selected, do not lend retired addresses to the descriptor or to
copies. Offer bounded whole-frame relocation outside the predecessor and
the proposed new window. This extra search is for real physical retirement:
cap copied frame bytes by both the existing limit and the exact excluded
retired frame bytes. Already absent, still retained, pinned, and merely
queued objects do not fund it. Accept only a successor strictly wider than
the predecessor tail; leave the data and recovery reserves unchanged.

Use the loaded owner-loss destroy fixture in both arm orders. Check actual
synced refill bytes and all retained witnesses. A staged failure must not
select the successor. This does not resolve a mounted write that needs its
payload and signed root selected together.

### Consolidate after a large release, not during unlink

Retirement can leave nearly the entire member free but bisected by a small
live inventory, a guard file, or the new descriptor. Waiting for the
append tail to run out does not help a mounted user who needs to refill or
an operator who needs to see released capacity. After verified retirement,
if only a bounded live set remains and the next append window excludes a
substantial free extent, offer one ordinary inventory relocation while the
owner is idle. Copy only whole verified frames into predecessor-free space;
the new append window stays unwritten until both selectors verify. Pins,
prepared writes, and the reserve keep the same checks. Require the selected
window to grow, not merely an improvement in the free-byte count. No new
format or replay path. This is deliberately not a mechanism for a mostly
live mixed tree: moving a large survivor set would spend both the old and
new footprint and repeat the foreground capacity problem.

### Find the mirror refill limit after child retirement

The [two-member FUSE comparison](../../validation/filesystem-rollback-refill/README.md#both-member-inventories-and-the-refill-boundary)
found nearly identical append credit after unlink and rollback, but a
9 MiB difference in synced parent refill in the longer run. Both members
had already dropped every exact record of the discarded file. Treat this
as a limit in the remaining writes, not as evidence to drain more of that
file or to count all non-live bytes as writable.

The [reverse-order repeat and trace](../../validation/filesystem-rollback-refill/README.md#reverse-order-and-append-window-trace)
reproduced the 9 MiB difference on stock, but the diagnostic build refilled
101 MiB in every arm. None of the traced arms selected an inventory
checkpoint during refill. Both members stayed in serial epoch 0, and the
next full-size data grant did not fit. The longer unlink refill remains
unexplained. Do not select a relocation or reserve change on this evidence.

An [export-only probe of stock](../../validation/filesystem-rollback-refill/README.md#exported-stock-windows-at-the-101-mib-boundary)
also saw 101 MiB in all three arms and two extra unlink runs, with
matching serial end states on both members. Live-owner instrumentation
is not necessary to observe the 101 MiB result. Do not run more copies
of the same timed fixture to choose a planner change. Reopen this
comparison when a stock 110 MiB outcome can preserve both exported
members, or when a concrete source-level difference suggests a matched
experiment. Inspect the selected range, replayed cursor, and retained
inventory in the longer arm before attributing the difference to either
window selection or less append consumption.

If the trace identifies a window stranded on both members, compare the
existing exclusive-reopen planner with one bounded, whole-frame relocation
before refill. Require exact disjoint staging on both selected predecessors,
preservation of the data and recovery reserves, and verified selections on
both members before admitting the larger data grant. If a valid staging
range does not exist on either member, leave the old windows selected.
A cut between member selections must preserve strict reads and let a new
owner settle the existing transition. Do not copy a large retained graph
or relocate in every small retirement turn. Measure copied bytes and
foreground sync p95 as well as synced refill. If the limiting refusal instead
comes from the live claims or new obligations, a wider-window fixture alone
will not qualify that change.

### Sync the accepted conversion of a file reservation

After FUSE accepts an overwrite of an unwritten reservation, the owner
stages the file data before the selecting checkpoint. Independent volume
writes cannot spend the selected file grant, but the file's next checkpoint
still has to pay for the dependencies of the new root and reclaim queue.
The small fixture ran out of that selecting space even though the last
ublk flush succeeded.

On an eligible singleton, a small selecting checkpoint that reduces the
unwritten grant may try an inventory carry when its bounded quote exceeds
the current window. Price the selecting work and preserve the predecessor's
conversion workspace, keeping the greater of those charges in addition to
all held claims and the old framed grant. Use verified named retirement or
retain the inventory; neither can select a speculative file root. Reprice
placement and root growth on the actual resulting frontier before staging
the selecting batch. An uncertain carry stops publication. The argument
about the two capacity bounds is in `CoupledFilesystemFallback.v`; real
Linux process-loss tests, not the proof, check the selection and FUSE data.

This path cannot create a large second workspace where live data already
occupy the member. For the 12 MiB case, either stage the conversion in
recoverable space the selected grant can already fund or join that staging
with selection. An earlier cut must recover the full old promise, not
just its zero bytes. Keep the sustained mixed refill and equal-durability
OpenZFS gates separate.

## The mounted singleton refill is not bound by ancestry count

The pinned 256 MiB first-fill loss coincides with the authenticated intent
cutover, but the newer full-root publications did not exhaust the ancestry
scan. In the traced failing runs the largest root and receipt histories
scanned were 286 in Strict and 282 in Writeback, below the common 1,024
limit. Do not extend the standalone birth-driven trigger to this path as a
refill fix. Preserve authenticated selection, the recovery reserve, and
current file, volume, snapshot, and read-pin protection. A replacement
must restore first fill and sustain refill on both mounted profiles with
an active named sibling and exact cold recovery.

## Fund a native write before rollover

The ordinary native writer may build a new span when the current append
window cannot hold a prepared block edit. Pass that edit's exact framing
and record count to the existing span planner. Check both the retaining
and retiring plans before staging; a retaining copy of too many rows is
not a place to write this edit. `ENOSPC` before any I/O leaves the old
span selected. The successful rollover changes the span, not the selected
volume graph or its receipt-generation frontier. Retry the same edit
under the same owner, and keep the existing barriers and fencing. Do not
change idle or explicit maintenance rollover to serve this write request.

## Ordinary volume checkpoint prepare

A healthy direct singleton can append new immutable Data objects, their
ordinary receipts, the canonical Pool root, and its still-unselected
receipt as one positioned prefix. Pool places the dependency bytes under
ordinary Data credit and reserves space for the root separately. The bound
uses framed bytes, including ordinary receipts. A larger batch, pending
selector repair, span seal, generation extension, configured watermark or
other carrier takes the unchanged serial path before writing.

The canonical root's recorded frontier is its own first physical birth:
exactly two records per newly written dependency precede it. Existing exact
objects contribute no births. The member closes the stop header, syncs and
reads the contiguous installed prefix from the member; Pool verifies every
requested object and placement receipt, then selects the exact root receipt
and its parent. Both selector barriers and the final Runtime acknowledgement
barrier are unchanged. Any error after staging begins fences the owner; it
neither appends rollback records nor guesses a new selected root.

`SingletonPreparePrefix.v` checks ordered birth coverage and the admission
conditions for selection. It does not prove atomic writes, platform flush
semantics or that a frame checksum alone authenticates Pool authority.

## Decision

Use one commit and recovery authority per imported Pool. Keep filesystem and
volume semantics in their dataset engines. `tidefs-pool-runtime` owns write
admission, the ordered commit frontier, and the lifetime of every root the Pool
can expose. `tidefs-local-object-store::Pool` owns physical placement, receipt
publication, the member allocator, and the durable proof that space is safe to
reuse. FUSE and ublk translate requests and report completion; they do not
budget Pool writes or select a recovery root. Clustered ownership can constrain
this path with a fencing epoch and the required replica acknowledgements. A
local Pool never waits for a peer.

Joining two dataset engines behind one owner mutex is not a shared transaction
protocol. Likewise, a local-member fixture proving bounded reuse does not make
space reusable on `pool import` or an ordinary named `block attach`. The ordinary
member opens through `LocalObjectStore::open_block_device_file`. Its append log
has one writable tail. Its selected inventory can replace replay of an old
prefix, but it does not yet publish reusable ranges. Pool-bound members refuse
the in-place rewrite. Implement reuse under the existing Pool boundary, not
by adding a backend choice to each adapter. Reuse checked local-member mechanisms only where their storage and
recovery contracts match, not its separate catalog or CLI path.

The useful principles are [OpenZFS transaction-group dirty-data throttling][zfs]
and [Ceph BlueStore's distinction between overwrite, allocation, and checksum
units][bluestore]. [Ceph's separation of client and recovery service][mclock]
is relevant for background work. TideFS keeps its own recovery set and
acknowledgement rules. The [transaction writeback handoff](transaction-writeback.md)
spells out the Pool buffer, reserved per-dataset intent logs, shared memory,
and throttle. It extends this design without adding another root selector.

## Named volume map

The volume Runtime owns logical block mapping. A radix slot covers 1 MiB;
its leaf names ordered 4 KiB spans, with holes implicit. The leaf records an
exact immutable allocation reference and its offset for each span. Local
flushes pack changed data blocks within a slot into allocations of at most
64 KiB. Quorum replay keeps its own fixed packing rule.
A discard or shrink trims references; it never copies the retained prefix.
Reads authenticate the whole allocation for any span they touch, and
retirement follows every surviving span through live and retained roots.

The volume geometry fixes the radix depth: one node covers up to 256
chunks, and each higher level adds another eight index bits. Growth adds
zero-index parents to the previous root. Shrink drops higher subtrees and
prunes the retained tail before publishing. Snapshot and reclaim walks
use the depth of the root they are traversing, not the live volume's depth.

There is one current leaf encoding, one root publication, and no migration
reader for old development volumes. Recreate disposable development Pools
with volumes after updating. Placement, receipt durability, and physical
reuse still belong to the Pool. `VolumeRanges.v` proves the logical slice
and hole rules; carrier tests, not that model, qualify I/O and recovery.

For an ordinary single-copy raw volume flush, Runtime puts the immutable
semantic volume root in the same strict prepare batch as the changed payload,
leaves, and map nodes. All use ordinary Data credit. The batch validates exact
receipts and contents; Runtime also syncs pending Pool-wide authority before it
captures the member frontiers and writes the canonical root. A prepare conflict
cannot select the successor. Uncertainty after canonical publication begins
still fences the owner until reopen. `LocalVolumeBatch.v` models this order;
it assumes the storage barriers operate as specified.

## Ordinary single-member checkpoint publication

Raw Pool reopen scans integrity-checked member records and selects the canonical
Pool root through its placement receipt. It does not replay the private raw
store's commit-group log to select that root. Writing a second commit record for
the same root adds work after the selection point without making the checkpoint
safer. The named ublk baseline at `b23c1dfa` measured ten member flushes per
4 KiB acknowledged overwrite and 92.1–93.1 durable operations/s versus
560.3–572.1 for OpenZFS on the same host and media. Both reopened with exact
bytes. The trace shows an additional 48-byte raw commit-group record and its
flushes after the canonical placement receipt.

For one synchronous, unreplicated raw Pool member, prepare the canonical root
payload without recording it in that second log. Keep the existing payload
barrier and verify the exact persisted bytes before writing the selecting receipt.
Keep the strict receipt barrier and verification, the Runtime's final Pool
barrier, and their fail-closed error handling. Until the receipt can select the
successor, reopen uses the retained receipt-backed predecessor; the Runtime only
acknowledges after the final barrier. This changes neither the member encoding
nor multi-member, replicated, directory, or asynchronous placement. It does not
move retirement or reuse into the publication path. `ReceiptedCheckpoint.v`
models these decisions, not the device's implementation of durability.

The immutable dependency batch already syncs and reads back its records before
returning. That same barrier covers the pre-root dependency cut on a directly
attached singleton raw member if it is still at the batch's exact frontier and
has no pending reclaim, pin, allocator, or private transaction work. Only a
fresh successful barrier in the same Pool operation supplies this evidence;
reused dependencies, other topologies, and pending Pool work still take the
full pre-root barrier. Filesystem and volume publication share the rule
without changing their append credit. The root payload, selecting receipt,
and final acknowledgement barriers are separate and unchanged.

The same singleton's canonical checkpoint and its receipt are retired by
selecting a verified raw inventory, not by writing a reclaim row for each
replacement. An unreceipted append leaves all prior records available. The
cleaner can omit earlier versions only when the current payload matches its
current receipt without searching history. It preserves current and pinned
locations, and the previous inventory still owns its records until the new
selector is durable. Ordinary objects and other topologies still use exact
reclaim handoffs; this rule does not authorize retiring dataset data.

After the canonical payload is durable and verified, a successful synchronous
receipt append flushes its record and stop header. On the same singleton at
that frontier, the strict receipt barrier can reuse this flush if there is
no pending reclaim delta, raw selector work, or sidecar. Exact receipt
readback and rollback still run. The final consumer barrier is unchanged.

### Separate the canonical receipt's identity from its selection

The ordinary FUSE carrier reproduced a fully framed selecting receipt with
a bad body. Raw replay preserved the frame and indexed its latest birth;
import refused before the catalog could open. That is right for media damage
after an acknowledged write, but makes the predecessor unavailable if the
new receipt was still being appended. A valid frame, tail position or older
receipt cannot establish which case occurred.

**Raw-member rule.** Each member has two ordinary receipt selectors and a
third, disjoint witness sector. Each binds the member, selector generation,
and exact receipt birth and digest, or an explicit empty choice. Only a
missing pair may use the witness; one authenticated ordinary choice is never
replaced by the witness. The new witness is prepared before the two selector
writes, so activating them together cannot lose the only usable choice if
both writes tear. The current unreleased member format changes in place;
earlier development media is refused.

The Pool still owns logical placement, receipt election across members, and
consumer acknowledgement. It checks the entire required prepare before
issuing either activation. Bounded direct mirror writes seal the witness
with the data, receipt and tail, then write both selectors and verify all
three copies after the next flush. Other paths refresh the same witness
with the first of their two ordered selector flushes. Recovery must verify
its selected birth and the Pool's exact required receipt and root evidence;
it never substitutes an older choice for damaged selected data. This relies
on the three sectors being disjoint and successful barriers persisting their
writes. Loss of all three choices, device rollback of authenticated sectors,
and physical power-loss behavior are not qualified by VM tests.

Raw scan retains physical history; it must not expose an unselected receipt
to the logical index or to Pool import, repair, scrub convergence or receipt
generation validation. Keeping the highest valid candidate is not enough. The
raw inventory must retain the exact selected birth until another selection is
durable. A receipt record links to the previous selected birth on the same
member, not the previous append. The selector binds that link and the exact
receipt bytes; the record header checksum and integrity trailer cover the link
on historical records. Inventory relocation preserves the link and birth.
Missing-member rebuild follows the retained selection chain and stops at a
missing or damaged ancestor. It must not infer selection from a sequence bound:
a fully durable but unselected receipt can lie between two selected births.

An interrupted first mount has no predecessor catalog. Only a complete,
unchanged raw Data roster whose selectors all prove the never-activated
bootstrap state may ignore an orphan first root. Explicitly clearing a receipt
is not bootstrap, and neither is lack of a readable copy. The normal absence
rule for noncanonical objects remains unchanged.

Raw member add/replacement and deletion/rollback must use the same selector
protocol wherever they mutate that key. No FUSE or ublk code reads
the slots directly; no change to receipt encoding for other objects. Ambiguous
selector publication fences further writes until reopen. Directory-backed
stores remain outside this raw-member change.

For the complete, unchanged direct raw Data roster, the Pool stages the same
receipt on every member and seals and checks each target before selecting any
member. Until the first selection, the previous receipt remains authoritative.
Mirror copies and erasure shards hidden by a newer append remain readable
only at the exact length and digest in that receipt. Erasure reconstruction
cannot replace missing strict evidence. Neither a newer sequence nor an
unselected receipt can choose a checkpoint.

A healthy two-member direct mirror with an existing checkpoint can stage the
new root and its unselected receipt as one bounded append per member. The
existing strict all-member barrier closes each prefix and still persists any
predecessor reclaim rows. Before the first selector write, the Pool verifies
both root copies and both prepared receipt births and parents. Once staging
starts, errors fence the owner rather than replaying the append or rewriting
the old payload. The predecessor stays in the append history. This does not
combine selector writes or remove the mounted acknowledgement barrier.

A split selector state can finish only the uniquely verified direct successor.
Every selected member must name the same bytes and previous selected receipt;
each lagging member must hold that prepare linked to its exact current choice.
The Pool also verifies all successor targets. The Runtime validates the catalog
and referenced immutable roots before writable import finishes selection. A
read-only import makes no changes. Once selection was attempted, a failed
operation fences further writes; it cannot safely restore predecessor bytes.
This rule does not admit missing members or apply to topology transitions.

For one clean, synchronous, directly attached raw member, the prepared root
and its receipt can share one raw append batch and one durability barrier.
The Pool checks the exact selected predecessor (or proves virgin genesis)
and the proposed receipt before staging. The Store closes and verifies the
tail, persists the batch and rereads the tail. The Pool checks the exact
root bytes, and the Store verifies the receipt's exact encoded bytes and
physical parent before writing either selector. A failed prepare does not
need a rollback append: the predecessor is still selected. Fence the owner
if the batch or selection fails and reopen to resolve the actual media.
Keep the dependency and final acknowledgement barriers; use the existing
separate prepares where record appends are asynchronous, member authority
has pending work or the direct singleton condition does not hold.

The carrier gate covers both sides of selection, absence during first mount,
and damaged pre- and post-acknowledgement records. A cut at the first
prepare barrier may now leave both new records on a singleton; the
selector, not their presence, determines what can reopen. No member format
change is needed.

**Native read-only replay after a failed prepare.** With a settled
inventory or genesis window, all three authenticated receipt choices can
still name the predecessor even when a newer root reached the log. Read
only the root paired with that exact selected receipt. Require unique
birth and physical adjacency in the checked append or inventory, exact
receipt length and digest, and the normal named dependency checks. This
is not an election of the older of two choices: a damaged selected
successor remains an error. A split or missing receipt rail does not
qualify for this read-only rule. Nor does an unsettled span selector.
Keep the checked framing and existing replay of independently published
range intents; a new root record grants no intent or allocator authority.

Do not create a writable cursor by accepting an unprepared suffix. It
may have an uncertain stop or contain durable objects the writer must
reconcile before reuse. Existing writable repair still requires the
exact next witness and its checked successor graph. Prefer the narrow
read-only admission over an automatic truncation or a new format: it
needs no lower writes or extra scan, preserves the selected prefix on
small devices and does not add I/O to any successful foreground commit.
The [witness model](../../proofs/local-root/PreparedReceiptWitness.v)
covers the admission predicates, not the device's flush behavior. Reject
the change if it exposes prepared data, admits a writer without a witness,
or makes either native surface fall back from damaged selected data.

## The write path

1. **Admit.** Reserve resident payload and copies, mutation/dirty-path entries,
   worst-case per-member bytes for exact placement and metadata, and the
   eventual publication and retirement work before accepting a request.
   Quotas are separate from physical credit. Give the open and sealed groups
   a finite budget, initially one of each. Include an age limit; a stream of
   producers cannot leave a group open forever. Charge actual ownership, not
   one nominal request size per queue. Kernel-owned requests not admitted yet
   remain in bounded carrier queues. Bytes cannot be freed by merely moving
   them into a different in-process queue.
2. **Prepare.** Stage only changed logical blocks or file ranges; do not read
   a clean neighbor in order to accept an aligned write or discard. Write
   adjacent dirty data in contiguous physical runs and visit each changed
   map path once. The logical checksum unit and the I/O batch unit are not
   required to match. Start by using independent exact immutable allocations
   and batch their placement, authenticated range I/O, and receipts; introduce
   packed physical slices only if measured overhead requires them. Never make
   a small overwrite rewrite clean data to keep a run full. Bind exact final
   bytes at writeback, or verify an already durable intent for those same
   bytes before publication. Disjoint preparation may run concurrently;
   unrelated reads must not wait behind hashing, placement sync, or cleaning.
3. **Seal and publish.** An explicit file/directory sync, supported Pool-wide
   barrier, block FLUSH or FUA captures a finite dependency frontier. Preserve
   each interface's dependencies: file sync alone does not persist an
   unrelated directory edit; block FUA cannot succeed ahead of its own write.
   A single publisher orders the verified dataset roots, placement and
   allocator transition. Persist and verify the referenced bytes first;
   publish the authenticated Pool checkpoint last. Return durable success
   only when recovery selects a state including those dependencies. A later
   unknown publication outcome fences further writes until recovery resolves
   it. Do not promise that Linux `syncfs` reaches ordinary FUSE if it does not.
   A [reserved dataset intent log](transaction-writeback.md#reserve-a-persistent-intent-log-per-dataset)
   may satisfy a replayable reply only after its carrier proves the same
   selection, dependency, and retirement rules. Final placement still
   requires selection.
4. **Retire and reuse.** The current root, all still-admissible predecessor
   roots, snapshots, clones, open handles, and replay prefixes protect exact
   lifetimes. Commit references to immutable graph edges as part of the root
   transition. A durable, bounded cursor can own the remaining child edges of
   a retired node; it never decrements a newer birth under the same key. Physical
   retirement names the exact member, placement receipt, and allocation
   incarnation. A completed logical delete is not physical capacity. Reserve a
   bounded cleaner destination, copy and verify exact live records separately
   from the victim, commit the new placement, and leave the old incarnation
   intact until no admissible predecessor or reader can select it. Only then
   publish the free range. Reuse creates a new nonrepeating incarnation.
   Segment headers and bounded tails are replay inputs, never a competing
   free-space authority. Neither a full-device rewrite nor a fixed half-device
   shadow arena is the online allocator.

Admission uses allocatable bytes, not total capacity minus logical live bytes.
Do not borrow the reserve needed for rollback, checkpoint, replay, physical
cleaning, or fencing to accept user writes. Give already-runnable maintenance
bounded service under continuous user load. Work parked on snapshots or an
unavailable member consumes retained bytes, not the last runnable work slot.
Expose these debts and the oldest waiting barrier to the operator. Delayed
reclaim, exhausted reserve, media failure, and uncertain commit are different
states and must not become one generic I/O error or an indefinite wait.

### Keep every accepted write payable

**Design target, not a current guarantee.** A write can return before its
sync. From then on, a sibling write, rename, checkpoint or rebuild must not
make that sync fail for lack of space. The writer still needs functioning
media and authority. A file reservation adds a longer obligation: even after
a restart the holder must be able to spend the remaining unwritten ranges.
A queued dirty write alone makes no such durability promise.

The local paths already share [pending payload](../../crates/tidefs-pool-runtime/src/pending_payload.rs).
At `20e2623a9` the shared counter holds one number per runtime. The
[filesystem](../../crates/tidefs-local-filesystem/src/write_buffer_space.rs)
prices chunks, tail changes and manifest growth. The [volume writer](../../crates/tidefs-pool-runtime/src/lib.rs)
prices changed ranges, map levels and roots in `reserve_volume_edit` and
`commit_bound`. Both use [Pool](../../crates/tidefs-local-object-store/src/pool/mod.rs)
prices in logical credit units. `raw_data_append_credit` is explicitly an
upper bound. `batch_member_credit` later checks receipts and a possible
generation extension per member. Neither a shared number nor separate
successful batch checks prove that **all** the pending publications fit.

#### Build one physical plan from the proposed edit

1. Each engine supplies the old references, changed ranges, object lengths,
   dependencies, quota changes, retained pins and its barrier frontier.
   Include the old partial file tail on sparse extension and both map paths
   on a cross-leaf discard. Keep these logical rules in their engines.
   Use the same frozen coordinates and layout for admission and emission.
2. Pool Runtime groups the dependencies that must publish together. Include
   the typed roots, catalog, Pool root, durable intent or selector and
   retirement record. Price shared changes once **within that decision**.
   Independent syncs must work in either order. Charge each for its own
   publication until a combined plan replaces both indivisibly.
3. Pool binds the [dataset policy](../POOL_WIDE_REDUNDANCY_PLACEMENT_CONTRACT.md#turn-intent-into-a-durable-placement)
   and verified allocation view. Price each aligned fragment, receipt copy,
   selector, stop header, generation marker and following workspace where
   **that record** must go. A member can need a receipt without receiving a
   payload. A generation extension can touch members outside the data class.
   An unresolved compression or reuse win saves nothing at admission.
4. Check each independent limit on each member incarnation. For example,
   log slots cannot pay for body space. When both consume the same tail,
   charge their **sum** against that tail too. Subtract occupied ranges and
   protected progress reserves once. Require an actual assignment of
   disjoint ranges or a constructive bound valid in every permitted order.
   Two holes totalling 8 KiB cannot hold one required contiguous 8 KiB
   frame. A raw prefix reader cannot skip an unfilled reservation. Allocate
   exact offsets in publication order when order determines the offset.

#### One raw batch

The [Pool planner](../../crates/tidefs-local-object-store/src/pool/mod.rs)
checks two different limits before it refills receipt numbers. The live-byte
watermark counts each fresh payload copy, not internal receipts or barrier
records. The member tail must fit those records as well as payloads, marker
growth and any gap at a seal. A protected checkpoint also leaves the caller's
held credit on each member. Neither a shared prepare nor its serial fallback
may spend that credit. The [volume writer](../../crates/tidefs-pool-runtime/src/lib.rs)
includes file grants and their conversion workspace in the protected amount.

`checkpoint_prices_refill_and_changed_root_on_the_short_member` leaves one
receipt number for two objects. With one byte too little, both the singleton
and the unequal mirror retain byte-identical images. At the quoted bound,
the test compares the marker, payloads and receipts with the actual tail
movement, checks the remaining allowance and cold-reads both generations.
The bound includes work a particular barrier may skip. This tests the raw
batch, not a proof of the encoder or a ledger for all pending writers.

#### Staging is not selection

A flush can install the file's chunks without selecting the filesystem.
On a singleton or complete raw mirror, the filesystem transfers one root
from its drained buffers to the pending checkpoint. All staged inodes of
that filesystem publish together. During the exclusive publication turn,
the actual plan replaces this charge. A refusal restores the charge. The
owner releases it after selection and fences an uncertain result.

When another root is pending, every independent turn must also leave room
for the staged filesystem's metadata. Otherwise a catalog edit or a newly
arriving dataset writer can spend the commit reserve and leave previously
accepted file data unable to sync. The Pool ledger therefore adds one bounded
preparation (256 KiB) per staged filesystem to new claim growth, flush checks,
protected catalog edits and dataset selection. The selecting filesystem
temporarily replaces its own placeholder and does not charge the preparation
twice. This can refuse the later operation before it changes mounted state.
It does not bound an oversized serial transaction or account for all
subsequent maintenance. `stage_before_edit` and `stage_before_peer` in
[PublicationBudget.v](../../proofs/local-root/PublicationBudget.v) check
conservation given supplied bounds, not the bounds or the Rust code.

#### Budget the losing outcome too

For one such resource let `limit` be its verified capacity still available
before pending claims. Give each independent publication a row. Include an
existing grant in its converting row **instead of** leaving a second charge
in the parked grants. Keep unconverted peers, including detached datasets,
covered by their own rows or deduct them once from `limit`.

| Bound per row | What must fit |
| --- | --- |
| `concurrent` | Peak charged outside the exclusive publication step, including overlapping staging, I/O still in flight and continuing promises. |
| `previous` | Newly consumed space if the predecessor wins, **plus** all obligations then outstanding, including the old grant. Count stranded appends until the allocator can actually return them. |
| `successor` | Newly consumed space if the successor wins, **plus** its remaining grants, replay and retirement obligations. Count any old references still pinned. |
| `exclusive` | Total peak for this row during the sole exclusive step, including transition and recovery work that must finish before the next row can use its workspace. |

Use upper bounds over every permitted cut. With one exclusive publisher:

```text
base[i]   = max(concurrent[i], previous[i], successor[i])
extra[i]  = max(0, exclusive[i] - base[i])
required  = sum(base) + max(extra, default=0)
admit iff required <= limit for every resource and the placement fits
```

Only demonstrably reusable workspace qualifies for `extra`. A serialized
selector does not serialize outstanding writes. Start with all costs private
(`concurrent` covers the entire peak). Share only after proving exclusion,
including cancellation and replay, and return of the workspace before the
next user. With independent publishers, sum their separate budgets on any
shared resource. Do not hold the admission lock while waiting for a turn.

Example in abstract units on each of two members:

| Row | Concurrent | Previous: consumed + owed | Successor: consumed + owed | Exclusive | Base | Extra |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| File converting a grant | 8 | 2 + 6 | 7 + 0 | 10 | 8 | 2 |
| Volume overwrite | 3 | 3 + 0 | 5 + 0 | 7 | 5 | 2 |

Taking just the larger of the old grant (6) and the successful spend (7)
underprices the old branch: it needs 6 plus 2 stranded units. The pair needs
15 with proven exclusion, 17 if the peaks overlap. With 14 and 16 free,
the total looks sufficient for the exclusive case but the first member
cannot pay. With 15 each, recovering the old file grant leaves 7 for the
volume. Publishing the volume first leaves 10 for the file.

[PublicationBudget.v](../../proofs/local-root/PublicationBudget.v) checks
that bound for one exclusive step at a time, equivalence of split and flat
summaries, all-or-none replacement, and conservation after every ordering
of known outcomes, including partial sequences. The model assumes complete
keys, correct bounds, stable sibling prices, a single decision across all
members and verified capacity. It neither finds ranges nor proves that the
encoder, allocator or recovery path satisfies those premises.

#### Drain accepted writes before the inventory scan

**Proposed Pool rule.** A file grant must not depend on the block client
ever issuing another FLUSH. At `71309142a` the [mounted mirror scan](../../crates/tidefs-pool-runtime/src/volume_retirement.rs)
defers while the owner holds a payload claim. The early [birth check](../../crates/tidefs-local-object-store/src/pool/mod.rs)
can request a scan at 896–1,024 retained roots or receipts. After a
failed attempt in the same window it needs at least 32 more births.
Neither a clean turn nor a successful retirement follows from that hint.
An attempt at 1,000 leaves no room for another such retry. Do not book a
return from this scan when admitting work.

**Use a settled file sync while the scan still fits.** On `d17472a76`
the mounted volume writer and idle worker check the retained record
counts as well as append space. The [file sync path](../../crates/tidefs-local-filesystem/src/lib.rs)
checks only space, even with a grant outstanding. A stream of file syncs
can pass the last eligible inventory turn before the next volume write.
Use the Runtime's mounted check for all three callers. Keep the existing
file grant and quiescence checks, eight preparation slices and first
handoff limit. The extra check reads two history lengths per member and
the existing attempt state, not the history itself. The scan can still
delay a sync. Do not lift the scan cap or treat an unpaid write as clean.

[`RawCheckpointRetry.birth_scan_checks_both_counts`](../../proofs/local-root/RawCheckpointRetry.v)
checks eligibility, not completion. Require the [volume-first sync order](../../validation/local-volume-snapshot-identity/README.md#run-both-sync-orders-through-recovery)
to spend the entire 20 MiB and recover both volume versions. If the
bounded turn cannot install, identify the first refusal before changing
its budget. The delayed FLUSH needs separate settlement.

If the next grant spend needs turnover, reserve a route to a clean turn
**before** accepting competing work. Count the roots and receipts that
settling outstanding writes can still add on each member, including retry
and recovery. Close conflicting admission before those counts could exceed
the scan limit. Keep the [finish plan](#fund-reclaim-to-the-next-safe-stop)
payable in bytes too. Include a safe alternative if that inventory cannot
install or cannot return enough space. Otherwise decline the new obligation
while the old ones still have a funded route.

The owner must be able to seal the dirty prefix and drive it to settlement
without another client call. Keep the [dependency order](transaction-writeback.md#find-the-work-required-by-one-sync),
all barrier obligations, and the original error for each affected writer.
Early writeback is not a reply to a future barrier. Do not drain through
a worker that is itself waiting for this grant. If the owner cannot take
custody, it must provide an independent route or exclude that dependency
at admission. An expired timer cannot free a claim.

**One silent local export.** On `d3e19ed43` the volume-first run spent
the grant. With the same binary and a delayed FLUSH, the file stopped
851,968 bytes short. The mounted owner holds the claim, but only the
export owns the dirty bytes. A file sync cannot publish them. Nor should
the block worker turn every buffered write into a synchronous write.

Give the backend one writeback opportunity between request batches.
Use the existing poll, not a new timer or thread. The queue
does not choose when storage needs a checkpoint. Only a mounted local
export with a bounded dirty image asks the Runtime. Require a selected
file grant and the existing mirror history window. This is a hint to
publish, never to reclaim. Release the owner before waiting for a
preparation permit. Use the normal mounted publication, which rechecks
the predecessor and authority, pays for sibling claims and clears its
own only on success. A later client FLUSH still reaches the lower sync.
Keep the first background error for the next FLUSH or final drain and
stop automatic retries while it is outstanding. A later caller may
retry only through normal admission. Uncertain selection still fences
the owner. [VolumeOwnerFence.IdleWriteback](../../proofs/local-root/VolumeOwnerFence.v)
checks that only confirmation clears the dirty state, the next clean
barrier still syncs, and later polls cannot erase a saved error.

**Separate writeback from preparation.** On `c66eb0e98` both orders
passed at 4 KiB. A 128 KiB overwrite left 868,352 file bytes unspent,
and the later FLUSH failed. One off-owner preparation permit covers at
most 64 KiB of payload. Treating that as a publication limit strands a
dirty export even when both payload objects fit one guarded commit.

Keep every previously eligible image. The first extension covers a
larger image if it fits the existing eight-leaf and eight-descendant
budgets and its whole append claim fits the Pool's 256 KiB shared prepare
budget. Read the claim as a scheduling estimate, never as proof of fit.
On a complete raw mirror it includes map and root costs. Even if the
payload used the entire budget, packing separately in each nonempty
leaf costs at most four full objects plus seven for rounding. With eight
leaves, nine map nodes and one volume root this gives at most 29 objects.
[DirtyVolumeMap.GuardedWriteback](../../proofs/local-root/DirtyVolumeMap.v)
checks that count assuming the quote covers the payload blocks. The
publisher still checks the encoded batch, live prices and owner.
Do not split the dirty map across roots, increase the two off-owner
permits or change the client flush path. Larger quotes can also qualify
by the work bound below.

Clean or oversized images skip the owner. A dirty export may read the
claim ledger once per empty poll, check the owner and start at most one
flush. Preparing a larger image holds the owner and can stall FUSE. New
requests can wait for that flush. Reject this route if the [delayed
case](../../validation/local-volume-snapshot-identity/README.md#run-both-sync-orders-through-recovery)
still misses the scan, or a failed publication can yield a clean reply.

**Do not wait for a quiet disk.** On `58efbfab6` a direct read every
10 ms after completion kept the new page visible but left 835,584 file
bytes unspent. The block FLUSH failed. A read of the dirty page need
not enter the Pool. Waiting for an empty poll misses this writer, and
locking the owner for every read would defeat that fast path.

At a mirrored file sync, if a held claim blocks the inventory and the
Runtime says writeback is due, publish the selected Pool generation in
the live export registry. Each dirty export checks once per poll before
dispatching fetched requests. It remembers its own last observation.
One export cannot clear another's request. A newer generation can cover
several syncs. A stale signal can only request a fresh check: the normal
owner still checks pressure and admits the flush. Keep the empty poll
as a fallback when a pin or other transient obstacle clears without a
file sync. Never consume a client's FLUSH as part of this notification.

This adds one word per Pool and export, one atomic load per dirty poll
and no list walk or worker. A shared cache line can still bounce across
cores. At high fan-out measure contention and foreground wait time with
several dirty exports. The next batch may wait behind one flush. Neither
the signal nor the poll reserves space or guarantees service for a
stalled worker. Reject the change if `mirror-busy` loses a live read,
stops short, fails FLUSH or loses the synced image on cold import.

**Separate a shared barrier from a funded publication.** On `4a14890e5`,
[the 256 KiB delayed overwrite](../../validation/local-volume-snapshot-identity/README.md#run-both-sync-orders-through-recovery)
left 884,736 file bytes reserved at `ENOSPC`. The later volume FLUSH
succeeded. The four payload objects alone fill the shared prepare limit.
The claim also pays for maps and roots, so the poll skipped this export.
A pending claim blocks the inventory. Increasing the shared barrier limit
would move the same failure to the next size and lengthen its readback.
Splitting a dirty image would expose a prefix and require another root.

Bound the **work** of one guarded pass separately. Keep the existing
small cases. For a larger claim allow at most one allocation unit of
edits (256 blocks across at most eight leaves). Charge a payload object
for each group of 16 edits within each leaf, rounding up even for holes.
Count one leaf per touched slot, eight descendants, the map root and
the volume root. Decline above 32 dependencies. Check only leaf counts
and ancestor prefixes, never the dirty bytes, on a poll. No extra worker,
permit or partial commit. This trades an earlier owner hold for a chance
to retire history. A small machine can still stall on member sync. Many
exports serialize at the owner; the bound is per turn, not per Pool.

A large publication cannot append loose dependencies and hope the
selector fits. Under the owner, keep the same predecessor, authority and
claim checks. Give Pool the complete graph and selector with the other
writers' claims and file floor. Pool can decline the shared prepare
without writing. Its ordinary coupled append then prices each member
before staging, seals dependencies before selection and fences uncertain
selection. Never retry a failed write as an unprotected append. Only a
confirmed selector releases the claim. The client still owns the later
barrier. No format or placement policy changes.

[GuardedWriteback](../../proofs/local-root/DirtyVolumeMap.v) checks the
work bound and remaining member credit given correct prices. It cannot
establish the prices or schedule a worker. Test the object and edit
boundaries and require refusal to preserve every claim. Reject if the
same 20 MiB grant stops short, either sync fails, the first export fails,
or cold import loses any file, source or clone bytes. Keep the larger
and many-writer cases open until they can drain without relying on an
explicit FLUSH or the timing of a quiet poll.

**Publish between requests before losing the drain.** Five adjacent
256 KiB direct writes on `d4ab43031` left the dirty image too large for
one guarded turn. [The file stopped with 1,064,960 bytes reserved](../../validation/local-volume-snapshot-identity/README.md#run-both-sync-orders-through-recovery).
Waiting for history pressure is too late: the block client can go silent
after the fifth write.

On a mounted, complete local mirror, check the next bounded
request before acquiring fresh leaf pins. Under the existing
owner, Runtime projects edits on at most eight dirty leaves from the
private plan. Charge all touched blocks on up to two new leaves until
authenticated. Count payload objects as above. Reserve the full path
for each new leaf on deep maps. Keep an overlapping overwrite buffered
when it fits. If the combined work would no longer fit, publish only
the previous, bounded requests. Never increase the limits to make the
next request fit. Use the existing guarded flush, including withdrawal,
fencing and per-member funding. Do not retry a latched background error.

A refused prefix fails the incoming request before copying any of it.
The previous image and claim survive; uncertain selection fences the
owner. On success discard the speculative plan. A zero that cancelled
an uncommitted write to a hole must now remove a committed mapping.
Run the normal checkpoint check, authenticate against the new predecessor
and admit the new request afresh. Its refusal cannot undo the prefix.
A later FLUSH still has to sync. No kernel queue chooses the cut.

[GuardedWriteback](../../proofs/local-root/DirtyVolumeMap.v) checks the
conservative count, the isolated request bound and the zero transition.
It assumes the map and claim checks hold. This costs a bounded metadata
walk without copying payload on the common path. A crossing write can
wait for one extra root and barrier, even if a fresh leaf turns out empty.
Check same-range overwrites for needless drains. Reject on partial request
visibility, stale mappings, loss of a prior error or a short grant spend.
This does not cover an oversized single request or a request whose own
map paths exceed the descendant budget.

**Keep the drain available before the first reservation.** A file can
reserve space after the last block write. On `7824f4b3c` reversing these
operations stranded the same 1,064,960 bytes. The file owner can see a
charge but cannot reach into a live export's private map. Asking a worker
to flush while the file owner waits under the same lock can deadlock.
Refusing every reservation behind an open export would deny available
space. Letting a poll publish an arbitrary map would put an entire disk's
worth of work in one owner turn.

Keep the same work bound across grant creation, spend and release. A
crossing request pays for its own predecessor. Only the background
pressure check requires a selected grant. A small or repeating write
alone must not trigger an early sync. `drain_independent_of_grant` checks
closure under these interleavings. It assumes each request fits alone,
that a failed drain admits nothing and that the path checks succeed.
It proves neither scheduling fairness nor available space.

Test both orders with the same five writes. Without any file reservation,
time five and then 24 adjacent 256 KiB direct writes, each burst followed
by one sync, export and cold verification. Report buffered and sync time
separately. Extra roots cost space and slow devices stall the owner. If
end-to-sync time grows materially, revisit batching before widening the
path. Never trade away an acknowledged sync or a reservation for speed.
Compare the full mixed workload separately against OpenZFS.

#### Retire a mounted mirror root after a separate dependency seal

On `2c68b0a97` the fifth [direct write](../../validation/local-volume-snapshot-identity/README.md#run-both-sync-orders-through-recovery)
waited 40.19 ms. An owner trace of both ext4-backed members put 19.28 ms
in 16 `fsync` or `fdatasync` calls, counting overlap once. Four data syncs
came from the pending and completed reclaim rows for the old Pool root.
The last five crossing writes of the 24-write trial took 30.76–41.98 ms
and issued 16–20 syncs each. This is a timing diagnosis, not a limit on
other devices or an OpenZFS result.

`checkpoint_before_mounted_volume_write` passes the mounted owner's
inventory decision to `publish_volume_writeback`. Small writes can seal
the entire graph together. When a large graph requires a separate data
seal, the funded publisher loses that decision. The data seal changes
neither the owner nor the rule for retaining an old **Pool** root. Do not
raise the 256 KiB combined limit, relax the drain bound or start a second
publisher to avoid the wait.

Carry the decision through the funded plan. Still reserve the full cost
of both handoffs and check each member's Data credit before writing. After
sealing and verifying the dependencies, repeat the normal bounded root
prepare checks. Require the active mounted retirement owner, the complete
direct pair, the current label and predecessor epoch, and a verified
predecessor on both members. Otherwise keep the ordinary handoffs. Never
retry a failed verification as a different plan. Retain the strict prepare,
readback, ordered selector copies, final barrier and uncertain-write fence.
No format or policy change. The standalone, external and quorum paths
must not acquire retirement authority from this fallback.

[PoolCheckpointRetention](../../proofs/local-root/PoolCheckpointRetention.v)
checks that root publication releases no birth. Only a selected inventory
can omit a nonmandatory birth after both current copies verify. Pins and
unresolved rows stay mandatory. This assumes accurate authority and hold
checks. It neither gives the space back immediately nor pays for a later
scan. Test both sides of the retirement decision, failure before selection,
reopen, both grant orders and [owner loss](../../validation/local-volume-snapshot-identity/README.md#recover-a-partially-spent-reservation-after-owner-loss).
Reject a missing birth, short grant, wrong recovery or slower median time
through FLUSH. Require lower crossing latency and fewer reclaim writes on
the same mirror. A slow member can still dominate and parallel clients
still share one owner. If this leaves the sustained mixed path behind
OpenZFS, address the cost of the whole publication, not another queue row.

**Near-full discard/refill trial.** On the two-member VM 104 fixture, an
anchored reopen inventory refilled 243,531,776 bytes after the first full
discard. The second discard stopped after syncing 262,144 bytes. At that
frontier, neither half had an exact staging placement under the unchanged
16 MiB discard-copy bound; even an optimistic quote was short by 419,942
bytes. Captured refill turns with 1 MiB of payload appended 1,083,448 to
1,083,708 bytes each, including four unnecessary predecessor handoff records
and their seal work. Try keeping those exact predecessors in the two
inventories, as on the existing small mounted mirror publication, before
changing the first-fill admission, copy limit or reserves. The semantic
owner must opt in explicitly; the Pool may honor it only on the already
eligible, strictly verified direct-pair root prepare after the separate
dependency barrier. Reserve the ordinary fallback first. A reclaim row not
written must not become an omitted birth. No special file or block adapter
path. Require the exact three-cycle mounted gate on Strict and Writeback,
unchanged first-fill threshold, ordinary singleton control, and recovery
across the existing root and inventory selection boundaries. Measure the
whole write-plus-sync cost before making a performance claim.

Unrestricted carry raised the first fill from 243,269,632 to 243,531,776
bytes, but both profiles refused the first discard FLUSH. Cold readback,
file-grant conversion and retained-snapshot scrub still passed. Do not
enable the change on the initial window. On a separately selected
wide tail, test the carry without changing either grant or the small shared
publisher. A wide tail is eligibility to try this publisher, not authority
to omit old births or a promise of future staging. Reject it if the saved
bytes go to another data request and leave the next discard stranded again.

**Resume the retaining turn after owner loss.** The wide-tail trial passed
three ordinary rounds in both mounted profiles. A cut after the first
interim inventory also passed. A cut after both interim inventories, or
after the first tail inventory, preserved acknowledged bytes and the file
grant, but the next discard stranded live data after only 512 or 256 KiB
of synced release. The first turn had already retired the old canonical
history; repeating that scan cannot finish the second turn.

On exclusive writable reopen, recognize an empty selected prefix at the
first data address on one or both members. Permit only a settled empty
wide tail on the other member if it does not have a prefix. These are
scheduling observations, not omission authority. Require a verified exact
current canonical receipt and root on both members, and keep every live
record, pin and unresolved peer witness when planning the remaining turn.
Do not replace an already settled tail. Plan every unfinished half before
installing either; an unqualified or non-fitting prefix grants no extra
credit. Reuse the same Store predecessor and selector checks; there is no
new on-disk tag or semantic owner. Test all three interrupted boundaries
and both uncut profiles without changing the existing acceptance workload.

**When order can save space.** Keep the any-order budget above while
writers can arrive or choose who goes first. Consider a sealed set of
independent rows instead. The owner controls the order, prices cannot
change, and only one row at a time can use extra workspace. Settlement
returns any unused base before the next row starts. Use the same `base`
and `extra` as above on every coordinate:

```text
kept[i]   = max(previous[i], successor[i])     # consumed plus still owed
refund[i] = base[i] - kept[i]
slack     = limit - sum(base)                  # reject any deficit first
```

Plan the entire order before starting. Pick the oldest row whose `extra`
fits `slack` **everywhere**. Remove it and add only its guaranteed `refund`
to simulated slack. Repeat until empty, then require slack to cover the
additional finish plan. No first row means no order works. Any fitting
row can go first: moving it forward in a feasible order cannot reduce the
slack seen by the rows it passes. Never use a refund to start its own row.
At execution, return space only on verified settlement. An uncertain
selection fences the plan. Reconstruct the surviving obligations on import.

Example with two members and no initial slack: the volume needs `(0,0)`
extra and returns `(1,0)`. The file needs `(1,0)` extra and returns `(0,1)`.
Only volume first funds both rows and a final `(1,1)` turn. Change the
volume's extra to `(0,1)` and neither can start, though each member alone
admits an order. If a dependency fixes the order, check it backwards:
start `need` at the finish price, then set
`need = max(extra[i], need - refund[i])` per row, saturating at zero.
Require initial slack to cover the result. Never reorder dependent edits.

For `n` independent rows touching `m` coordinates in total, scan a small
set directly. At high fan-out, sort the unmet extra thresholds per
coordinate and count unmet tests per row. Slack only increases. Cross each
threshold once, and use an age heap for ready rows. Planning costs
`O((m+n) log(n+1))` time and `O(m+n)` space. Plan outside the owner lock,
then revalidate the sealed set, its costs and authority. If the index or
seal costs more than the saved space warrants, use the any-order budget.
Do not serialize unrelated Pools or extend a local turn across sites.

[Sealed.exact, take_first and no_start](../../proofs/local-root/PublicationBudget.v)
check the fixed-order price and the choice of a first row under both
outcomes. They assume stable bounds, not owner custody or scan progress.
Test with an attached writer that stops after one write. Compare early
and late FLUSH on the same reopened grant. Check both datasets after
export, cut during settlement and at inventory selection, then finish the
grant. Compare stalls, admitted space and drain against the any-order
path at the same durability. Reject a saving that just postpones refusal.

#### Pay for rollback without spending the next recovery

**Design target.** On [the 64 MiB mirror](../../validation/power-cut/README.md#why-the-mirror-refused-offline-rollback),
the snapshot already held the map. At `0c2830283`, `restore_volume_snapshot`
tried to stage the new volume root separately. Each member had 48 bytes
of ordinary credit for a 386-byte record. That shortfall says nothing
about the cost of finishing a restore. In the coupled Pool path,
`protected_data = Some(0)` still checks the planned spend against ordinary
data credit. `None` skips that check without proving that other promises
survive. Neither option defines a recovery allowance.

For a complete local roster, have PoolRuntime pin the source snapshot
and price one restore through the existing Pool publisher. Include the
volume root, Pool root, receipts, marker, barriers, cleanup and recovery
of either selection. Keep the old live map until selection permits release.
Use the dataset's required targets. The CLI and block adapter cannot
classify an arbitrary write as recovery. Keep the ordinary data limit,
live-byte checks and ownership fences in force for their existing uses.

On each member, exclude a **hard floor** for the next import, replay and
safe checkpoint. Include a release only where that outcome proves the
space reusable. Fund the [repriced sibling rows](#reprice-a-changed-root),
including file grants. Of what remains, `draw` is space set aside for
this restore alone and `spare` is uncommitted space. If the owner cannot
separate the floor from the reserve, keep the full reserve off limits.
Do not assign the same draw to a second operation or count it as spare.

Use the [publication bill](#budget-the-losing-outcome-too) for one
attempt. Let `scratch` be the largest sibling `extra` with proved
exclusion. Without that proof, charge the full peak as private. Let
`loss` be the predecessor's `consumed` bound: the **additional** occupancy
left when reconciliation finds the predecessor and permits another attempt.
Keep the same outstanding promises on retry. For up to `r` such losses
before the final attempt, require on every affected resource:

```text
additional = base + max(0, extra - scratch) + r * loss
max(0, additional - draw) <= spare
```

For example, the volume row above already holds two units of scratch.
A restore with base six and exclusive peak ten adds eight units. With
nine set aside and two stranded per failed try, it needs zero, one or
three more units for zero, one or two retries. With only two spare,
the second interruption can leave the last attempt one unit short.

[PublicationBudget.v](../../proofs/local-root/PublicationBudget.v)
checks the exact increment for those bounds (`Restore.exact_top_up`)
and the remaining promises under either decision after any covered
losses (`Restore.settle_after_retries`). The arithmetic takes constant
work per affected resource given the ledger summaries. It assumes the
same plan bounds hold on every return to the predecessor. Use checked
arithmetic and verify actual ranges separately. On a small node the
limiting resource can be one contiguous tail. At scale, check affected
members in parallel but bind all results to one ownership and ledger
revision. Never sum spare bytes across targets.

Recover the remaining allowance from durable evidence. A restart does
not reset `r`. A lost reply requires selection before retry: return the
selected result, reconcile the predecessor, or fence writes if neither
can be established. If reconciliation itself can stop elsewhere, price
the [full recovery sequence](#reserve-space-for-repeated-cuts-during-replay).
Replenish the draw before promising another restore. If either the next
safe stop or the surviving grants cannot be funded, refuse before staging.

Test both exported pairs and a mirror with only one short member. Cut
before selection, during retry and after success. Verify the old or restored
volume as selected, the snapshot, clone and sibling grants after another
cold import. A refusal must leave the previous state usable. Compare time
through rollback, export and first verified read against the current path
and a matched OpenZFS mirror at equal durability. Reject a design that
needs unbounded cleanup to return the promised space.

#### Reprice a changed root

A rename can add bytes to every pending writer's next checkpoint. The
[Runtime ledger](../../crates/tidefs-pool-runtime/src/pending_payload.rs)
keeps each buffered inode or dirty volume's other costs separate from
one canonical root. Its total is `fixed + roots * root_price`. A protected
rename must fund the new root itself **and** `roots * max(0, new - old)`
before the first write. Only a selected shorter encoding returns space.
Flushing or dropping a writer releases its own costs at the selected price.

When more than one such writer is dirty, a growing claim also has to fit
on each member of a raw singleton or complete mirror. The
[Pool](../../crates/tidefs-local-object-store/src/pool/mod.rs) prices a
private barrier, possible receipt extension and cleanup per writer. A
mirror also needs two handoff records per member for the previous root.
This space comes from the append tail, not the live-byte watermark.

`price_summary`, `preview_growth` and `release_repriced` check that arithmetic
for one resource with a common root price. They assume stable private costs
and a known outcome. They do not prove that each member has room for a
particular placement or that every publication path uses the ledger.

#### Replace a claim without revoking a promise

- **Admit.** Build a candidate outside the owner lock. Bind it to the Pool
  incarnation, selected parent, policy and topology epochs, allocation and
  receipt frontiers, writer identity, dirty revision and ledger revision.
  Under the owner, validate them and replace the old row and all affected
  prices together before exposing the edit. Stale means retry, never spend.
  Overflow or missing evidence cannot yield credit. Refusal leaves the old
  claim, visible bytes, grants and media unchanged.
- **Preserve siblings.** A catalog change that makes the Pool root one page
  larger can increase the price of every outstanding publication. Either
  hold a stable upper bound, or charge the growth to all affected rows in
  the same swap. Reject the growing operation if it cannot pay. The same
  rule applies when an intervening batch consumes the last receipt number,
  or a new snapshot pins an expected release. A smaller dirty byte count
  is not proof of a cheaper placement.
- **Stage.** Move actual costs from held to occupied exactly once. Never
  subtract them from free space and leave them in the remaining bill too.
  A write prefix that cannot be undone costs space even on cancellation.
  Reprice the remaining path before admitting intervening work. If the
  publisher cannot prove the outcome, fence it with the claim intact.
  Neither dropping a handle nor a timeout releases in-flight work.
- **Settle.** Use the verified selected branch, not the reply status. Move
  its continuing obligations to the appropriate owners, return only proven
  slack, and retain every sibling's claim. After a crash, reconstruct from
  the selected grants, allocation facts, unresolved writes and replay before
  admitting a writer. Never restore volatile dirty data from a counter.
  A rebuilt pair needs a new feasible assignment for the remaining grants,
  not just the old logical balances on new disks.

For a durable file grant, show how to continue after **each** allowed partial
spend. Price the smallest separately synced allocation units, short tails,
changed paths and bounded turnover. Prove that a successful step leaves the
same guarantee for the remaining ranges. If a failed attempt would exhaust the next spend,
require bounded cleanup back to a spendable grant, even after a cut in that cleanup.
If each failed attempt strands another record indefinitely, no fixed margin
proves this. Fix turnover or refuse the initial promise. Do not narrow an
existing grant to one convenient write size. Use the [alternating write-size
case](foreground-storage-redesign.md#two-grants-changing-write-size-must-still-work).

#### Price the shape of an unwritten range

Four promised bytes can cost four slots if each belongs to a different
empty file. Put all four in one fixed-size copy-on-write unit (a *grain*)
and two slots suffice if the writer can alternate between them. The first
partial fill occupies one. The next needs a new slot before it can return
the old one. Neither rounding the byte total nor counting extents captures
both costs. Two disjoint ranges can even share a grain.

At `67ef41f22` the [filesystem](../../crates/tidefs-local-filesystem/src/lib.rs)
finds uncovered byte ranges in `allocate_unwritten_range`. The [Pool
runtime](../../crates/tidefs-pool-runtime/src/lib.rs) restores one `reserved`
byte count per filesystem in `decode_pool_root`. `file_append_floor` prices
the sum in accounting blocks and one short tail. A logical byte total
cannot tell the allocator which grains need a first fill.

**One exact case.** Count interchangeable payload slots after funding
placement, receipts, publication, cleanup and recovery. Each batch stages
one new slot per changed grain. Its positive width limit `W` counts
distinct grains across all workers sharing these slots. A batch settles
before the next one starts. Each fill converts at least one promised byte.
It leaves a private slot whose next replacement returns that slot after
selection and before another batch. Other writes need their own funding.

| Count | Grains with outstanding promises |
| --- | --- |
| `F` | No reusable predecessor. The first fill permanently consumes a slot. |
| `R` | A private predecessor, or a first fill that could leave bytes for another write. |

Reserve **`F + min(W, R)` free slots**. The sets can overlap. A batch can
consume one permanent slot per first fill and borrow at most `W` for
replacements. Neither type of fill increases `R`. To reach the bound,
write one byte to each fresh grain in turn, then replace as many private
grains as the limit permits. With `S` free slots, any width fits if
`S >= F + R`. Otherwise cap the width at `S - F` after checking `S > F`.
If no positive width fits, do not issue the grant. Never split a required
atomic change to fit a smaller width. Reserve its peak up front.

**Where to keep the counts.** Derive each grain from dataset and inode
identity, layout generation and logical index, not a pathname or a write
request. Take the union of promised bytes within each grain. Keep uniform
interiors as runs and inspect the boundary grains on a split or join. For
small maps scan those runs. For large fragmented maps sum `F` and `R` in
the extent tree, updating changed paths only. Combine partial grains at
page boundaries before adding counts. Apply the width cap once at
the shared owner, not once per subtree. A volume must not borrow this space
because a file is closed. Select the summaries with their extent roots or
reconstruct them before opening admission, including detached datasets.

**When to reprice.** A new snapshot can pin a private predecessor. Charge
the lost return to the snapshot before accepting it. Fund a wider batch
before starting it. Drain the old batch before releasing any workspace
when narrowing the limit. If slots
have different eligible targets, a cut strands an append, or the next
replacement cannot return its predecessor in time, use the [physical
plan](#build-one-physical-plan-from-the-proposed-edit) instead. A mirror
slot needs a funded pair, not two arbitrary free blocks. Do not assume a
log can alternate between two addresses.

[GrantShape.exact_peak and safe_width](../../proofs/local-root/PoolPayloadAdmission.v)
check the fixed-slot case only. Independent search tried every nonempty
batch and every positive conversion size on four grains, each empty or
owing one to three bytes with or without a private slot. Widths one to
four gave 9,604 cases. All matched the bound. In 44 of 52 groups with the
same width and total bytes, the peak varied. This does not establish that
the [installed mirror](../../validation/local-volume-snapshot-identity/README.md#spend-a-file-reservation-beside-a-named-volume)
can return slots on that schedule.

#### Fit both manifests inside one grant

**Changing only the file map cannot fund the balanced grant if each
sync still appends a full transaction manifest and nothing is reused.**
The converse holds too. The filesystem describes each written chunk in
two places. Pool must price both, plus the rest of the publication, before
the caller chooses when to sync.

**Work backwards from the disks.** Start at the saved 80 MiB grant in the
[sync interval comparison](../../validation/local-volume-snapshot-identity/README.md#change-only-the-file-sync-interval)
on `3e9f6fc58`, before the sibling volume edit. After the terminator and
protected reserve, the three append tails have `B = (259459908, 194456422,
194454270)` bytes. For each of `N = 5120` chunks, reserve one 16,652-byte
copy on each of two distinct members and a 569-byte receipt on **all three**.
Without reuse that leaves at most
`sum(B) - N × (2 × 16652 + 3 × 569) = 469114280` bytes for everything
else, including the volume edit, gaps, publication, reclaim and close.

That total is not interchangeable between disks. For a proposed vector
`M` of all those other costs, check `B[d] >= M[d] + 569 × N` everywhere.
Then apply the [pair test](../POOL_WIDE_REDUNDANCY_PLACEMENT_CONTRACT.md#price-the-batch-before-counting-slots):

```text
slots[d] = min(N, floor((B[d] - M[d] - 569 × N) / 16652))
sum(slots) >= 2 × N
```

For example, set `M[d] = N × m` on all three disks. At **29,084 bytes**
per member per chunk the slots are `5120, 2560, 2560`. One byte more
leaves `5120, 2559, 2559`. Enumerating all 13,114,881 ways to split the
5,120 pairs among AB, AC and BC confirmed the maximum. Only `2560, 2560, 0`
attained it. This is a ceiling for equal charges and freely placed chunks,
not an allowance per index or a placement policy. Use actual member costs
and constraints, including any earlier choices that pin a pair.

**Check the two growing lists separately.** For each file publication,
match the two `VLFSPLAN` copies to their receipt and the next Pool root.
Decode [44-byte rows](../../crates/tidefs-local-filesystem/src/encoding.rs).
The role 5 keys matched exactly the non-hole chunks through that root,
and the role 4 key matched the file content manifest. All 1,702 transaction
manifests across the three runs were [inline](../../crates/tidefs-local-filesystem/src/persistence/manifest_pages.rs).
Even the completed file had only 5,202 rows (228,924 bytes), below the
512 KiB paging threshold. At 1,621 whole-grain syncs, chunk rows alone
accounted for 115,687,528 of the 119,254,400 transaction manifest bytes.

If each sync after chunk `j` keeps appending `j` rows of width `w` twice,
the [cumulative cost](../POOL_WIDE_REDUNDANCY_PLACEMENT_CONTRACT.md#price-a-grant-before-the-caller-chooses-when-to-sync)
through `k` chunks is `w × k × (k + 1)`. Hold space for **all** payloads
and their receipts from the start. Ignore even the list headers and give
the rows the entire remaining 469,114,280 bytes:

| Rows copied at each sync | Bytes through 5,120 chunks | First sync over that budget |
| --- | ---: | ---: |
| Content references only (40 bytes) | 1,048,780,800 | 3,425 |
| Transaction chunk rows only (44 bytes) | 1,153,658,880 | 3,265 |
| Both | 2,202,439,680 | 2,363 |

These are projections, not observed refusal points. Subtract the actual
file payload and its receipts from measured log growth. The other costs
were 2,709,163 bytes with one final sync, 44,744,485 at MiB boundaries
and 444,208,169 at the failed prefix. Even subtracting both manifest types
and their receipts from that prefix leaves 213,354,403 bytes. Measure the
reclaim queue and extent edits too. Their future cost need not be linear.

**Switch before the promise becomes unaffordable.** The filesystem should
quote inline and [changed-path](bounded-metadata-publication.md#publish-the-changed-paths)
encodings over the unpaid range. Include the transition itself, both live
forms, every staged copy and the authenticated root. Pool checks the joint
plan at each peak. Credit only space demonstrably reusable by then. Keep
the inline form only if the next edit leaves a funded way to finish,
including any later switch. Otherwise switch now while the old root can
still recover. If neither plan fits, refuse a **new** promise or competing
work. Never shrink an existing grant. Repeat after import with the actual
remaining range, retained pins and earlier placements. Do not rely on a
future large sync or a specific file size to trigger paging.

#### Charge the queue that retires the old map

**A smaller map can still strand the grant if retiring it rewrites a
large queue.** Compare consecutive [reclaim queue images](../../crates/tidefs-reclaim-queue-core/src/lib.rs)
on the saved `3e9f6fc58` members. Match each `RCLM` image on A and C to
its receipt on all three disks. Across the [three sync intervals](../../validation/local-volume-snapshot-identity/README.md#change-only-the-file-sync-interval)
and [both orders](../../validation/local-volume-snapshot-identity/README.md#reverse-the-sync-intervals-on-the-same-grant),
all 2,845 new decrements named superseded file content maps. The run with
one final sync added two at once, including the intermediate map that no
Pool root selected. Count replacements, not just selected roots.

At one sync per 16 KiB, the first 1,621 replacements produced 1,641 queue
images. After reaching 1,024 entries the queue shrank to 992 on 19
occasions. The final drain took it from 1,013 to zero. Let `H` count all
images, including drains, and `S` sum their entry counts. Each copy costs
268 bytes plus 42 per entry. Here `S = 1145607`, so the queue cost
`2 × (268 × H + 42 × S) + 3 × 569 × H = 99911751` bytes. A depth limit
alone misses how often the same entry travels to disk.

**Test a replacement against the same disks.** Start over from the saved
grant. Keep the failed prefix's payload placements, gaps and all other
measured costs through export except the two manifest types, queue images
and their receipts. That leaves `(202937315, 141700314, 133537488)` bytes
on A, B and C. After reserving the remaining 3,499 mirrored chunks and
their receipts, **355,671,628 bytes total** must cover both manifests and
the queue over all 5,120 syncs plus every other future cost. This is a
comparison with fixed costs, not credit to reclaim those records in place.

For example, continue adding one entry per sync. Drain 32 just before the
next addition at depth 1,024, then drain to zero at close. This gives
`H = 5249` and `S = 4782592`. Copying that queue would cost 413,511,235
bytes, **57,839,607 more than available even with free manifests**. This
projection holds the drain schedule fixed. Pressure can change it, and a
new encoding can change which objects need retirement.

To compare page designs, keep `H = 5249` but vary `S`. Price `p` new
4 KiB bodies **in total** across the two manifests per sync. Let `k = 5120 × p`.
Each page costs 4,320 bytes per copy plus a 569-byte receipt on each disk.
Keep the queue on A and C. Allow any distinct pair for each page and
remaining chunk. Ignore all other future work and assume no reuse.

| Pages per sync | Maximum `S` from total bytes | Maximum `S` that fits all three disks | Limiting disks |
| ---: | ---: | ---: | --- |
| 0 | 4,094,025 | 3,027,455 | C |
| 1 | 3,463,350 | 2,827,331 | A and C |
| 2 | 2,832,676 | 2,494,652 | A and C |
| 3 | 2,202,002 | 2,161,974 | A and C |
| 4 | 1,571,328 | 1,571,328 | All |
| 5 | 940,653 | 940,653 | All |
| 6 | 309,979 | 309,979 | All |

**How to reject a plan cheaply.** Subtract the queue headers, frame
overhead and receipts for the queue and remaining chunks. From the result
`(196552971, 136722702, 127153144)` subtract `569 × k` for page receipts
on each disk to get `D`. Every pair needs at least one copy outside B. With
`T = 3499 × 16652 + k × 4320` bytes for one copy of each object, require:

```text
42 × S         <= D[C]
84 × S + T     <= D[A] + D[C]
84 × S + 2 × T <= sum(D)
```

[`priced_bound`](../../proofs/local-root/TargetBatch.v) proves this kind
of shortfall rules out every assignment. For a disk or site set, multiply
each request's unavoidable copies there by its own minimum framed price,
then sum. Group identical requests. Never accept based on these bounds
alone. For the table, try all 6,126,750 splits of the remaining chunks
among AB, AC and BC. Deduct each split and the queue rows. Reject any
negative balance. Apply the [pair test](#fit-both-manifests-inside-one-grant)
to the remaining page slots. Only five splits worked at the four-page
maximum. None worked one row higher. Use enumeration as a test oracle,
not in the write path.

At five pages per sync the measured prefix alone already exceeds the
queue allowance. Have the filesystem quote [selected debt additions and folds](foreground-storage-redesign.md#keep-reclaim-debt-in-the-selected-commit)
alongside the changed paths. Charge the real page sizes, retirement of old
pages, replay, fold and final drain. Pool must recheck the joint peak
before switching. A fold does not free member bytes. Require the whole
grant to survive the switch with an old view pinned and the volume attached.

#### Spend equal grants after filling a named volume

On the default Linux install of `67ef41f22`, the mounted filesystem still
reported 168 KiB reserved after it refused a 4 KiB write inside that range.
The same file on a copy of the same mirror accepted all 64 pages when the
volume stayed idle. This happened on **equal** members. Capping mirror
capacity at the space outside the largest member cannot fix it alone.

1. Create a two-copy Pool on two 64 MiB files and a named 64 MiB volume.
   Sync a sparse 4 MiB file through FUSE. Write and sync the first 64 KiB
   of the volume through ublk. Export. Start each layout from that image pair.
2. Make 64 `posix_fallocate` calls for 4 KiB each, from offset zero at
   either 4 KiB or 64 KiB intervals. Sync and export. Restore byte-identical
   copies for each pressure level. Check `space.reserved` = 262,144 bytes
   on import and again before the first file write.
3. Keep the volume attached. Either leave it idle, fill it to `ENOSPC`
   with direct 64 KiB writes, or stop early. Sync at MiB boundaries and
   at the end. Use distinct data on both carriers. Write the promised
   pages in offset order with direct I/O, syncing each. Detach, export,
   import and check the whole file, whole volume and remaining grant.

| Trial | File stride | Synced volume bytes including seed | File pages synced | Reserved on reopen |
| --- | ---: | ---: | ---: | ---: |
| A | 4 KiB | 65,536 | 64 | 0 |
| A | 4 KiB | 62,455,808 | 64 | 0 |
| A | 64 KiB | 65,536 | 64 | 0 |
| A | 64 KiB | 62,455,808 | 22 | 172,032 |
| B | 64 KiB | 62,455,808 | 30 | 139,264 |
| B | 64 KiB | 61,407,232 | 64 | 0 |
| B | 64 KiB | 65,536 | 64 | 0 |
| B | 4 KiB | 62,521,344 | 64 | Export failed, not checked |

Both incomplete fills stopped at `pwrite` with `ENOSPC`. All seven
reopened cases matched every synced byte and every zero gap. Trial B used
a fresh Pool and reversed the order. Stopping the volume 1 MiB earlier
allowed the scattered writes to finish. That difference is a control,
not a sufficient reserve for other layouts or a measure of framing cost.

The last row failed **after** the final file sync. FUSE teardown reported
`ENOSPC` and the owner withheld label export. Preserve that refusal if
drain fails. Fund the last close as well as the last write, and check
recovery separately when export fails. These clean-reopen checks complement
the [parent and child power cuts](../../validation/power-cut/README.md#partly-spent-file-reservations-on-a-healthy-mirror).

**Recovery after a refused export.** On ten more fresh mirrors with the
4 KiB stride and the same install, seven completed the entire sequence.
Two ran out of space at file `pwrite` after 56 and 50 pages. Both exported
and recovered the exact prefixes, zero tails, volume data and remaining
grants (32 and 56 KiB). Even contiguous reservations can fail.

The tenth run synced all 64 pages and 62,521,344 volume bytes. One extra
direct 4 KiB volume write at the end of that prefix returned `ENOSPC`.
The subsequent volume sync and detach succeeded.
FUSE teardown then reported `ENOSPC`. The export command and foreground
owner both exited 1. The mount disappeared, but `pool scan` still showed
`ACTIVE` on both members.

Ordinary writable import on the same host recovered the entire 4 MiB file
and 64 MiB volume, including both zero tails. `space.reserved` was zero.
The next export and owner both exited 0. Independent scans of the saved
images confirmed `ACTIVE` after failure and `EXPORTED` after retry on both
members, without changing their bytes. This checks a new owner after a
failed close, not a power cut. The first export still failed. Require space
for close before accepting the last competing write, even if the remaining
file balance will reach zero.

**December 14, 2026 retest.** On `tidefs/tidefs@b0dbe5fb0`, three fresh
64 MiB mirror pairs held the original FUSE file and named ublk descriptors
through the fill and spend. Each file had 262,144 reserved bytes before
pressure. The idle-volume and full-volume contiguous controls synced all
64 pages. The full-volume scattered case synced 9 before `pwrite` returned
`ENOSPC`, after the volume had synced 62,521,344 bytes. All three first
exports succeeded. A fresh owner checked every byte of the 4 MiB file and
64 MiB volume, including zero gaps, and exactly 225,280 reserved bytes in
the scattered case (zero in the controls).

An instrumented repeat at that revision synced 23 scattered pages before
refusal. The next 4 KiB write needed a 20,367-byte publication claim at
16 KiB grain. The current append window was 197,003 bytes, of which
195,560 protected unconverted grants. Bounded relocation had already
reopened the window twice; it refused this time. The 7,691,822 bytes of
aggregate free space did not pay the resulting 18,924-byte append
shortfall. The volume detached, but the first export and foreground owner
both exited 1 with FUSE teardown `ENOSPC` and both labels still `ACTIVE`.
Fresh import recovered the exact file and volume and 167,936 reserved
bytes; its first export succeeded. This was not a crash cut.

A local candidate on `tidefs/tidefs@77fc1c28d` tried the existing bounded
named mirror retirement at file admission refusal, before the existing
relocation attempt. At the same synced volume size it still refused after
15 scattered pages; the controls spent 64 and all cold bytes matched.
The candidate did not ship. Do not count reclaim nominations or aggregate
free space as append credit. Test keeping a payable successor window
before admitting another competing volume edit, with the original
recovery floors and exact write quote. Require all 64 pages at volume
`ENOSPC`, a successful first export, and exact cold readback. Measure the
volume bytes and barrier latency lost to holding that window.

Two more passes on `tidefs/tidefs@b0dbe5fb0` varied the synced
volume prefix before spending the same scattered grants. At 61,472,768
volume bytes, both synced all 64 pages and exported on the first attempt.
At 61,997,056 bytes, they synced 52 and 53 pages; one first export failed.
At 62,259,200 the results were 35 and 34 pages. At 62,390,272 they
were 23 and 26, with one first export failure. Uncapped repeats synced
26 and 9 pages. All ten cold readbacks matched every file and volume byte
and the exact remaining reservations, including after both refused exports.
These manual stop points do not establish a safe fixed reserve.

With the same binary and the existing `TIDEFS_CONTENT_CHUNK_SIZE=4096`
setting from pool creation, both full-volume scattered runs synced all
64 pages, at 62,521,344 and 62,455,808 volume bytes. Both controls
also passed. All first exports and cold readbacks succeeded with no file
reservation left. This isolates record size in this fixture; it does not
make the setting a fix for existing nonempty layouts or test a crash cut.

An unshipped candidate selected 4 KiB records for the first aligned,
fully reserved isolated page in an empty chunk map. It kept the grain of
nonempty maps and existing buffered claims. Both full scattered runs on
`76ae4351a` plus the candidate spent all 64 pages after syncing 62,455,808
volume bytes and exported on the first attempt. On `572099516` plus the
same change, one scattered run synced 45 pages at 62,455,808 volume
bytes, then refused the next write and the first export. Both labels
stayed `ACTIVE`. Fresh import verified every byte and 77,824 remaining
reserved bytes, then exported cleanly. The repeat spent all 64 pages
at 62,324,736 volume bytes. Idle scattered and full contiguous controls
also passed. Smaller records alone did not guarantee the full spend or
first export; the candidate did not ship.

#### Keep the first export payable

At `c7c1caa73` the [mounted owner](../../apps/tidefs-posix-filesystem-adapter-daemon/src/lib.rs)
drains carriers, joins FUSE and calls `close_mounted` before exporting
labels. The [filesystem](../../crates/tidefs-local-filesystem/src/lib.rs)
can still need a sync or a reclaim queue update. A quiescent complete
mirror can keep an exact selected queue if no deferred trims remain.
The [failed export](#spend-equal-grants-after-filling-a-named-volume)
shows why the last file sync is too early to release all credit. It does
not identify which record ran out of space.

**Admission rule.** Pool Runtime prices one final close for the mounted
owner, not one per handle, dataset or carrier. Rebuild that allowance
before admitting writers on import. Include each required filesystem and
volume close, shared metadata and label work. Price the [ordered steps](#fund-reclaim-to-the-next-safe-stop)
through durable export, including failure recovery. Exclude costs already
covered by a row or the [protected recovery and drain floors](foreground-storage-redesign.md#reserve-the-full-transaction-before-accepting-dirty-bytes).
Keep those floors intact. A cleanup that can wait for import need not run
at close if the selected state already records all remaining work.

Start with a separate reserve. Share space only if the owner can enforce
two phases. Before final close starts, every publication must have a known
outcome and the allocator must have recovered all temporary space counted
as reusable. For each member and resource, let `C` bound that final plan
across all permitted outcomes. Use the existing
[publication rows](#budget-the-losing-outcome-too):

```text
live     = sum(base) + max(extra, default=0)
survives = sum(max(previous, successor))
required = max(live, survives + C)
```

In the file and volume example, `live` is 15. If the file retains its old
grant plus stranded bytes and the volume publishes, 8 + 5 units remain
charged. With `C = 4`, reserve 17. Taking the larger of 15 and 4 leaves
only two units for close. Adding them reserves 19, appropriate if close
can overlap a publication. Even an empty ledger needs `C`.

Update `survives` with the other row totals. Sum it across tree children
or fold a short list. Reprice the plan in the same admission decision
when adding a mount, growing a queue or changing placement. On settlement,
remove the row and deduct the chosen outcome's consumption and outstanding
promises from available capacity in one step. Keep the whole row on an
unknown outcome. A detached volume or a file with no dirty pages can
still have outstanding promises.

Use the [export fence](mixed-dataset-recovery.md#which-roots-were-current-together)
before handing over shared space. A busy attachment leaves the allowance
in place. A close that starts while siblings are live needs separate
funding for the overlapping work. Independent groups must each cover
their own plan on shared resources. Keep the failed owner's debt until
recovery reconciles it. A timeout cannot return the space.

[FinalClose.handoff and exact_budget](../../proofs/local-root/PublicationBudget.v)
check every prefix and the exact bound for independent row outcomes and
a fixed terminal price. They assume reusable space of the right kind and
location. A forward search tried two rows with each of the four costs
from 0 to 2, `C` from 0 to 4 and capacity from 0 to 10. All 360,855
checks agreed. Taking `max(live, C)` admitted 45,963 unsafe cases. Always
adding `C` refused 16,341 safe cases under these assumptions. These counts
do not estimate how often a real allocator can share space.

#### Hand off a selected serial span to native Linux

**Observed on `tidefs/tidefs@149c5fa8f`.** A FUSE Pool with a clean
export can still select a serial span. `prepare_seal` links the old
record range to the active tail without writing an inventory. Online
inventory checkpoints depend on space pressure, not on export. Both
native Pool imports reject the selected `Sealed` descriptor before
checking the filesystem root. Cold userspace replay accepts the same
member. The retained 128-file image has 7,322 frames in its sealed run,
19 in the active tail, and a zero stop at 8,709,299. The selected Pool
receipt is birth 7,336; the next physical birth is 7,342. A cursor based
on the receipt alone would reuse five occupied births. These counts
come from framing the saved image, not from authenticating every PUT.

**Initial cutover.** Reuse `raw_span_wire::Chain` and the shared record
wire to replay a cold, settled serial prefix under the native member
claim. Do not make a clean userspace export depend on compaction, space
for another window, or the choice of the next carrier. Do not create a
second selector format. Import the small settled serial case first;
keep existing genesis and inventory behavior. Use one cumulative
`MAX_RECORDS` limit and one member-byte budget across descriptors,
sealed runs, gaps and the active zero header, initially `2 * TARGET`
from `DATA_START`. Bound descriptor walking before allocating or
reading the runs. Exhaustion is an explicit refusal, not an empty
inventory, and leaves higher-volume serial media unqualified until
both producers and consumers share a bounded recovery boundary.

1. Check both raw span selectors and the descent to genesis with the
   shared link and geometry rules. Replay oldest to newest; require
   exact final offsets on sealed runs and a zero header on the active
   tail. Keep epoch zero and a single sequence counter starting at one
   across the gaps. Verify PUT framing and full DELETE/RETIRE evidence.
   Keep the exact birth locations for history and the canonical receipt
   pair. Resolve the visible root only through the existing canonical
   receipt selection, high-water and exact payload checks. Neither
   the latest PUT nor the serial descriptor elects a new Pool root.
2. A read-only native mount verifies the named filesystem or volume
   from that view and writes nothing. A writable import may hold the
   bounded settled view but gives out no append credit for a selected
   serial span. The first writable carrier activation must authenticate
   its named dataset under exclusive custody, then install a retaining
   inventory using the existing native rollover protocol before taking
   append authority. Refuse an unsettled span pair or an unresolved
   receipt prepare on this first serial path. Keep the existing
   inventory recovery rules separate. The native VFS and named block
   readers share the cold replay; qualify write activation for each
   before granting it serial-import append authority.
3. Retain every required birth and address, including historical receipt
   inputs. Do not reclaim, move data, advance the Pool/dataset root, or
   change the placement reservation in this conversion. Quote the
   inventory, descriptor, first zero header and usable append runway
   beyond the predecessor's entire prefix through its zero header. That
   prefix includes descriptor gaps and tombstones, not just live PUTs.
   Recheck the exact predecessor and receipt selection before staging
   and again before switching selectors. Read back the candidate after
   its barrier, then use the existing two ordered selector writes and
   readbacks. For this handoff, check each selector's lower-device write
   completion, flush, and readback, not a match in the page cache. No
   writer until both agree. A candidate with only the first
   copy selected must yield the same root when read-only; it is not an
   append grant. If there is no safe window, refuse before staging.

**Acceptance.** Use the exact failed member as the before control.
Require cold native read-only FUSE equivalence without a byte change.
Then admit native writes on a separate clone and prove the conversion
alone did not move the selected receipt, root, or next birth. Make one
native rename, reopen through FUSE, and check inode identity, old and
new names, sentinels, and all 128 payloads. Add a named-volume sibling
for native block/ublk and check data, holes, and exact root custody. Cut
before the first selection and between selector copies; test wrong
member identity, a damaged sealed frame, a missing active stop, a stale
birth at the first record after the descriptor, and a no-fit window.
Count cold reads, allocated memory and activation time against native
inventory admission and userspace serial replay of the same view. If
ordinary remount has to scan past the bound or successful activation
starts changing Pool roots, change the producer or replay unit instead
of widening the native scan opportunistically. This does not replace
or certify the native steady-state performance gate.

[`NativeSerialHandoff.v`](../../proofs/local-root/NativeSerialHandoff.v)
checks the continuous global birth count, exact sealed-run termination,
frame rejection, predecessor-range exclusion and the split-copy append
rule. It assumes decoded descriptor geometry and the receipt/root/next
birth equality that candidate verification must establish. It does not
check the kernel decoder, authenticate payloads or simulate barriers.

**Ordinary named block, explicit read-only preparation.** An operator
can request a retaining inventory after ordinary ublk recovery and clean
export. The fixed-roster owner verifies the named volume, reacquires the
selected view under its own claim, and uses the existing direct inventory
publication. An earlier inventory is not a permanent handoff: subsequent
ublk writes can push its active suffix past the native replay limit. The
same publication can fold that suffix into a new inventory, staging
outside the old descriptor and inventory, active prefix through the stop
header, and retained record ranges. Preparation checks the current index,
protects the exact root/receipt pair, and applies the native inventory byte
and row limits without extending the replay limit. The Store compares the held
predecessor before staging and checks both selector copies after their
ordered barriers. There are no payload relocations, volume publications,
or new write grants. The successor may start on a stale predecessor
header; native accepts an empty suffix there only with settled selectors
and a verified receipt. On an uncertain publication, the command releases
its local claim without cleanly exporting; use ordinary ublk recovery to
settle the result before attempting native attachment. This operation is
not part of ordinary detach or any timed data path.

[`OrdinaryVolumeReadonlyHandoff.v`](../../proofs/local-root/OrdinaryVolumeReadonlyHandoff.v)
checks the logical view across old, split and settled selections, given
retention of the receipt, root, next birth and current locations. It also
checks the predecessor range exclusion for repeated staging and that the
operator result does not credit a split or uncertain publication. Media
flushes, the decoders, and Linux write exclusion remain trusted boundaries
exercised on the carrier.

#### Verify a repeated native block read against admitted bytes

A clean 4 KiB direct read from a 64 KiB backing checks all 64 KiB on
`bfcdeaddf7`. Batching and vector hashing still left this workload at
48.5% of the matched zvol's IOPS. Use a retained admission-time reference
instead of recomputing the digest on a small fitting working set. Read
the entire exact frame on every request as before, compare the envelope
and body, and return a slice only from the newly read bytes. In particular,
a change outside the caller's slice still rejects the entire request.
A retained reference is not a cache from which to service a read, nor is
it evidence of physical readback, freshness outside the Linux provider,
or a substitute for scrub.

Ordinary clean, read-only block admission already authenticates each
selected backing and holds its member until queue drain. Retain at most
4 MiB per exported disk, charging each owned allocation before keeping
it. If the set does not fit, release every reference and use the
existing full-frame digest path. There is no miss eviction policy, late
allocation, shared cache or authority promotion. Larger disks, writable
and unsettled opens, native VFS, and the on-disk layout keep their
existing contract. On small systems this trades up to 4 MiB of RAM and
another read of memory for repeated hashing; the cap prevents allocating
in proportion to a large volume but does not reduce cold lower I/O.
At high queue depth the existing ordered per-volume worker remains the
serialization point.

Compare the exact warm workload on native block and the same-kernel zvol
at both request sizes, and compare the non-fitting fragmented volume
against the old code. After exercising a fitting volume, damage a body
outside the requested slice and then the record envelope with the same
registration held; no bytes may be returned before exact restoration.
Cold damage and a live cap-miss failure must also refuse. If the fitting
4 KiB case still misses substantially, or the cap-miss path regresses,
do not keep expanding a retained mirror. Revisit the authenticated unit
and cost of acquiring a fresh backing record. A read of independently
verified smaller units is not equivalent to this particular full-record
corruption contract without an explicit redesign.

#### Reuse the clean block worker's fresh frame workspace

At `fe46edf96f`, the same-kernel 4 KiB read still trails the zvol by
17.3% in throughput even when equality replaces repeated hashing. Each
selected extent allocates, zeros, fills and frees a whole frame. The
128 KiB path does that once per selected backing, while the filesystem
can have several readers and cannot share its temporary buffer this way.

Compute checked frame geometry once per admitted backing. At clean
block attach, try allocating one workspace sized for the largest
admitted frame, at most a 1 MiB body plus its envelope. Borrow it only
from the ordered worker until that request completes. If allocation
fails, use the existing temporary-buffer read path; a hole-only volume
needs no frame workspace. Writable and unsettled graph reads and
mounted reads keep their current workspace ownership. This trades a
bounded per-export allocation for avoiding allocation and initialization
on every read. It does not reduce bytes read or create a cache. No
workspace is a reply source until the held provider has overwritten the
whole selected frame and envelope and body checks pass. An error after
a prefix discards the entire observation. The separate request output
staging remains private until every intersected extent passes.

Using the frame already in the workspace on a failure would bypass
corruption detection. Reading directly to the request would expose
bytes before authentication. Skip both. Recheck the mounted regression
because it shares the verifier. On pinned block, compare to the prior
module with both the fitting and fragmented working sets; inject a
lower read error after warm verification, clear it and verify again
on the same registration. Keep the existing late-body and envelope faults.
Repeat both request sizes against the zvol; if the residual small-read
gap is still outside its measured noise, review the whole backing read
unit or provider path rather than increasing the reference or workspace
budget. This does not qualify reads from a working set larger than RAM.

#### Detach a fragmented standalone block read as one verified range

Keep the 64 KiB local volume writer. On pinned Linux, a narrower writer
helped native 4 KiB reads but made ublk fall from 3,014 to 2,027 IOPS at
128 KiB. The old ordinary ublk range plan left the read under the owner
lock when three or more immutable objects backed a sparse layout. Later
edits can produce that fragmentation without changing the writer or
format.

For the clean standalone singleton path, keep the current 16-span
scatter limit and select each distinct object once. Pool owns exact
published payload and receipt births, before opening one shared member
pin for the plan. The stored length and digest still come from the
verified map; repeated keys must agree on both. Retain the Pool byte
budget and verify every full record and receipt. After a successful
read, each slice's ordinal indexes the corresponding checked result.
If any result refuses, publish no bytes and leave the existing strict
retry in charge. A verified hole alone becomes zeros. Do not duplicate
verification in ublk or change mirrored selection or dirty overlay
ordering. The contiguous one- and two-record cases remain direct.

Check this on ordinary `block attach` with a 128 KiB fragmented range
created by distinct durable writes, including a leaf boundary and
holes. Compare with the guarded control; include an out-of-request
byte of a later selected allocation and a restored read. A faster
native path alone did not justify the writer change, and faster
fragmented ublk alone does not close the product performance gate.

#### Keep destroyed filesystem data owned until reclaim finishes

Linux FUSE reproduced the gap using `1f1fca2a3` plus the detached-root
destruction admission later published as `dbf81ac3e`.
Each 128 MiB file-backed singleton held an unreserved named filesystem with
16 MiB of synced data and a 128 KiB control file on the root filesystem.
After unmounting the target, the test applied one action, exported and cold
reopened the Pool, then synced new 1 MiB files on the root until `ENOSPC`.

| Target action | Available before (bytes) | Available after cold reopen (bytes) | New bytes synced before `ENOSPC` |
| --- | ---: | ---: | ---: |
| Keep | 112,353,280 | 112,353,280 | 106,954,752 |
| Unlink the file and sync its directory | 112,353,280 | 112,259,072 | 105,906,176 |
| Destroy the unmounted filesystem | 112,353,280 | 112,349,184 | 106,954,752 |

The root's control file was exact after cold reopen and after filling. Three
seconds of idle service did not change the reported availability. This is
one matched run, not a bound on ordinary unlink reclaim latency or a claim
about mirrored or clustered Pools.

The [mounted destroy-and-refill check](../../validation/local-dataset-identity/README.md#space-after-destroy)
also recreates the old name in the destroy arm and writes an equivalent new
filesystem in the keep arm. On Linux `6.8.0-147-generic`, a build from
`daa411509` with the local FUSE copy append fix synced 106,954,752 bytes in
each arm. The recreated filesystem had a new identity, and its witness and
the root control survived the fill. The capacity check failed as expected.

The current [Pool Runtime destroy path](../../crates/tidefs-pool-runtime/src/lib.rs)
removes the catalog entry, selected filesystem root, reclaim index, and
reservation in one publication. The mounted reclaim walker consumes the
queue of its own filesystem; it cannot take over a queue whose index the Pool
has dropped. The volume release walker does not understand filesystem
transaction and content edges. Named filesystem keys are derived hashes,
so listing raw keys cannot recover the owning dataset by prefix.

An instrumented Linux run on `8496b8fbc` confirmed both losses on the
development file-backed singleton. After a synced overwrite and close, the
detached filesystem had three payload records in the selected graph and a
paged reclaim index with 14 still-present object slots. After destruction and
reopen, the catalog and selected index reference were gone. All three
payload receipts, the unselected index itself, and all 14 slots still existed.
That fixture identifies two necessary sources of debt, not proof that they
cover all still-allocated lifetimes.

Trial: transfer the exact selected root and reclaim-queue references to the
Pool in the same selection that hides the name. The active root table is
joined one-to-one with the catalog; do not leave a mountable row under a
synthetic name. Use a distinct retired row kind in the existing fixed-width
root table for the detached reference. Decode it separately from active
roots, reject a matching active identity or a retained reservation, and keep
the selected reclaim index bound to that same identity. This changes neither
the number of root rows at destroy nor the native fixed-width offsets. The
shared native decoder must refuse this authority before it can serve or
rewrite such a root. Only enable the new destroy path on the ordinary
userspace singleton after its recovery path can resume the retirement.

The private port at `53eb4baca9` kept the retired root and selected queue
index across a Linux singleton checkpoint that pruned the old canonical
roots. The queue page and its queued object survived, and recreating the
name required a different identity. In the exported CLI, a failed selector
write kept the original name and payload readable. A failed export after
selection left the name absent with the retired root and queue index still
readable. These are I/O fault tests, not power cuts or a reuse result.
The root decoder refuses the retired authority on the native path, but that
check cannot substitute for excluding old writers before any Pool recovery
writes. The format is not enabled on `master`.

Pool Runtime owns the retired row and the selected progress. The filesystem
supplies verified retirement edges from the signed graph and existing queue.
The existing paged singleton walk checks the signed manifest in bounded turns
but accumulates keys and keeps its cursor only in memory. Use those checks,
not that protection set as a release plan. If a batch cannot authenticate the
next edge without an earlier manifest page, keep that page or select durable
handoff evidence before retiring it. The same applies to index pages and
dedup dependencies. Finish only after the graph and pre-existing queue are
accounted for. If the two references cannot account for older allocated births,
retain ownership for those births at publication; a raw key alone does not
identify the dataset or the object's incarnation.

The private port at `89a3f7e7d8` also reopened a selected one-object plan
after the deletion barrier but before cursor publication. It advanced the
cursor without another deletion and kept the retired root and sibling
object readable. A still-present subject must match both indexed record
sequences and the observed receipt. Rewriting identical receipt bytes into
a new record, or appending identical payload bytes without a new receipt,
refused without appending retirement records. The test supplies the subject
directly; it does not prove that the filesystem can discover and authorize
it, or that a writer can sync more data after destroy.

The private mounted-owner trial at `1e207fac6f` discovered two direct,
uncompressed chunks from the retired filesystem's signed inline manifest
after a writable singleton reopen. The file descriptor supplied each
chunk's receipt generation; its checksum covered the encoded chunk, not
just the plaintext. A third chunk with identical bytes and a newer receipt
was not selected. A second reopen confirmed both exact deletions and kept
the replacement, retired root, file descriptor, and control file readable.
This file-backed test exercises the mounted worker, not a FUSE refill run.
It leaves queue, metadata, dedup, and unqueued births pending.

The private LZ4 follow-up found exact ownership for another narrow case
without changing receipt format. A signed inline descriptor still binds
the encoded frame and receipt generation. The detached worker checks
those same identities, then expands only to the signed length (at most
256 KiB). Each wave charges the larger of framed reads and decoded bytes
per row within its existing 1 MiB budget. A reissued receipt still does
not inherit that authority. This does not discover untagged abandoned
writes and leaves Zstd and dedup redirects outside the trial.

A 257-chunk file showed that the original 256-row cutoff could reject a
valid inline envelope before checking any birth. The private follow-up
admits up to 512 rows, with separate encoded-size limits for the manifest
and descriptor. It keeps the 1 MiB wave budget and the same exact receipt
and owner-side witness checks. The larger fixture selected 256 subjects
and preserved the one renewed receipt. It also spent about 205 ms in a
single owner-held plan publication. Do not treat a larger cap as the path
to paged manifests: compare smaller independently funded publications
before retaining a much larger witness set.

The private partial-plan trial separates a drained batch from the end of
discovery. The selected retired root and reclaim index stay in custody.
Only a fully drained partial cursor can be replaced, using the same
retired root and index and ordinary funded publication. An exhausted
partial plan does not request the final reuse checkpoint. On owner loss,
finish any selected batch before discovering more from the retained
source. This trial has no durable scan position; it does not yet bound
repeated discovery or reclaim the superseded plan bodies. Those costs
belong in the worker comparison, not in claimed refill credit.

The worker comparison rejected restarting at the envelope after every
32-subject plan. It recovered a partially drained batch and retired the
same exact pairs as the single plan, but it examined nearly five times as
many entries and spent more total time publishing plans in both run
orders. The longest plan turn did not improve. Keep the single plan for
the bounded inline worker. Before adding another durable scan position,
separate authentication of a larger envelope from publication and test
which facts a bounded worker can retain across turns without rescanning.

The private paged-envelope check reads one quoted page per detached turn,
keeps no page bodies between turns, and does not reread pages for discovery.
It caps a paged manifest at 16,384 rows for duplicate detection and keeps
at most 512 descriptor and chunk rows for the existing plan. Nothing in
that projection can nominate a birth until the complete flat transcript
matches the signed root. Selection then rechecks the exact page witnesses
along with the root, index, descriptors and chunks. A changed last page
failed authentication; a byte-identical receipt renewal after the read
also refused selection. The on-disk follow-up confirmed the worker reads
and refuses a wrong final page even when it is the only indexed version
and its Store receipt is valid. It did not publish or advance the append
frontier. This is a bounded recovery test, not a way to complete arbitrary
large manifests or retire the envelope itself.

The follow-up at `78888d5a74` reads the root, signed envelope, descriptors,
and chunks outside the owner lock, in turns of one quoted record pair or
two for the envelope. Before selecting a plan, the worker compares the
retired root, queue index, and all observed record pairs under the owner.
Renewing a descriptor with identical bytes after discovery began left the
plan unselected and did not advance the append frontier. On a separate
unchanged image, the worker still retired exactly the two intended chunks
after reopen. Deletion and cursor publication still hold the owner lock.
Neither run measured FUSE refill or foreground latency.

The [FUSE owner-loss comparison](../../validation/local-dataset-identity/README.md#bounded-discovery-outside-the-owner-lock)
of the same binary gained no space at 30 seconds, idle or paced, but gained
11 MiB after 110 seconds idle. The current unit of discovery requires a
scheduler turn for every chunk. Even with no other filesystem maintenance
work, the intervening yield can return a non-preparing slice and incur the
500 ms maintenance interval. A 16 MiB file at the default 128 KiB grain
has 128 chunks. That source path can spend over a minute waiting between
reads; the refill totals alone do not measure where the time went.

Keep the owner-side validation of exact witnesses, but test bounded read
waves instead of shortening the global maintenance timer. Quote several
consecutive rows from the same signed descriptor under the owner, cap
both the pair count and the framed I/O per wave, then read without the
owner. Retain the same selected root, index and exact witness checks,
and the existing funded deletion and cursor transaction. Owner loss
discards unselected discovery only. No new on-disk state is needed for
this comparison. A wider wave uses more I/O before yielding on slow
members, so test stale witnesses and compare the same 30-second paced
window in both orders. Reject the change if it cannot add 8 MiB of
synced refill without a repeatable foreground p95 regression. Do not
relax the ownership or old-writer refusal requirements to meet that gate.

The [batched comparison](../../validation/local-dataset-identity/README.md#bounded-discovery-outside-the-owner-lock)
passed at 30 seconds idle and in one paced order, but the reverse paced
order returned no bytes beyond keep. The wider read wave is not enough
for release. Separate time spent waiting for discovery from time spent
waiting for funded cursor selection and for the allocator to reuse space
that the worker has already retired. Measure these boundaries on the same
paced fixture before increasing the wave or changing foreground policy.

The [timed pairs](../../validation/local-dataset-identity/README.md#bounded-discovery-outside-the-owner-lock)
put most discovery time between turns, not inside reads. They also show
that finishing the retirement cursor does not by itself increase append
credit. The reuse gain arrived during the write-pressure phase, after
observed maintenance checkpoints. Keep the durable cursor and physical
reuse as distinct outcomes. Before a further worker change, compare
keeping this best-effort schedule with an explicit bounded handoff from
selected retirement to the existing reuse path. Do not equate reported
retirement bytes with write credit, change shared placement geometry, or
relax the requirement to exclude incompatible writers before recovery.
The [foreground import test](recovered-ingest-drain.md#refuse-incompatible-writers-before-cleanup)
verified early refusal with a committed deletion pending on a file-backed
singleton. Native writer exclusion and guard installation are unproven.

For the first handoff trial, remember the selected Store inventory epoch
in the completed payload cursor. Offer one retaining checkpoint under
the idle owner if that epoch is still current, no write credit is held,
and the member and record history fit a fixed trial budget. An intervening
inventory selection makes the hint obsolete across reopen, even if it did
not improve usable capacity. This is a request to try, not a proof of
reclamation or a new source of omission authority. A no-fit leaves the
cursor and all other obligations intact and falls back to existing pressure
work. Do not select another Pool root merely to acknowledge the hint. The
extra replay and barriers could cost more than waiting for pressure, so
measure actual append credit and FUSE refill in both arm orders rather than
counting checkpoint bytes. Keep this trial format private.

The [handoff trial](../../validation/local-dataset-identity/README.md#bounded-discovery-outside-the-owner-lock)
proved the idle path can fund additional appends without repeating the
offer on the next import. Neither paced run reached the offer. Waiting
for the final cursor batch leaves reuse dependent on opportunities for
every intervening publication. The missing result is reliable progress
under foreground load, not a faster retaining checkpoint. Revisit how
the worker gets funded publication turns before widening the checkpoint
budget or changing the allocator. The trial does not close the ownership
and incompatible-writer requirements.

Test a continuation after a successful selected prefix. Keep one bounded
prefix per owner acquisition and yield to the ordinary reclaim lane and
foreground before the next prefix. That deliberate yield is not an empty
poll: if the ordinary lane has nothing runnable, use the existing short
planning wait rather than the ordinary half-second backoff. Rotate to the
next retired ID, wrapping in the same lookup when necessary. Do not retry
quickly on a dirty owner, refused funding, or an unsuccessful selection.
This changes dispatch, not reservation, verification, or on-disk authority.
If the paced pairs still cannot reach reusable space, or if continuing
causes a repeatable foreground p95 regression, do not increase its priority
or let it run on the foreground commit path.

The [continuation comparison](../../validation/local-dataset-identity/README.md#bounded-discovery-outside-the-owner-lock)
passed capacity in both orders but worsened foreground p95 in both. The
retaining checkpoint held the owner for 406–584 ms under paced writes,
compared with 30.5 ms in the earlier idle trial. Do not shorten the
schedule further. The next comparison needs to separate the cost of the
selected cursor batches from the cost of verifying and installing the
inventory. Keep verification and selection intact; a shorter turn must
not let a changed predecessor authorize reuse.

In both paced orders, [withholding the early checkpoint](../../validation/local-dataset-identity/README.md#bounded-discovery-outside-the-owner-lock)
still gained refill space and still raised foreground p95. The ordinary
pressure checkpoints followed the measured foreground window. Do not
make an early retaining checkpoint a prerequisite for the destroy path.
Isolate the capture and exact retirement transactions before moving the
checkpoint's validation outside the owner. Evaluate the number of durable
publications as well as their duration; smaller batches alone can increase
the number of foreground interruptions and barriers.

The [capture-only control](../../validation/local-dataset-identity/README.md#bounded-discovery-outside-the-owner-lock)
verified the same signed candidates without publishing a plan and did
not reproduce the p95 increase in either order. The next comparison
should count and time the owner-held transitions that follow capture:
plan selection, exact pair verification, durable handoff and cursor
selection. Preserve the delete-before-cursor replay rule if testing a
way to share an existing barrier. Do not trade away proof of exact absence
or add a foreground barrier to improve the idle result.

The [timed transaction](../../validation/local-dataset-identity/README.md#bounded-discovery-outside-the-owner-lock)
spent more time on the three durable handoff phases and cursor publication
than on verifying the exact pairs. This measures the cost of the selected
path, not its effect on p95; another arm missed plan selection entirely and
still saw higher p95. Compare the current per-object Prepared/Committed
handoff with using the already selected singleton plan as replay custody.
Before removing a barrier, show that partial deletion, a reissued receipt,
and a failed cursor publication cannot lose a live object or advance the
cursor. Keep multi-member handoff and foreground admission outside that trial.

The [cold split-pair check](../../validation/local-dataset-identity/README.md#bounded-discovery-outside-the-owner-lock)
rules out removing Prepared/Committed markers while keeping the current
retry rule: either split leaves the cursor unable to proceed, even if the
surviving frame is the original. A successor design needs proof that the
missing slot's exact birth was retired and that the survivor still has
the physical sequence selected by the plan. A byte-identical receipt is
not enough. A retaining inventory erased the missing birth's evidence in
all three split fixtures while preserving the surviving slot. Do not
use an absent slot or the latest inventory epoch as a substitute for that
proof. Carry the exact proof across inventory selection or avoid a split
by making the pair indivisible on replay. Prefer testing the latter against
a bounded retained proof before adding another durable index; the test must
cover torn records, reissued receipts and a cut before cursor selection.
Keep the existing barriers until one design passes those cuts.

Whole-pair omission through the existing singleton inventory selector
passed a Pool-level cut test without a new raw replay record. Cold read
selected all exact slots with the old selectors or a torn first copy,
and neither slot of any nominated pair with the first valid newer copy.
A reissued receipt refused selection. A subsequent Pool Runtime test
selected the inventory with a real pending cursor, reopened with that
cursor still pending, and advanced it once through the existing strict
absence path. It priced the successor, a cold receipt reservation, and
the retained filesystem's grant before selection. The tiny pair alone
could not grow the append window; the successful fixture also had an
already-retired trailing extent. The inventory path still needs disjoint
staging and adds member verification. On cold copies of one near-full
mounted image, it funded the same 16-subject cursor step as the handoff and
left more append credit. Reversing the run order reproduced the credit,
not the timing advantage. Before choosing it, compare owner hold time and
refill on the mounted path. The first pressure-gated trial made no
inventory attempt: one arm had no plan, and the other exhausted its plan
via the ordinary handoff before pressure. A matched mounted comparison
from an identical pending cursor did exercise selection. It reproduced
the immediate credit gain but not a refill gain in both orders, and the
first cursor step held the owner longer than the ordinary handoff in both.
Keep the existing handoff. Do not select an inventory per small prefix
for a transient credit increase. The remaining destroy work is to account
for the births this worker cannot yet nominate, not to charge them to an
inventory that happens to fit.

The [copy-sync control](../../validation/local-dataset-identity/README.md#bounded-discovery-outside-the-owner-lock)
separates the first retirement barrier from the cost of copying its member.
Syncing the copy before import cut the first cursor step from about one
second to under 50 ms in both orders. The slowest foreground file still
took about one second, after that cursor step had finished. Settle the
copy before comparing paths, and time the first foreground operation
separately before attributing its latency to retirement.
On pre-synced copies, most of that operation was `fsync` even when the
destroy worker did not retire a single subject. The remaining latency
cannot be attributed to destroy handoff alone.

An empty pending receipt index is not evidence that the retired row can be
removed. In the private singleton, the selected receipt frontier suppresses
still-live receipts already covered by a checkpoint. In the paired Linux
test at `2a6d2bab74`, selecting removal of the detached root, queue index,
and frontier made one such receipt pending again on cold reopen. Retiring
that exact receipt before selecting the same removal left no pending birth.
The same-named replacement stayed exact in both cases.

A private queue trial recovered two chunks from an earlier unlink without
treating the queue key as a birth. The selected queue nominated an older
root in the immediately preceding semantic generation. Its signed
manifest and descriptor bound the exact receipt generation of each
chunk; the current signed manifest did not name the chunks. A sole
byte-identical replacement with a newer receipt survived. Keep the queue
and both envelopes: this bounded trial does not account for arbitrary
predecessors, untagged writes outside the queue, or retained metadata.

A follow-up private trial replaced the generation search with an exact
edge in the queue index. The index adds 72 bytes: the displaced root's
generation and digest, and the successor's digest. Pool Runtime checks
both endpoints against the roots of the same publication, then selects
the index with the successor without a separate durability barrier. The
detached worker reads only the named predecessor. This covers one
transition: a queue rewrite may drop the edge, and an edge whose successor
is no longer selected gives no authority. Do not write this format on a
pool that older writers can open.

One unrelated file creation and sync after unlink was enough to replace
the edge while all three original chunk pairs and their queue rows were
still present. Cold destroy found no eligible pairs. The edge proves one
transition, not the lifetime of the debt. Keep exact birth evidence with
outstanding work rather than infer it from the most recent predecessor.

A bounded private alternative stores a certificate for each witnessed
direct chunk in the selected queue index. The filesystem issues it only
when a signed predecessor descriptor names the receipt generation, the
successor drops the chunk, and the queue records its decrement. Later
queue writes carry the certificate unchanged while the decrement remains.
The detached worker still checks the current signed graph, queue, and
exact payload and receipt. It does not need to walk old roots. This trial
adds 108 bytes per certified row, plus a two-byte count, and caps the
number of certificates at 128. It does not authorize reclaim for an
uncertified key or let the worker drop the retained queue or root.

The private maintenance publisher checks carried certificates against the
currently selected index before writing. It accepts a subset of those
exact bytes, not a certificate recovered from a historical index. This
separates maintenance from issuance; the semantic checkpoint path still
trusts the filesystem encoder to issue certificates correctly.

Keep the detached row and frontier until the worker can account for the
graph and queue and establish that no live receipt depends on that frontier.
Do not scan the whole member under the Pool owner to prove this. A bounded
completion mechanism needs evidence for covered births as well as pending
ones, or separate durable settlement state that survives removal of the
detached row. The latter would need its own bound and recovery rule. Test a
refused or interrupted final selection as well as a completed one: reopen
must keep the old custody or find no revived birth, and neither outcome may
change the replacement. The current worker does not select completion.

The private read-only reopen check at `dc3e6b0bff` counts covered receipt
slots during existing singleton validation, separately from pending ones.
It adds no scan and keeps only one count per observed frontier. It does not
validate graph coverage or handoff completion and provides no mutable proof
that a writer can use to drop custody.

Compared with precomputing the entire graph, this keeps extra destroy work
independent of file count beyond the existing admission checks, at the cost of
delaying reuse until the worker reaches a funded cut. Cheap systems need a
per-turn bound on both I/O and memory, not just a cap on deleted objects.
Large systems can verify independent bodies in parallel, but one Pool owner
still selects the durable progress. Compare time to usable bytes as well as
the time to hide the name; shortening only the latter does not beat OpenZFS.

[`OfflineFilesystemDestroy.v`](../../proofs/local-root/OfflineFilesystemDestroy.v)
models the debt transfer and batch selection. An unselected batch preserves
the preceding debt. A selected batch drops only a certified birth that is
no longer protected and has a durable handoff. The model assumes correct
enumeration and Store evidence; it does not prove either implementation.

Do not delete before catalog selection, build an unbounded object list in
the command, wait for a remount of the vanished dataset, or report debt as
reusable space. Refuse further mutation on uncertain selection until recovery
verifies which view won. Bound worker memory and owner hold time per batch,
and fund the next recovery stop before starting a batch.
Do not open a format that contains a required retirement entry from an
owner that cannot preserve it. Recreating the same name must allocate a
different identity; an old worker or receipt must never retire its bytes.

Start with an ordinary Linux FUSE singleton. Repeat the matched fill with
the same member size and data while cutting before and after the destroy
selector and during reclaim. A reopened selected destroy must let a new
writer sync capacity that the keep control cannot, without touching the
sibling or a same-named successor. A pre-selection cut must recover the
original filesystem and bytes. Also test a held snapshot, queued reclaim
debt, a corrupt retirement dependency, and pool pressure. Reject the design
if recovery loses debt, reports space before verified reuse, or requires a
catalog-wide inventory or adds a full retirement scan to the destroy turn.
Measure reclaim throughput and destroy latency against the current path and
OpenZFS before widening the supported modes.

First isolate the selection boundary: a cut before selection leaves the old
name and its exact bytes; a cut after selection leaves the name absent but the
exact retired root and index readable by the Pool owner. A fresh same-name
filesystem must get a different identity. This is custody evidence only, not a
reclaim pass. The mounted fill still has to sync additional data and preserve
the control and successor files before reporting any reuse.

A separate-barrier custody trial recorded only fresh receipt identities. On
reopen it retired abandoned receipts if the predecessor remained selected,
or retired only the marker if the exact typed successor was selected. It
could resume named writes without a priming write after funding its own
receipt-generation renewal. The marker trial is not a supported format.

Two matched Linux FUSE comparisons used one `63fc80b79`-based trial binary
and fresh 128 MiB regular-file Pools. Each arm synced 24 distinct 4 KiB files,
verified their contents after export and reopen, and synced a new named
file. All four arms then synced 116 MiB of refill writes before `ENOSPC`
and retained both witnesses. Control-first median fsync rose from 14.96 ms
without the marker to 23.23 ms with it. Marker-first medians were 33.58 ms
with the marker and 12.12 ms without it. These short runs measure the whole
trial, including prior-marker retirement, not one barrier or a general
latency bound. Do not enable that design.

A Linux fault fixture wrote two ordinary objects in one metadata batch,
then changed one byte in the earlier marker body without touching its
framing or any later bytes. Both tail replay and recovery from a selected
inventory kept the predecessor root, rejected a strict read of the marker,
and returned the later dependency with its exact receipt. A marker written
earlier in the same batch does not bind that receipt to its owner.

Test putting the ownership identity inside the receipt's integrity boundary
for fresh immutable named-filesystem metadata. Tie it to the dataset and
exact attempted typed root. That can avoid a separately durable marker and
let replay and inventory use the same verified receipt. This does not yet
establish how to enumerate or settle all pending receipts: test a bounded
way to find them without scanning ordinary objects on every checkpoint.
A selected successor must preserve all its exact dependencies. A corrupt
or unsupported ownership field must not be interpreted as an ordinary,
unowned receipt. Verify strict import, selected inventory, relocation, and
exact receipt replacement before enabling the format. Legacy births still
need separate accounting. Reject the design if it needs another foreground
barrier or fails the matched mounted latency and refill check.

The opt-in receipt-v4 prototype puts the dataset and attempted typed root
inside each fresh metadata receipt and uses the existing metadata sync. On
Linux FUSE, both data and namespace probes could read the checkpoints and
sync a new named file after cold reopen. Only the enabled arms contained v4
receipt bytes. Two matched comparisons used 24 synced 4 KiB files per arm
on fresh 128 MiB regular-file Pools. Median fsync times (control, v4) were
11.65 and 10.60 ms with control first, and 9.97 and 11.67 ms with v4 first.
All four arms synced 116 MiB of refill and preserved the witnesses. These
short runs show no consistent latency penalty, not a bound or a destroy
reclaim result.

Do not drop an owned birth just because its attempted root was selected.
The prototype has a hard 4,096-row discovery limit and retains the owner
on successful selection. To keep accepting writes, prove that each settled
birth is covered by the exact published manifest or reclaim queue, or keep
its debt. Initial create, payload and queue publication still use the old
paths. Legacy import and receipt relocation also remain unqualified.

A Linux file-backed singleton test at `a90675676d` synced a real overwrite's
payload through the Pool, then failed the filesystem checkpoint before root
selection. Cold reopen returned the predecessor's exact file. The attempted
descriptor and two chunks were still receipted but absent from the signed
manifest, selected reclaim queue, and owned-receipt index. The detached worker
retired a known descriptor and finished its scan, yet all three attempted
records survived the next reopen. This is a fault-injected ordering test,
not a power cut or evidence of physically reusable capacity.

Do not treat reaching the end of those three sources as proof of completion.
The next trial must account for fresh payload at the first barrier that can
make its receipt durable. At that point the filesystem root may not exist
yet. Test ownership keyed by the dataset and exact write birth; the later
root or queue can cover that birth, but must not clear other attempts. Reuse
the existing payload barrier rather than add a foreground sync or a whole-Pool
scan. Require bounded discovery on a small member and one selecting owner per
Pool; otherwise accumulated failed writes or concurrent writers can turn
bounded retirement into unbounded work. Do not infer the ownership of old
unindexed records from the raw key or widen this to mapped placement.

Repeat the cut with the same committed predecessor, both before and after
selection. Before selection, exact candidates must survive restart without
authorizing retirement of the predecessor. After selection, each settled
receipt must be accounted for by the new graph or queue before it leaves
the pending index. Preserve a same-named replacement in both cases. Reject
the mechanism if a receipt becomes durable without custody, a retry can
settle the wrong birth, or the mounted refill and latency gate below fails.

The opt-in checkpoint settles covered full-file overwrite receipts with the
existing selector, without a separate progress record (`85a5fd1909`,
`29e64dcb62`). It checks one page of at most 16 pending payload pairs, each
with a 256 KiB payload bound, against the signed successor and requires each
chunk's receipt generation to match its descriptor. If any pending row is
unaccounted for, the frontier does not advance. On Linux, a later checkpoint
successfully published an unrelated file but left a failed overwrite's three
exact receipts pending. This leaves an active filesystem's abandoned attempts
unresolved: they can block frontier progress until exact retirement. The
bounded reads also need a mounted latency check before any enablement.

The trial's `replace_content` path is not a Linux FUSE timing carrier.
The adapter rejects collapse and insert; both returned `EOPNOTSUPP` on a
file-backed named mount without changing the file. Ordinary `pwrite` and
`fsync` reopened with exact new bytes but bypassed the trial. Do not enable
those modes to benchmark it. To qualify mounted reuse, first prove receipt
ownership at the existing ordinary writeback payload barrier. Keep the
owner that selects the current root and queue, and account for a durable
intent before considering its payload abandoned. Require an observable
owned birth on the mounted path before comparing latency or refill below.

##### Account for the births that still need a historical envelope

At private revision `d9816a0dae`, the old attempt still had four covered
receipts after the exact queued inode retired. The detached transaction
independently authenticated two of them; the other two were the old manifest
and superblock. The attempted-root tag says where the birth came from, not
whether the old envelope is still its only evidence. Conversely, an older
manifest only describes the records it signed. It cannot prove that no
other payload, metadata, or interrupted handoff needs that envelope.

Test a resumable receipt census before adding a new index format. Use the
singleton's exact receipt-key range, not a scan of payloads. Take a short
member pin to copy one bounded batch of receipt locations, release the
index lock before reading bodies, and drop the pin before taking the Pool
owner. Start with one batch of at most 16 slots and a separate byte limit
per turn, using the existing worker budget. For the first trial, track only
one detached identity and one historical attempt. Classify each exact birth
as an envelope record, independently authenticated by the detached root,
or unresolved. Unknown roles, missing authority, unreadable slots, and
unfinished handoffs are unresolved. Keep only a cursor and counts, not a
roster-sized set of keys. Compare the completed census with the existing
read-only fixture inspection. The census alone cannot authorize deletion.

A future handoff also needs a closed birth domain: no writer, replay, or
relocation can add a birth for the detached identity behind the cursor.
Prove that from admission or invalidate the census on a relevant change.
Unrelated appends must not restart it indefinitely. A same-key replacement
is a different birth; a raw relocation may require a new pin or restart,
even if the receipt is unchanged. At handoff, recheck the selected detached
root, queue, and envelope births under the Pool owner. A covered count of
zero does not establish absence of pending handoffs or of legacy, untagged
debt. Keep the frontier and detached row selected until those obligations
are independently accounted for. After owner loss, restart the census
from the selected state; do not persist a partial cursor as proof.

This trial adds no foreground barrier or per-write reverse index, but total
work is linear in the Pool's current receipt slots. That is a poor trade if
paid once per historical attempt. Do not adopt repeated walks; if one small
pass cannot progress under paced writes or stays too expensive on a nearly
full member, test an owner-keyed summary maintained at existing receipt and
inventory barriers instead. That alternative must charge its bytes and
memory and preserve exact ownership on replay. A forever-retained frontier
is not completion, and neither path changes append geometry or grants space.

On the existing Linux FUSE owner-loss pair, the census must agree with the
read-only inspection and keep the replacement exact. Insert an extra
same-attempt receipt outside the historical manifest and cut after a partial
pass; neither case may authorize envelope retirement. Exercise unrelated
foreground writes and a stale receipt replacement before any handoff test.
Only pursue completion if that trial also fits the per-turn budget. A later
delivery still needs the matched refill and foreground p95 gate below.

The private mounted diagnostic rechecked the exact selected root, queue
index, and envelope and observed unrelated selections without restarting.
But appends extended the receipt range: the two paced runs visited roughly
1,700–1,900 slots rather than the idle fixture's 87. The short deadline
failed twice; a longer observation also found a page over the 10 ms budget.
Do not use the census to release envelopes. Compare an owner-keyed summary
that counts unresolved births and changes with the receipt at the existing
barriers. A per-dataset total alone cannot identify which attempt still
needs its envelope. Price the added append bytes, memory, and replay work
before choosing how much detail to keep. Keep the existing retirement and
placement rules unchanged during that comparison.

The read-only singleton trial groups tagged receipts by dataset and
attempt during the existing validated import pass. The selected frontier
splits covered from pending receipts; neither count classifies envelope
dependencies. The summary needs no extra member reads or append records.
It discards the whole result on overflow and reports no total while a
handoff is pending. This tests reconstruction, not live maintenance.
Before testing a live handoff, show that adding a verified birth and
retiring that exact birth update the same attempt at the existing
barriers. A handoff whose receipt is already absent on replay must not
subtract a second time. Compare both routes with the same closed receipt
inventory, including reuse of the same key with identical bytes.

The strict singleton Pool trial passed these count checks without adding
an on-disk record or barrier. It maintains only the total while writable;
the covered/pending split is an observation at read-only import. Raw
mutation, inventory change, and general owned cleanup make the trial
summary unavailable. Ordinary singleton FUSE create and sync used the
full-root fallback in the paced fixtures and did not hit those boundaries.
Do not extend this result to replay or near-full relocation. For the next
comparison, read the bounded historical and selected evidence off-owner,
then match exact current receipts to those roles and compare the number
of distinct matches with the total for that attempt. A mismatch or an
unavailable summary must leave the envelope in place. Keep the queue,
untagged debt and pending handoff checks separate: a matching tagged
count cannot settle any of them.

The private bounded comparison matched distinct current births for the
tagged attempt on both Linux FUSE copies. The extra-birth control still
needed its envelope. Treat this as a bounded diagnostic for small inline
manifests, not a release rule: it checks the queue index reference, not
whether the queue still names an object that needs historical authority.
Next, prove coverage for the exact selected queue pages and legacy
untagged births independently of the tagged counts. Keep the envelopes
selected if either check is incomplete or the member inventory has moved.

The closed Linux queue probe verifies page length, digest, and row encoding
against the selected index. Restoring an absent inode with identical bytes
but no owner tag left the tagged census unchanged. The queue still named
that inode, and only the old manifest authenticated it among the two
checked roots. A complete queue walk is not a settled queue: preserve the
envelope while any row is unclassified. Before attempting release, account
for unqueued legacy births separately and revalidate the exact queue page
and receipt identities under the owner.

On both closed singleton fixtures, the selected page nominated an older
untagged root. Its authenticated manifest accounted for the other four
previously unknown records. A valid Pool receipt over changed manifest
bytes did not establish historical authority: the probe left all five
unknown. This locates historical dependencies without a Pool-wide scan;
it does not establish that the queue contains every dependent or that
any named birth can be retired.

The untagged owner-loss cut also left one descriptor and two chunks
outside the selected queue and the three checked manifests. The fixture
could verify them only because it recorded their keys before destroy.
Closing the historical-envelope checks would not discover those writes.
For new writes, record ownership no later than the first durable receipt;
do not make discovery depend on selecting the attempted filesystem root.
For existing untagged media, keep this debt unresolved unless a separate
path supplies exact birth and exclusion evidence.

Do not use the historical root's current receipt generation as that
evidence. The inode can have a higher generation than the root, and
same-byte rewrites of both can reverse the order without changing their
signed bytes or the selected queue. A check at handoff can detect a change
since observation, but it cannot tell which birth the historical selection
covered. Establish that binding independently of those mutable receipts
before starting a legacy handoff.

A member record frontier is a cutoff, not an ownership record. In the
private Linux singleton probe `e153735290`, an early receipt-selected
Pool root's cutoff distinguished the original payload and receipt records
from a later same-byte rewrite. A later selected root named the identical
typed filesystem root and reclaim index, but its cutoff included the
rewrite. Even the early cutoff included an unqueued write. After destroy,
the ordinary named inventory checkpoint removed both historical selections;
the queued and unqueued objects were still readable after cold reopen.
Do not use the latest cutoff in place of exact birth evidence, or rely on
ordinary ancestry surviving long enough for a detached worker to use it.

The private trial now routes leaf-only batches through the same admission
and receipt construction as its other owned payload writes. That closes
one entry point without a new record or barrier. The wire is still not a
stock format: require compatible import admission before emitting it, and
include the additional 80 bytes per new receipt in append and recovery
budgets. Do not copy the trial's narrow writer eligibility as proof that
all ordinary data paths are covered.

The Linux mounted admission test found that a valid unmarked primary can
hide a marked backup from a stock importer. With both copies marked, or
either marked copy as the sole survivor, the same importer refused before
opening the filesystem. Do not emit owned receipts after marking only one
copy. Before enabling the format, establish that every selectable label
copy requires it, verify both copies before the first receipt, and test
every interruption and single-copy loss on the mounted import path. A
refusal from the receipt decoder is not evidence that the admission fence
worked.

The Linux regular-file fixture uses the [ordered label publication and
exact retry rules](recovered-ingest-drain.md#refuse-incompatible-writers-before-cleanup).
On retry, a matching backup may contain bytes from a write whose sync did
not return. Sync and verify it on the retained handle before touching the
primary. After the primary's sync, verify both copies before reporting
completion. An exact label pair does not authenticate the filesystem root,
authorize receipt emission, or prove exclusion of native writers.

#### Measure detached reclaim before moving it into writer admission

The [paced FUSE comparisons](../../validation/local-dataset-identity/README.md#space-after-destroy)
show why timely reuse and foreground latency need separate checks. The
opt-in worker recovered 16 MiB of extra refill capacity in three pairs.
Moving candidate reads off-owner lost that gain in one pair. Trying the
handoff on the same turn still recovered only 3 MiB in both orders. These
runs do not show whether the worker missed a clean opportunity, refused an
unfunded deletion, or retired the objects without reclaiming their spans.

The trial worker at `fa899b0782` uses a scratch cursor over the selected
detached root and queue. `MountedIdleReclaim` yields to mounted work between
turns. `try_retire_detached_filesystem_data` checks the exact births and
prices Prepared, Committed, and raw retirement before appending. A
completed handoff removes the objects from the live index. The subsequent
raw inventory checkpoint makes the retired space available for reuse. A
count of deleted objects is not a count of writable bytes.

First distinguish those stops with the existing 128 MiB owner-loss fixture.
Count clean opportunities, exact durable handoffs, and completed inventory
checkpoints that return space. Separate the paced window from refill.
Include a held-read or unfunded refusal and verify it advances neither
retirement nor the writer's admission. Compare the same build with and
without detached work before using latency to select a mechanism. Do not
change lock timing or the batch budget in this diagnostic.

Keep idle-only service as the control. If a funded handoff is waiting for
service, test one bounded request to the same worker at a clean capacity
refusal, before any new dirty data or claim. The request would be a hint,
not a grant: no full manifest read or scan on that path, no new allocator,
and no retry unless the installed checkpoint creates space and ordinary
admission succeeds again. Keep the existing worker as the sole cursor
owner. Do not extend the mounted writer hook while the stock singleton
admission work owns it. If the measured limit is append runway or inventory
installation rather than service, fix that limit instead; requesting the
same unfunded batch earlier does not make it safe.

A small Pool must not spend the reserve needed by older grants or block a
writer behind a scan. Under many writers, coalesce requests to one Pool
worker rather than creating one reclaim attempt per writer. A refused
request leaves the selected debt intact. A cut after either handoff barrier
must replay the same birth; uncertainty still fences mutation. This proposal
changes neither the on-disk format nor the compatibility requirements.

Reject a candidate if foreground writes bypass ordinary admission, if a
clean refusal advances debt, or if any cut loses the old or replacement
identity. For the matched Linux singleton fixture require at least 8 MiB
of extra synced refill in both orders, with exact witnesses and no
repeatable foreground p95 regression, including the first retry at pressure.
This screens a trial; production qualification still needs the applicable
performance comparisons and format admission. Leave the behavior off when
that evidence is missing.

#### Fund reclaim to the next safe stop

Reclaim can consume the last space it needs to record a deletion. Quote
through the next point where the selected state is safe to replay and all
older grants are still payable. A smaller batch is useful only if it can
reach such a point. Use the same rule for a volume retirement and a file
handoff. The cost and the evidence of completion differ.

At `14c49312d` the [mounted drain](../../crates/tidefs-local-filesystem/src/lib.rs) has
two queue writes with different consequences. A serial deletion can change
a deduplication count and enqueue the canonical key. The ordering sync
in `persist_local_reclaim_queue(true)` must cover the handoff while the old
entries remain. Only then can `forget_completed_reclaim_entries` remove the
originals. A refused removal can leave an exact replayable queue. A missed
handoff cannot be treated as a redundant removal.

For each member and resource, price the ordered steps backwards. Start
with the surviving [publication budget](../../proofs/local-root/PublicationBudget.v)
at the stop. Each step has three numbers:

- `peak`: total required before the step, including sibling protection,
  transient space, the debit and every losing outcome with its recovery.
- `debit`: new occupancy on the verified forward path.
- `give`: a lower bound on space the allocator can actually reuse after
  verification. Use zero for a deletion that leaves a pin or only creates
  future checkpoint work. Do not spend a return on a different member.

```text
need(step, after) = max(peak, debit + after - give)
```

Use checked addition and subtract down to zero. For example, keep four
units for other writers. Deletion appends two units. Publishing its handoff
appends three more, then makes six reusable. Although this gains one unit,
the plan needs nine to start. With eight, starting deletion would leave six
when publication needs seven. Decline the plan **before** deletion.

[ReclaimRunway.v](../../proofs/local-root/ReclaimRunway.v) checks the
backward price against forward execution and the surviving grant budget.
It also checks an ordered merge: for adjacent segments `a` then `b`, use
`need(a, b.peak)` as the combined peak and sum their debits and returns.
Fold a short plan directly. For many repeated edits to a stable plan, cache
these three numbers per coordinate in an ordered tree. A changed leaf costs
one path, unless it changes later prices. Invalidate those too. Never sort
steps by their returns. The proof assumes a fixed order and correct costs,
not range availability, replay safety or eventual progress.

At admission, require **one plan** to fit every coordinate on the same
verified view. Hold its budget through the stop. Do not count sibling
claims twice. If mandatory maintenance is the only way to spend a grant,
reserve its cost when making the grant, not when the last write arrives.

| Observation | Action |
| --- | --- |
| Optional proposal refused before any effect since a verified stop | Keep the exact old queue and balances. Report zero new progress. Resume other funded work. Retry after a relevant change in space, pins or plan, not on every write. |
| Earlier handoff verified, optional removal refused before writing | Apply the [replay check](../../proofs/local-root/DeferredInlineQueueCleanup.v) at that stop. Account for the handoff once. Do not credit removal or repeat a refcount change. |
| Started operation with uncertain result, incomplete handoff or missing required receipt | Preserve debt and the original error. Fence the affected writer and reconcile before reuse. An `ENOSPC` label alone never establishes a clean refusal. |

The [mixed grant runs](../PRODUCT_BACKLOG.md#mixed-file-grants-after-mirror-rebuild)
at `01d65ff7` reported no space during healthy reclaim and a missing receipt
after replacement. Neither identifies the failed step. Compare the first
failed phase with and without the new plan on identical starting images.
Check the second cut before comparing usable refill and sync latency. Reject
the plan if it protects grants only by starving turnover or strands more
space each cycle. On a small host cap the batch and planning memory. With
many writers measure time waiting for the common publisher. Faster price
lookups do not help if each deletion still holds it across device I/O.

#### Keep the next sync payable between reclaim steps

**Price what the next writer must leave, not just what it writes.** At
`71309142a`, [Runtime](../../crates/tidefs-pool-runtime/src/lib.rs) adds
`file_conversion_workspace` to the file frames when a volume claim grows
and again in `publish_volume_writeback`. The protected queue publisher
uses `held_administrative_payload_bytes`: the pending writer budget plus the framed
file floor, without that workspace term. The [claim check](../../crates/tidefs-pool-runtime/src/pending_payload.rs)
at flush compares the writer and its peers with available credit. It is
not the protected publication check. In the [delayed mirror run](../../validation/local-volume-snapshot-identity/README.md#check-the-delayed-flush-budget-at-each-receipt),
one fewer queue entry left only 576 bytes above the volume path's floor.
This establishes a shortfall for that plan, not a trace of its execution.

**Design target.** Runtime owns one price for the work surviving each
point where control can pass to another writer. Include what a pending
sync must protect on each required member. Count shared conversion space
once where exclusion is proved. Do not copy the volume formula into FUSE,
or sum a fresh copy of the same workspace for every pending volume. Keep
the existing grant and dirty claims until verified settlement. A replacement
plan may lower the price only if it can still finish those obligations.
Use the [shared conversion calculation](#share-one-conversion-window-across-file-grants)
when the remaining grants can change before the sync.

The unchanged-grant queue publisher now includes that workspace while any
volume root claim is held. [UnchangedGrant.keeps_pending_volume](../../proofs/local-root/ReclaimRunway.v)
checks the no-return case on each member. The [mounted pressure replay](../../validation/local-volume-snapshot-identity/README.md#queue-pressure-before-a-named-flush)
checks the queue selection and subsequent ublk FLUSH, not the preceding
deletion.

The earlier raw deletion handoff has a separate stop. Runtime deducts the
held payload, selected file grants and their shared conversion workspace
from the smallest member's credit after reserving the pending root turns.
Pool admits only a prefix whose full framed append cost fits: the exact
object-by-object retirements on a singleton, or the prepared, committed
and retirement stages on both mirror members. None of those records
immediately creates reusable space. A declined object stays queued;
neither plain retirement nor dedup refcount maintenance can take the
unfunded serial fallback while a writer holds credit. If the remaining
queue is still inline, publish through the funded indexed checkpoint
instead of rewriting mutable inline state.
[RawRetirement.member_prefix](../../proofs/local-root/ReclaimRunway.v)
checks the space bound on one member and `RawRetirement.every_prefix`
checks both members of a mirror, given valid member prices. Partial I/O
still requires normal recovery.

Take each [ordered step](#fund-reclaim-to-the-next-safe-stop) and its
surviving budget `floor`. Before the first effect replace the step's
peak with `max(peak, debit, debit + floor - give)`, subtracting down to
zero. Fold the guarded steps in order with zero additional demand at the
end. This prices the option to stop **or** continue, not both at once.
After servicing a sync, revalidate and reprice before continuing. Where
interruption is unsafe, price the entire indivisible handoff including
all failure cuts. Do not turn a receipt offset into a scheduling point.

[Interruptible.every_stop and skip_prefix](../../proofs/local-root/ReclaimRunway.v)
check this test for fixed costs and verified returns. Scan short plans.
For repeated queries on a long stable plan, use a balanced tree of ordered
summaries to find the first short step. Skip a passing subtree by adding its
returns and subtracting its debits **as a net change**. Gross debits may
exceed starting space. Use checked arithmetic. This takes one path per
coordinate, not a scan of all steps. Rebuild invalidated prices or scan
again if later obligations depend on the edit. The proof does not establish
the Rust prices, legal interruption points or a usable placement.

Try grouping completed removals with the next funded root only where
the old queue remains safe to replay. Preserve required handoff syncs.
Bound the wait and pay for a separate finish if the writer stops. If
neither plan fits, skip optional work before deletion and run the already
funded [turnover plan](#drain-accepted-writes-before-the-inventory-scan).
Compare both sync orders, cuts around queue selection, full grant spend,
sync tails, export and cold reads at equal durability. Reject a lower
root count that delays required reclaim or still strands a writer.

#### Share one conversion window across file grants

**Price both outcomes before changing the grant.** A file sync can spend
the last grant and need no further relocation space. If the old root wins,
the same file still owns the grant. A waiting volume has to work in either
case. Holding the workspace for the new balance alone can strand it. Adding
the largest workspace to the largest write can reject a grant that fits.

At `3f59c3909`, [Pool](../../crates/tidefs-local-object-store/src/pool/mod.rs)
prices one relocation on the eligible raw layouts as the smaller of the
remaining unwritten bytes and 8 MiB. On each required member, use the
following calculation **only** for a proven bound of the form
`min(cap, sum of demands)`. Prove that the users share one window and
that it can be reused in time, including on recovery. Concurrent copies
need separate funding. Keep [grant backing](#price-the-shape-of-an-unwritten-range),
stranded bytes and all other costs outside the cap. A byte count alone
does not establish the bound or find the window.

Pool Runtime should compute two [publication budgets](#budget-the-losing-outcome-too)
over the **same** rows and cuts. Deduct backing for idle grants once from
available capacity. Let `P` be their uncapped workspace demand. Move a
grant's backing and demand into its converting row together. Keep the
original backing until the owner accepts this replacement in one step.

```text
A = charge without the conversion window
B = charge with each cut's uncapped conversion demand added to its cost
quote(P) = min(A + cap, B + P)
```

For any cut costing `b` with demand `d`, `A` covers `b` and `B` covers
`b + d`. Both sides therefore cover `b + min(cap, P + d)`. Apply the
minimum once per member, never per writer or subtree. A volume adds its
publication cost to both prices and no conversion demand. Keep both
summaries even when one is cheaper. On selection, deduct the winning
row's consumption and continuing backing, remove that row, and add only
its surviving demand to `P`. On uncertain selection keep both outcomes
funded and fence further spending. Rebuild from selected obligations at
import. A change to peers' prices requires a new joint admission.

**If the quote is too high**, reserve the next exclusive turn before using
this tighter test. Do not start staging while waiting. For a live peak
costing `c` with demand `d`, use the
peers' sums of bases `a` and `b` from the two budgets. Take the largest
of these three requirements:

```text
during the turn: c + min(a + cap, b + P + d)
old root wins:   old consumption and backing + peers.quote(P + old demand)
new root wins:   new consumption and backing + peers.quote(P + new demand)
```

Cover every live peak and exit, including cancellation. Other writers
cannot use their exclusive extras during this turn. Restore their full
quote before handing back control. If the owner cannot enforce that order,
keep the ordinary quote. Never rely on this optimization to finish an
earlier promise.

For example, with cap 2 and no peers, the live peak and old root each cost
4 with demand 4. The new root costs 6 with demand 0. The ordinary quote is
`min(6 + 2, 8) = 8`, but the turn and both exits fit in 6. A failed upper
bound is not proof of `ENOSPC`.

[PublicationBudget.v](../../proofs/local-root/PublicationBudget.v) checks
coverage and handoff for either outcome (`Conversion.covers`, `handoff`).
The tighter test covers the turn and both exits without increasing the
bound (`split_safe`, `refine`). These results assume sound inputs. They
do not establish the Rust prices. Use [the same flat or tree ledger](#bound-the-cost-of-checking-other-writers)
with two pairs of sums and maxima. Cache neither a capped subtotal nor an
individual writer's share of the window. Compare at the same revision,
including the last partial grant, before switching representations.

#### Reserve whole groups before splitting them

**A shorter queue is not an allocator return.** In the [delayed FLUSH
run](../../validation/local-volume-snapshot-identity/README.md#measure-what-the-queue-removals-return),
1,039 removals retired 30,053,075 bytes per member. The append position
advanced 14,705,391 bytes over those intervals. Even granting immediate
reuse of those old frames, only 13,975,552 bytes fell inside whole aligned
16 KiB groups. Counting every retired byte would predict a surplus where
that shape alone would not even cover the advance.

Report entries cleared, births retired, append space spent and newly
allocatable ranges separately. Count zero `give` for a hole in the active
replay prefix. Under the [proposed allocator](#replace-the-raw-allocators-full-inventory-turnover),
credit a range only after selecting the new allocation view, checking
predecessors and pins, and excluding recovery space and other reservations.
If the next sync needs contiguous control space, a payload hole cannot
pay for it. Keep mandatory retirement funded even when it returns nothing.

For two nested physical sizes on one member, divide space into fixed
aligned groups of `k` cells each. A small allocation takes one cell, a
large allocation one whole group. Count `C` eligible cells, **including**
those in the `W` wholly free groups. After pricing framing and receipts,
`s` small and `l` large allocations fit exactly when

```text
l <= W    and    s + k × l <= C
```

These are two constraints on the same space, not two balances to add.
When a large write arrives, take a whole group. For a small write prefer
an incomplete group. Split a whole group only if `W > l` before the split.
The first cell taken there consumes one cell and one whole-group option.
Returning the last missing cell restores both. Recompute the before/after
counts once per touched group, even when several releases complete it.
Quote both constraints at every [safe stop](#keep-the-next-sync-payable-between-reclaim-steps).
[AlignedReturn.exact and spend_small](../../proofs/local-root/ReclaimRunway.v)
check the two-size rule and the choice of cell, assuming interchangeable
cells and disjoint groups. They don't prove the masks or placement policy.

Store can count both from a few sorted runs. Coalesce adjacent eligible
ranges before rounding. When scans dominate, use the [regional bitmaps](adaptive-storage.md)
with groups wholly inside regions. Keep masks for partial groups and
counts above them. Finding either kind of group or updating one takes a
tree path plus the local mask work. Build from the same pinned view, check
both counts and reservations before switching, and fall back to the exact
run walk on a stale summary. Never drop a held range on a switch.

Pool must still reserve a **single assignment** on every required member
under the dataset policy. Do not combine a large-slot assignment on one
mirror pair with a small-slot calculation that assumes it remains free.
For other alignments, multiple placement classes or a bounded scatter
plan, verify actual disjoint ranges and costs. Neither FUSE nor ublk can
infer physical sizes from the caller's write length.

#### Let writes pass a due checkpoint without starving it

At `29a174f2f` the [mounted volume backend](../../apps/tidefs-block-volume-adapter-daemon/src/storage_backend.rs)
holds the owner while [the pre-write check](../../crates/tidefs-local-filesystem/src/lib.rs)
can run up to eight reclaim slices with `Duration::MAX` on a complete
mirror. Eight calls do not bound elapsed time. The [mixed trace](../../validation/sustained-mirror-zvol/README.md#foreground-checkpoint-during-the-volume-tail)
put 198.339 of 203.208 seconds of tail `pwrite` time inside this check.
It does not show how much work can move off the write path. Waiting for
idle time instead can exhaust the append tail under continuous writes.

**Design target.** Give the Pool owner one preparation target and a
finite number of rounds. In each round allow at most one bounded group
of file and volume edits **together**, then give the existing worker
enough service to finish the target or meet the round's minimum. Do not
wait for a group to fill. Before admitting the next group, verify how
much work survived, not just how many records the worker visited.

For `work` units left, bound the units each group adds or invalidates
by `redo`. Guarantee `service` units per round unless preparation finishes
first. Use comparable units on the same queue, such as verified ranges
of bounded size. For each member and other constrained resource, reserve
`finish` for the [ordered plan to a safe stop](#fund-reclaim-to-the-next-safe-stop)
including outstanding promises. Bound the additional peak of a group and
its preparation by `cost`, including abandoned copies and new promises.
Count no speculative returns. Check one common round count `r`:

```text
work <= r * max(0, service - redo)       for each preparation queue
r * cost + finish <= free              for each resource
```

Choose the smallest `r` meeting all work bounds by rounding up and
taking the maximum. Use checked arithmetic. Seven units left with five
serviced and two invalidated per round need three rounds. If each round
costs two and the final plan needs nine, thirteen free units cannot fund
that schedule; fifteen can. [ReclaimRunway.v](../../proofs/local-root/ReclaimRunway.v)
checks both directions for these uniform bounds (`Checkpoint.window_exact`).
It assumes a fixed finish plan valid at every prefix. It proves neither
device service nor a wall-clock deadline.

Start with one group at a time under the existing owner. Pin immutable
inputs before releasing the guard for preparation. Recheck the version,
read pins, placement and outstanding claims before any handoff. Preserve
read withdrawal and the selection barriers. Once ready, seal the plan
against invalidation and schedule its funded finish even if writes stop.
Never reopen the round count on a new arrival. Share one worker budget
across members: do not promise its full rate to each. Checking cached
bounds takes one pass over affected queues and resources, not the fleet.

If the group is too large, shrink it. If each edit restarts the whole
walk, a required queue is blocked or the promised progress fails, close
admission to conflicting work. Drain older promises and run the funded
maintenance turn without new invalidations. Keep unrelated reads runnable.
No idle-time estimate or worker count supplies a positive lower bound.
On loss of authority or uncertain effects, fence and reconcile instead.

Repeat the mixed comparison with the same guards, snapshots and clone.
Force a stalled member and a restart at the last preparation step. Record
retained work, discarded work, actual returns, owner hold time, both
streams' p95 and time through export and cold reads. Reject a shorter
write tail that moves the stall to sync or export, loses usable capacity,
or leaves the next checkpoint further behind. Cut before and after the
final selection and check all acknowledged data on reopen.

#### Start standalone volume retirement before the history cap

Small synced writes can fill the canonical root and receipt histories before
append-byte pressure calls the retirement scanner. On a 64 MiB singleton
with ext4 over ublk, the first traced attempt saw 3,895 births in each
history against a 1,024-birth scan limit. The resulting retaining attempt
could not retire those births. Eventually a 2.61 MB inventory had only
2.08 MB of safe staging and ext4 aborted its journal on a lower write.

For ordinary standalone ublk on a singleton or complete mirror, use the
same early window and retry spacing as the mounted mirror: start at 896
births in the longest root or receipt history, never scan more than 1,024,
and wait for 32 more births after a failed attempt on the same inventory.
On a mirror, the existing early path must plan valid successors on both
members before writing either inventory. Keep the existing byte pressure
path for large writes. The hint is constant work in the history length.
Only the complete authenticated scan can nominate an omission. The Store
still verifies the exact current root, disjoint staging, a funded successor
window, and the same ordered selectors. An early attempt does not authorize
reuse, and does not change the result of a failed or incomplete scan.
Dirty payload, semantic pins and in-flight reads keep their existing
protections. No format, receipt limit, or mounted-owner policy changes.

[NamedVolumeBirthPressure.v](../../proofs/local-root/NamedVolumeBirthPressure.v)
checks the hint and retry boundary and models preservation of the live set
under the supplied scan, funding and selection conditions. It does not
prove the physical placement or device barriers. The
[ublk ext4 gate](../../validation/ublk-to-native/README.md#sustain-mounted-ext4-on-ordinary-ublk)
checks the mounted write, journal recovery and retained snapshot.

#### Check mounted singleton named writes before the history cap

The shared FUSE owner can reach the same failure for different workloads.
In a 64 MiB singleton KVM guest, sustained ext4 `fsync` on a named volume
built 4,818 root and receipt births before the first attempted scan. That
is above the 1,024 limit. The earlier mounted FUSE-only copy/refill trace
peaked below 300; this is not a remedy for that capacity problem.

At the mounted volume's existing pre-write maintenance entry, check the
same 896–1,024 birth window and 32-birth retry spacing as standalone. A
singleton with a dirty append claim or a durable file reservation cannot
take this early turn. The filesystem owner must still be quiescent and
uses its existing bounded maintenance walk, including cached-reader
withdrawal. Check the same pressure again when choosing the planner;
standalone, mounted mirrors, byte-pressure admission and file-only
maintenance do not change. No new flush of dirty data is required just
for the count. The exact publication path still owns eligibility to omit
anything: authenticated ancestry, selected/held graphs, disjoint funded
staging, and durable selection. An early hint is not a space grant or a
promise of progress when an owner cannot settle.

Live volume resize can add a canonical birth without entering named
block-write admission. On the same quiescent singleton, validate the
resize before trying bounded named retirement with no file nominations.
Then revalidate and publish under the same owner. An invalid resize
cannot trigger retirement; an uncertain checkpoint fences the owner
before any resize publication. The bounded turn may defer if the
existing scan or placement cannot settle. It is not a new space grant.

#### Retire named history while staging remains funded

A whole successor staged at the failing near-full frontier cannot fit:
after excluding the old replay prefix and its stop, only 17,526,784
aligned bytes remain. The next append requires 17,547,883 bytes
**before** placing the inventory. Earlier selection that retains the entire serial
history only postpones exhaustion. A fixed per-volume reduction in usable
capacity neither reuses discard bytes nor generalizes to a shared Pool.

Try the existing authenticated named-retirement inventory before the
serial member uses its last staging space. Do not select an inventory
that only keeps history. A first handoff that removes old births may
charge the size of its actual aligned descriptor and inventory against
the old append window, but must keep the entire grant, recovery reserve,
and a complete bounded next selecting publication. The debit is allowed
only at the first serial-to-inventory switch; later turns must not shrink
the old append window. Already released old records cannot pay for writes
before that switch. Price the whole forward window before moving any bytes.

The runtime chooses the quiesced named turn and supplies the backing
floor. The Pool uses its verified predecessor and complete reachability
scan, including snapshots and pins. Store makes the exact disjoint
placement and applies both the maximum setup debit and absolute floor.
Keep the existing wire and selector order. No claim may be resized using
an unselected window. A no-fit changes neither selector and must not
activate a retaining fallback. Reuse the same bounded scan after selected
discards while the successor still has placement room; space carried
through a single transition is not evidence that it can turn over.

The complete discard can leave a selected fragmented window even when
its remaining history never overflows the mounted scan. On exclusive
writable reopen, that geometry may schedule the same verified scan.
Then try one existing small-survivor repack, after the retirement
selection is settled. Both moves preserve the backed floor; an unplaced
repack leaves the selected retirement intact. That sequencing lets it
stage in the space that has actually been released, never in space a
planned first move might release. Neither scan nor repack is interposed
on every refill command. Read-only and ingest inspection do not do this
work. Measure writable reopen as well as ordinary FLUSH; a longer reopen
alone is not evidence that the volume refills.

Compare both coherency profiles with the unchanged 256 MiB first-fill,
whole discard and refill fixture. Count checkpoints, live bytes copied,
FLUSH time and complete cold readback (including the file conversion).
Reject if first-fill capacity drops materially, metadata copies dominate
ordinary FLUSH, any held root is lost, or the real case stops early. A
noncontiguous free-byte sum is not admission. If early semantic retirement
cannot sustain a contiguous window, move control authority off the Data
tail rather than increasing the setup debit or retry count.

#### Use the refused claim's member demand to schedule named retirement

The retained-snapshot trial keeps a small overwritten range and a synced
file reservation. The authenticated scan could nominate old live-volume
pairs, but the exact refusal path did not reach that scan. The generic
retirement hint asks if raw Data credit is below 8 MiB. On this path the
credit can still be above that hint while already too small for the grant
and the next publication. The later retaining retry cannot nominate
those pairs, even when their checked retirement could make a placement fit.

Use the same member-priced demand for both the named scan and the Store's
bounded exact attempt. Ordinary file/idle work keeps its existing hint.
This changes eligibility to quote a plan, not admission, on-disk layout,
selector order, or the physical reserve. Retained roots and pins remain
excluded from omissions, and both the aligned placement and selector
handoff are checked before any reuse. A failed quote is not progress.
Validate the near-full retained case and the no-snapshot controls at
unchanged first-fill bounds in both profiles. If the exact scan still
cannot sustain the workload, it does not fix the staging geometry; move
inventory control off the Data window instead of raising the hint again.

#### Move a bounded bridge only after a discard refuses

The second-cycle refusal had one predecessor-free staging gap. None of
the aligned windows could keep the backed floor within the ordinary
8 MiB copy limit, even if the inventory could be split across gaps. The
exact discarding scan had already nominated old pairs. It was possible
to place the successor by moving about 15 MiB of retained frames out of
its way. Moving the trigger earlier or clipping an optional window at
reopen did not make that space available in the tested carrier.

On an exact refused bounded discard, after the ordinary plan fails,
Store can search one contiguous predecessor-free gap with a copy cap of
16 MiB and a separate charge for the exact aligned inventory. This uses
the ordinary relocation and verified selector handoff. Pins and exact
physical lifetimes still split the search. No retaining checkpoint or
serial first switch gains access to this budget. Do not select a window
unless it grows and pays the same exact next publication, file grant,
recovery reserve and stop. A quote that does not fit changes neither
selector. Restrict the extra I/O to this failed discard; it does not
make larger foreground copies a general allocator strategy.

#### What survives a volume flush

At `81e5c0ad2`, [the filesystem owner](../../crates/tidefs-local-filesystem/src/lib.rs)
checks the Pool generation both when resuming an incomplete protection
walk and when consuming a completed set of protected keys. A volume flush
can advance that generation without changing a single filesystem root.
The next walk can still use [individual receipt checks](../../crates/tidefs-local-filesystem/src/recovery.rs)
from `ReclaimEntryEvidence`. It loses its place in the manifests.

A Linux library diagnostic on two 64 MiB raw members stopped the background
scheduler and called `advance_idle_reclaim_protection` directly with the
pre-write limits (256 strict checks, 4,096 visits, no time limit). Start
with one 4 KiB file. Overwrite and sync it before each snapshot and once
after the last. Create a 1 MiB volume and complete a reference walk. Clear
the completed set but keep the evidence cache for both cases:

- **Uninterrupted:** visit the manifests until the set is ready.
- **Interrupted:** run two calls, then overwrite and flush volume block
  zero. Repeat seven times, then finish the walk without further writes.

| File snapshots | Roots | Uninterrupted visits | Interrupted visits | Protected keys | Keys added / dropped after a file overwrite and sync |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | 2 | 15 | 64 | 19 | 8 / 8 |
| 3 | 4 | 34 | 83 | 42 | 10 / 10 |

Each flush advanced the generation once. The walk repeated seven visits
per flush. Across four interrupted runs per shape, the ordered retained
roots, filesystem descriptor keys and final protected set matched the
reference. The file sync control changed membership despite equal counts.
The live file, snapshots and volume matched after reopening. A second
run reproduced all counts. These are edge visits, not physical reads.
The [installed phase trace](../../validation/sustained-mirror-zvol/README.md#file-reclaim-dominated-the-traced-checkpoint)
spent 4.998 s advancing protection and 173.866 s draining the queue.
Eliminating repeated visits alone cannot fix that drain.

**Reuse only if it pays for itself.** Keep generation equality as the
cheap default. To resume across a publication, the Pool owner must prove
that the same authenticated roots, dataset and keyspace, snapshot sources,
manifest pages and already checked dependencies still apply. Include
receipt identities and dedup targets. A volume-only operation name or
an unchanged set size proves none of that. Keep strict reads that lack
reusable evidence. If any check fails, discard the partial set and leave
the queue intact. Never cache permission to retire an object.

For a long walk, test a bounded record of changed identities since the
last slice. Intersect each change with the walk's existing dependency set.
Charge the index, changed entries and guard checks to preparation. On a
gap, eviction, changed authority or missed invalidation, restart instead.
If the guard costs another walk, use the [bounded scheduling rule](#let-writes-pass-a-due-checkpoint-without-starving-it)
to finish without intervening publications. Compare the resulting set
with a fresh walk before testing retirement, including receipt replacement
under the same key. Reread current claims and pins at handoff.

#### Nominate before preparing the optional file drain

The installed mixed trace spent 169.865 s preparing the file queue on the
volume-write worker. None of those preparations entered publication. Do
not cache a successful on-media check across handoffs: the same index
could still name a damaged page. Instead, inspect the next bounded batch
under the mounted owner before starting the optional file drain.

If all entries in that batch are protected by the current retained-root
set, or the batch is empty, the volume write advances only the planning
cursor. Metadata-only debt still goes to inventory retirement. Keep the
live and replay queues, existing reservations and read views intact. A
later candidate, or an ordinary idle turn, checks the selected queue
from disk and completes the existing barrier before any file handoff.
Do not change the volume operation's separate admission or flush.

Test a protected batch followed by an unprotected one, including cursor
wrap. Damage the selected file queue after the protection walk: a turn
that would start a handoff must refuse without changing either queue.
Compare the sustained mixed `pwrite` and `fsync` tails, close and cold
read under the same retained roots and capacity. Reject this change if
it moves the wait to flush or export, loses space or produces no material
improvement in the complete run. The same-disk OpenZFS comparison remains
the product performance gate.

#### Explain a refill refusal

In the private concurrent refill reported in `3a99ec82a`, one file stopped
128 KiB short on pass three. The proposed placement needed 24 KiB more to keep the
recovery floor. The first number measures missing file data. The second
measures one plan's deficit. Neither says how much more disk would help.

At the first clean refusal, retain the failed request, plan and prices from
**one** Pool revision. Include both writers' outstanding grants, member and
range identities, usable runs, selector and receipt frontiers, pins and
recovery floor. Record the last verified release, not just how many objects
retired. A retried quote after a reader closes tests a different state.
Keep the original outcome and error. The analysis below never grants space.

1. Pick a phase every legal plan must survive, such as staging before
   selection. Split the physical space into disjoint ranges. Give each an
   **upper** bound on usable bytes at this phase. Exclude only bytes that
   must still be held. For this impossibility test alone, allow any release
   that might already have happened by then. Never spend it in admission.
2. List the obligations that must coexist there. Use a **lower** bound on
   each cost, not the admission ceiling. Count each required physical copy
   once, even when shared. Never charge the recovery floor as a row if it
   already reduced capacity. Do not sum mutually exclusive outcomes.
   Give each row every range it could use, even if the picker
   skipped it. If unsure, widen the choices or omit the row. A marker on
   every member is mandatory only if every plan crosses that frontier.
3. Pick a set of ranges `S`. Sum the minimum bytes for rows whose choices
   lie entirely in `S`. Subtract the sum of the capacity bounds in `S`.
   A positive result proves a shortage **in that set** for this request and
   phase. With the rows and choices unchanged, adding space elsewhere cannot
   help. Overlapping sets can expose the same shortage. Never add their
   deficits. A bound for one layout does not rule out a different layout.

For example, A has eight free pages and B has six. Eight pages must stay
free in A for recovery. Quoting six new pages in A fails by 24 KiB at 4 KiB
per page. If the new pages require A, `S = {A}` proves all six are missing.
If B is eligible, all six fit there in this example. If B consists of two
three-page holes, the byte test still passes but a single contiguous
six-page record cannot fit. [RefillCut.v](../../proofs/local-root/RefillCut.v)
checks the bound and the first two cases even when rows can split by byte.
It assumes sound inputs. It does not reconstruct the Linux run.

Start with the failed range, its member and the complete local grant. With
constant-time set membership each test costs one pass over the ranges,
rows and eligibility edges. At scale, use existing domain groups or a
[flow search](../POOL_WIDE_REDUNDANCY_PLACEMENT_CONTRACT.md#when-a-count-cannot-decide)
off the owner to suggest sets. Recheck each against the original choices.
Bound capture memory and analysis time. A partial trace, a stale grant or
an incomplete remote roster cannot prove that the pool is full.

If no set proves a shortage, try another exact placement and order on the
same frozen input. Verify the actual frames, runs, all recovery branches
and following workspace. A valid plan demonstrates an avoidable refusal.
Otherwise report what remains unresolved, including fragmentation or an
exhausted search budget. Do not infer success from the byte test, reduce
the floor or retry indefinitely on either carrier.

#### Keep both append windows usable after replacement

A file reservation can stall long after a blank replacement has caught up.
On a copy of the stopped pair from the `30f06751` workload, the mounted
checkpoint at `51b18fe3` nominated 1,724 names and 982 file entries. The
survivor and replacement had 6,161,858 and 6,648,492 bytes of append space.
The direct plans left 5,623,808 and 6,115,328 bytes. Both refused, correctly.
Neither batch contained a payload with two receipt generations: the
special case for old survivor receipts cannot make later batches progress.

Use the [same strict growth rule](../../proofs/local-root/GrantAppendWindow.v)
when a member actually retires a pair verified on both members. The Pool
still checks reachability, both receipts and both plans for a shared name.
The Store may stage whole unpinned records within its existing copy limit
when the direct plan would shrink the window. An absent pair alone cannot
pay for this work. Do not spend the peer's room, count an unselected gap,
or change the on-disk recovery protocol. Extra copying can occupy the
publisher and saturate a small disk; retain the per-frontier attempt limit.

Compare the same stopped pair before and after the change. Require growth
on both sides, cold reads with exact receipts and no movement of pins.
A quiet or refusing peer must still prevent a split retirement. Reject the
mechanism for the full workload if it just shifts the refusal: repeat the
96 MiB FUSE and ublk run through both cuts and check both grants and the
volume. Compare sync cost and refill against the healthy mirror at the
same durability before drawing any throughput conclusion.

#### Reserve space for repeated cuts during replay

An edit can fit on the leader and still strand a returning voter. The
[filesystem log](../../crates/tidefs-pool-log/src/filesystem_apply.rs)
checks the leader's space and the enrolled append limit. On fresh
append-only voters that limit now excludes a
[two-cut reserve](../../openspec/changes/design-verified-tidefs/cluster-protocol.md#reserve-replay-space-for-clustered-filesystem-edits).
A fresh reclaimable voter checks the peak for both retained views and
one more batch. Smaller arenas cap the cumulative charge. Earlier journals
keep their original limits. Apply the following calculation on **each**
required member, not to an average or a majority. The same
calculation applies to a local recovery plan. The encoders and allocator
must supply the costs for that plan.

Start at the member's verified cursor. Include takeover, the entire
unapplied suffix, the proposed edit and the work through the next safe
stop. Split the work at verified boundaries. At each stage `i` price two
outcomes with the [same three numbers](#fund-reclaim-to-the-next-safe-stop).
Price each branch separately, without also including the retry in the
forward peak.

- `advance[i]` reaches the next boundary. Include reconciliation if a
  lost reply hid an already selected change. Do not apply it twice.
- `retry[i]` returns to the same logical boundary after one cut. Charge
  abandoned space, takeover and reconciliation. Credit only space already
  reusable there. The bound must hold on the next attempt too.

Keep the remaining grants at the stop in `after`. Let `R[i,j]` be the
space required from stage `i` with up to `j` more interruptions anywhere
in the remaining work. For `m` stages and a promised budget of `k` cuts:

```text
R[m,j] = after
R[i,0] = need(advance[i], R[i+1,0])
R[i,j] = max(need(advance[i], R[i+1,j]),
             need(retry[i],   R[i,j-1]))    for j > 0
```

For example, two stages need six and eight frames respectively and
return everything they spend. An interruption strands three frames at
the first stage or two at the second, with peaks of four and five.
With `after = 0`, reserve 8, 11 or 14 frames for zero, one or two cuts.
Reserving 13 for two cuts assumes each stage fails only once. Both cuts
can hit the first stage, leaving seven for the second.

[ReplayRunway.v](../../proofs/local-root/ReplayRunway.v) proves this bound
is necessary and sufficient for all histories of those fixed stages.
Use a backward pass over stages and update a single row from `0` to `k`
in ascending order: `O(m(k+1))` work and `k+1` checked counters per
resource. For zero cuts use the existing ordered fold. Price bounded
suffixes directly. For a long offline interval reserve a conservative
envelope at a verified prefix, including the worst permitted future edit
mix, instead of scanning the entire log on every write. Replace the
envelope only at a verified renewal. Never add a repeat report or reset
the cut budget on election.

This calculation cannot establish that the allocator has the right
ranges or that a retry really reaches the same boundary. If a cut during
reconciliation leads elsewhere, include that state and its remaining
costs before relying on the bound. If a cut can strand space indefinitely,
no finite reserve covers unlimited cuts. Reconcile consumption durably or
use a bound safe for all possible remaining histories. If neither works,
stop promising new writes against that capacity. Keep existing obligations
and distinguish missing evidence from proved exhaustion.

#### Bound the cost of checking other writers

Start with inline member entries and a bounded flat fold over active rows.
At high occupancy use a per-resource tree keyed by stable claim identity.
Each subtree stores `(sum of bases, largest extra)`. Recompute the changed
path on replacement or deletion, including ties for the maximum. With `a`
active rows on a resource the change costs `O(log a)` rather than `O(a)`.
For a common per-publication root bound maintain a count by price class and
charge checked `count × growth` to the affected class instead of visiting
all datasets. Use this shortcut only where that common increase bounds
every branch. Compare both representations on the same ledger revision at
conversion. Apply the [switch rules](adaptive-storage.md#control-the-total-cost-not-one-counter).

A small local Pool needs no remote calls or per-dataset background workers.
On a large host, keep proposals sparse and combine changes before the
ordered swap. Across sites, debit a fenced, disjoint allocation grant
locally only while its scope covers the whole operation. Otherwise obtain
binding reservations from the participating authorities under the same
decision, not independent samples of free space. A required all-member
marker still costs all-member work. A sparse index cannot remove that
protocol cost. Record the limiting member and resource, time in admission,
rows visited, unused bound at settlement, peak memory, mixed sync p95 and
space actually spent before refusal. A quote that refuses most usable space
is not an acceptable performance fix.

#### Fund named discard on a complete raw erasure roster

On the [real 2+1 carrier](../../validation/named-ublk-geometry/README.md#reproduce-the-complete-21-refusal),
a discard closes part of the selected volume map but does not restore the
space needed for the next turn. Admission is short by 4,446 charged bytes
at the first refused discard. The sum of free bytes is irrelevant: the
existing Pool price needs a viable append window on each member. The
observed refusal did not reach a FLUSH or change the file grant.

The runtime already knows how to verify the protected volume graph and
its held pins. On this roster the mounted retirement path invokes
`checkpoint_one_raw_member_online_with_retirement` without named history;
it can fold member-local dead records but cannot nominate obsolete named
shards. The named projection and omission paths account for one local
payload and receipt or two replica pairs, not receipt-chosen shard keys
and copies of the receipt on a complete erasure roster. Do not route 2+1
through the mirror path or reduce `volume_write_file_floor` to let a few
more discards through.

Price the first real post-discard turn against two release mechanisms:

- Use the existing exact deletion handoff to measure the cost of retiring
  a verified, unheld cohort. Its committed decision keeps the deletion
  visible while shards and receipt copies are removed. A subsequent
  member-local inventory can fold already-retired records independently.
  It is a useful recovery control but not automatically a viable foreground
  mechanism: per-object handoffs and barriers must fit *before* retirement
  and can consume the whole gain. Unselected prepares are not candidates.
- If that cannot pay for the next turn, use one Pool decision for the
  complete omission cohort and its workspace. Keep authenticated history
  until every predecessor selector that needs those records is no longer
  admissible. A shard-only inventory cannot authorize release: the receipt
  covers all exact shards and copies, and recovery must be able to resolve a
  partial install without reconstructing or serving a retired object.
  Reuse the current Pool receipt and Store checkpoint code where it can
  represent this cut; do not make a second namespace of logical roots.

The preserved Strict refusal distinguishes the two routes. All three raw
members selected the same chain of 242 receipts. After excluding the current
and immediate predecessor graphs, including the retained snapshot, the
read-only walk verified exact receipt copies and shards for 726 candidates.
Their frames occupied 2,252,456 bytes per member, but the per-object handoff
would append 1,588,488 bytes per member before any inventory could turn that
into writable space.

On an exact writable copy with no mounted readers, the four oldest candidate
64 KiB objects cost 8,752 physical append bytes per member through the existing
committed deletion handoff. The ordinary Store checkpoint selected no new
window on any of the three. Logical Data credit above the unchanged file floor
fell from 29,054 on cold writable open to 11,550. A fresh stock-mounted owner
still refused the same discard, as did a matched copy without deletion. Both
recovered the whole volume, unwritten reservation and retained snapshot after
owner loss; read-only reopen changed no member. This rejects the tested serial
batch as a foreground rescue, not every possible placement of a release cohort.
The [evidence table](../../validation/named-ublk-geometry/README.md#reproduce-the-complete-21-refusal)
identifies these controls.

A read-only placement query on the exact refusal found only one aligned
predecessor-safe staging interval, 7,180,288 bytes on each member. The
projected inventory that drops all 1,452 verified shard and receipt rows
per member would stage in 536,576 bytes, but leaves a direct append window
of only 6,643,712 bytes. It would take 7,182,996 bytes to keep the current
recovery reserve, account for the terminator, cold generation marker and
receipt, and fund the original discard and file grant. The existing bounded
relocation and prefix/tail reopening planners found no qualifying plan,
even when geometry alone allowed copying the canonical rows. This quote
excludes a new Pool decision record; it did not install an inventory or
establish authority to omit any row.

A separate offline trial on disposable copies tested an interior append
window that the existing planners did not search. It retained the selected
and immediate-parent canonical receipt and shard addresses. Moving older
canonical frames preserved their exact births, all reclaim queue rows,
and the bytes those rows resolve to. The trial copied 481 frames
(6,474,526 bytes) per member before selecting a `614400..7798784` append
window with the existing inventory format. There was no change to the
canonical Pool receipt. Killing the installer after one member installed
recovered the old state and did not fund a discard. With all three members
installed, stock Strict and Writeback both synced the once-refused discard,
reused the physical range on all three members, and recovered exactly after
owner loss. Neither could sync a second discard. This is a working
single-turn placement, not a replenishable allocator. Do not ship the
fixture-specific planner or spend 6.5 MB per member on each small discard.

The named-volume runtime now charges a hole-only dirty leaf for the exact
surviving slices rather than pricing every cleared block as an insertion.
Both Strict and Writeback on VM104 can sync the formerly refused discard
without changing the original fill or file grant. A stock read-only owner
recovered the whole volume, retained snapshot and unwritten file reservation
after the candidate owner was killed on copies of the original cut. Fresh
runs in both profiles still refuse at the following 256 KiB boundary.
This fixes an admission overestimate, not the allocator.

A private paged inventory test on the next exact cutoff isolated the cost
of turnover. After a full initial inventory, each successive selection
retained unchanged leaves and copied a leaf out of the next append range
only if that range would cover its old address. Both profiles synced twelve
more 256 KiB discards. At the fourth turnover, killing the installer between
the two selector writes left a readable split. Read-only reopen did not
write; the writable owner repaired the exact mate but still refused the
unfunded discard. After all three members had a new funded window the
same discard synced and recovered.

The narrow window still could not admit a 256 KiB data refill. The ordinary
volume admission calculation priced it at 303,180 charged bytes, in
addition to the 5,976,064-byte file floor. The direct wider selection did
not fit while the flat inventory remained reachable. Installing the pages
first let a separate verified selection fund the refill with the same
reserve. In a separate run, seven exact committed deletions retired fourteen
shard and receipt births per member. Only after selecting the inventory
that omitted those births did a later selection use a former shard range
for its directory. That selection moved no body or leaf. Both profiles
synced the refill and recovered the full image after owner loss. This
shows physical reuse for metadata, not sustained refill or reusable Data
placement. The private installer retained a contiguous append window, and
its fixed addresses, full scans, and private encoding are not product code.

A selected volume-release cursor on a complete direct 2+1 Pool now uses the
bounded deletion handoff instead of issuing ordinary logical deletes. The
runtime owns reachability: the current semantic roots and admitted reader
pins protect their objects, and a cursor-only successor does not change those
roots. Pool verifies the current stripe, exact receipt copies and unheld
physical slots. It charges every member for both handoff phases, three
retirement frames per object, the selecting root, and its rounded-up share
of the held logical Data budget. It does not credit retired records as
append space. A failed fit leaves the cursor selected; an ambiguous write
requires reopen. The [Rocq model](../../proofs/local-root/RawEcRetirementBatch.v)
checks the online barrier order, prefix funding and cursor conditions, not
Rust, Store replay or device flushes. The [mounted release test](../../validation/named-ublk-geometry/README.md#retire-a-selected-21-volume-release)
checks the real carrier. This does not nominate discarded volume history or
allocate the freed ranges.

**Rejected: more room for the same inventory.** Preferring to keep the
previous directory outside the successor window passed four of six
trials; no cut verified reuse of that directory. Packing small pages passed three of six; in a
failed Strict run two members had packed pages and at most 29 omission
entries per member, yet the third discard refused. These are terminal
media observations, not the failed quote. They rule out treating smaller
omission arrays or packed leaves as sufficient. Do not base a new
release format on either result.

For the next complete-roster trial, keep the same initial fill and charge
both the next named Data publication and the bounded successor control
write before the current decision. A usable continuation must name exact
member extents outside the selected Data window, held reads, pins, and
both admissible control views. A retired predecessor extent counts only
after all three selectors are durable and its release has been verified.
Revalidate the quote then; if it no longer fits, do not spend the Data
floor to force it. Keep the cohort decision under the existing Pool
publisher. Do not add a reservation or choose a physical address in
ublk or FUSE. Apply the same two-turn ownership test as for a singleton,
but require every member to fund the same turn and recovery to resolve the
exact selected roster before allocation resumes.

The production allocator must replenish its selecting workspace without
copying the full inventory. It must also allocate Data from released ranges
and make repeated turnover cheaper than the capacity it returns. Return
no-fit before writes if an exact physical prefix cannot leave the original
grant and recovery reserve intact. A
fenced, ambiguous outcome requires reopen rather than a second route.
Check the smallest funded next discard and subsequent refill on the same
member set, with the old snapshot, original guard, exact volume bytes,
and the FUSE reservation. Cut before the decision, after the first member
installs, before the next reply, and after reuse. Require read-only media
unchanged and no lost or double charge after writable reopen. Then run the
unchanged three-round 2+1 gate in both profiles and measure matched
same-durability OpenZFS through drain and export. A larger control area,
earlier refusal of the fill, or a passing mirror is not a fix for 2+1.


### Repair a split empty inventory at named native mount

The [mounted split trial](../../validation/ordinary-native-vfs/README.md#private-span-replenishment-trial)
leaves two valid consecutive span selectors and one unchanged settled Pool
receipt. Both cold readers choose the exact last acknowledged file, and
FUSE can repair the mate. Native import refuses before reaching the named
filesystem. Do not repair at headless claim: that caller has no named
filesystem key. Let it retain exclusive custody but provide no append
cursor; defer effects until the named mount authenticates the selected
root, envelope, namespace and empty intent view.

The native candidate admits only the existing ordered native transition:
the successor is in its normal first position and the other copy is the
exact direct predecessor linked from its inventory descriptor. The
ordinary verifier must observe the full inventory, the canonical root and
receipt pair in that inventory, a matching settled receipt triple with no
prepared update or intent bound, and a physically zero header at the
start of an otherwise empty window. Do not extend this lane to an erased
copy, a serial seal, marker recovery, or a stale foreign-epoch first
header. A rejected or ambiguous pair stays read-only; never try the older
span. Read-only and native block admission stay unchanged.

At the named mount under exclusive custody, recheck both exact span
images, all three exact Pool receipts and the zero stop. Write only the
older selector with the already selected encoding, using the existing
cold selector barrier. Reread both exact span images after the barrier,
then pass ordinary named writable admission again before returning any
append authority. An error after starting the repair fences the owner.
A second failure before the mate becomes durable must not prevent a
fresh attempt while the same split still exists. Do not substitute
rereading the mate for rereading the survivor. Allocation after the final
barrier may still fail; it cannot expose an unchecked writer.

The bounded extra observation and one repair write belong to cold
recovery, not the steady-state write path. Both readers must still agree
on the exact old file and metadata before the first post-repair write.
Reject on any claim-time write, wrong-key repair, unsupported split
shape, stale recheck, second repair fault that loses access to the
acknowledged state, or successful append before full re-admission. Keep
the inventory layout, receipt protocol, reserve and normal rollovers
unchanged. This is native recovery, not an OpenZFS timing claim.

## Replace the raw allocator's full-inventory turnover

This is the proposed first implementation for an ordinary direct raw
singleton. It does not change the product contract or qualify any carrier.
The current allocator derives one writable tail from a selected member
inventory and a replayed prefix. A truncate can make every old file chunk
unreachable from the Pool while leaving no writable range of the right
shape. Each new inventory must coexist with its predecessor, and the same
append tail pays for payloads, receipts, publication, and recovery. Moving
that tail, splitting its body writes, or making inventories cheaper does
not by itself make control space reusable.

Use the existing canonical Pool publication to select **placement and its
allocator update together**. Physical payload extents are not part of an
ordinary control replay stream. One selected member allocation view names
exact placements and owns the free-space facts; derive in-memory search
indexes from it. Keep the existing Pool placement receipts and filesystem
and volume logical mappings. Use bounded copy-on-write updates for changed
allocation and placement paths; do not copy all current raw index rows or
leave a growing side-branch chain to resolve each read. A normal large
payload should fit one contiguous extent. Price any bounded scatter
fallback by the actual fragments, control bytes and I/O requests rather
than using it to paper over a poor initial layout. Reserve intent-log space
out of this allocator, not as a spill area for ordinary payloads.

Keep one selector authority. The ordinary receipt copies and witness must
still choose the exact canonical receipt, with the current predecessor and
roster checks. In a layout where its prepare no longer lies in a fixed raw
scan, bind the exact checked receipt locator to that choice. Verify member
and incarnation, bounds, birth and digest before following the root into
the allocation view. A newer prepared descriptor, an orphan payload, or a
scan of free space cannot elect a root. The raw span can still delimit
replay and protect reservations but cannot independently select a new free
map. Reuse shared codecs and selector rules in userspace and the native
block reader; do not publish an encoding that the native reader silently
opens without honoring its protection. No old-layout migration is needed
for the first trial on disposable unreleased media.

| Owner | Transition |
| --- | --- |
| Dataset engine | Give Runtime the exact changed logical ranges, immutable dependencies and retire candidates. A truncate or discard may add debt; it cannot free member bytes. |
| Pool Runtime | Admit the exact operation and hold existing claims. Order the signed namespace or volume update with its placement and durable receipt. Return durable success through the existing barrier, and release work only at its actual terminal boundary. |
| Pool / Store | Quote and reserve body extents separately from a bounded selecting update and its next workspace. Bind the quote to the Pool view, member identity, placement generation and exact control frontier. Verify the staged bytes, select under the existing receipt protocols, and make only eligible retirements allocator-visible. |
| Carrier | Translate requests and report the existing result. No physical range or selector policy in FUSE or ublk. |

**Cut over the receipt and placement readers together.** The current
userspace Store and native `ordinary::receipt` read the same receipt
choice; both resolve the selected birth through the raw scan or inventory.
With reusable extents, put the checked placement root locator under that
same authenticated choice and check the exact canonical receipt through
it. Share the locator, page, and range checks. Keep Store and native I/O
separate, but do not let either reader treat a failed placement lookup as
permission to consult the serial history. Prove the recovery and retirement
conditions on the same selected graph before either writer reuses a range.
The named and filesystem runtimes continue to supply exact dependencies
and claims; they do not choose addresses or write a separate selector.

**Keep space through the second turn.** Before accepting the first write,
show that it and the following bounded publication have nonoverlapping
physical placements while keeping the predecessor, any other admissible
choice, already-admitted work, and the existing recovery reserve. Fund
retirement control and its continuation separately from data. After
selection, revalidate the next quote on the actual state. Charge held
reads and possible provider writes until terminal custody ends; snapshots,
clones or an admissible predecessor may keep a retired body longer. Never
fund the second turn with an anticipated release. A structurally reusable
layout should recycle the prior bounded control workspace after it becomes
unreachable. If it only moves an ever-growing tail, the implementation has
not solved the release blocker.

**Test a reusable control turnover, not an earlier pressure threshold.**
On the 256 MiB singleton, the first observed serial retirement cuts
could not fund even one small named publication and the existing reserve
in a single new append window. In the later inventory layout, a two-turn
placement search found a candidate on Strict but none on Writeback. The
first complete trial must show where the ordinary publication and the
next control update fit before the member reaches those cuts. It may
reuse the previous control extent after verified selection, not count
that extent on the preceding quote. A separate range counts toward
recovery only if the existing recovery path can locate and use it after
an interruption; fragmented free bytes and an in-memory hold are not a
substitute for a selected reservation. Don't change the early trigger
alone, enlarge the verification unit, or reserve a fixed bank at the
expense of the matched first fill. No reader should need to select a new
format to confirm a geometry quote.

**Rejected: close gaps where the selected placement tree already changes.**
The full-tree repack improved early refills but still fell short and had
to allocate a second tree. Instead, in an edited leaf parent, compare
adjacent checked leaves after applying the exact route edits. Merge only
when their surviving rows fit one existing leaf and that reduces the
number or total reserved width of replacement pages. Bound extra reads
and COW work to the neighboring leaves of an edited child; don't consume
an unchanged leaf's sector until selection. This changes neither logical
names nor physical body births. The existing member reader must accept the
result under ordinary parent fences. Count free *whole sectors* on the
successor, not removed rows, and keep the predecessor's workspace and
recovery floor until selection. Prefer this bounded local edit to recurring
whole-tree scans, but reject it if it cannot keep the matched first fill
and all subsequent file lengths while named flushes continue. Compare
owner-loss recovery and unchanged read-only member bytes on both profiles;
qualify performance only at equal durability.

The matched run recovered exact accepted bytes in both profiles, but the
merges recovered at most two 128 KiB writes per refill. Every refill still
left short files, and Strict lost all named progress during refill. The
number of merged pages does not measure usable staging space for the next
physical turn. Do not enable this on the allocator path.

**Do not split detached bodies merely to pack their tails.** The mapped
prototype trial separated the sector-aligned run from the 44-byte content
remainder and put the existing authenticated fragment map beside the
small cell. It could share that sector with writes in the same quote;
a surviving cell kept the entire sector out of the free set. It chose
the packed plan only when it consumed fewer staging sectors or the
current plan would not fit. Neither the reserve nor the readers changed.

The Strict six-pass mixed FUSE/ublk test kept named flushes advancing
and recovered exact data, but packed and contiguous arms both failed
first fill at 265,814,016 of 266,338,304 required bytes. Every refill in
the packed arm still left short files. In the trace, a packed quote saved
at most two sectors against a feasible ordinary quote. Adding those
savings across repeated admission does not measure storage left free
by selected roots. The complete-file path usually offers one large
body, so requiring two eligible bodies produced no packed placements.
This failed the mounted capacity gate before performance, selector cut
or tail-damage qualification. Keep the existing layout. A fitter quote
is not enough: changing the amount of live space or the largest
replacement that must coexist with its predecessor is a separate design.

**Trial: lend only the unused part of the selected control lane.** This
extends the private mapped trial, not the stock serial overwrite retry.
Once the receipt has selected a reusable layout, fit separate filesystem
and named-volume continuation shapes against the same whole-sector view.
Keep the union of the addresses used by either fit out of the loan. The
alternatives may overlap each other; neither may overlap the loan or spend
another writer’s claim. Body staging uses the ordinary data ranges first.
Any borrowed space must come from the remaining addresses, not from a
retirement in the same quote. Rebuild the successor's actual free sectors
and check the recovery floor and continuation before changing selection.
A fit is a staging bound, not a reservation or an acknowledgment for the
next operation; its actual prepared records and retirements still have to
pass the selecting write's checks. No change to the wire, FUSE dispatch,
ublk scheduling, or opaque capacity returned to non-mapped callers.
The matched 256 MiB trial passed the idle named test but used no loaned
sector and left the same three files short in each mixed refill. Keep the
loan out of the allocator. A usable continuation must reduce what remains
live across selections or combine the exact body and closure in a single
selection; making more control addresses eligible is not enough on its own.

**Rejected: a second fit of the current control shape.**
The private Store trial placed the actual controls and COW pages in a
single interval after the authenticated reuse phase. It kept a second
fit of the same shape free before and after the edit, including the
recovery floor and held credit checks. When the control lane did not
have space, the quote could use the end of a Data gap. It ran on both
real mounted profiles, but later file refills got smaller despite
continued named flushes. Near the end of Strict, a 133,883-byte file
claim saw just 58,157 available behind a 4,223,187-byte held claim. A
second fit for small controls does not protect the actual next file's
staging and signed completion. Keep this rule off the product path;
do not size or move the control interval to hide the failure.

**Rejected: placing the exact named replacement in one control interval.**
The private mapped writer grouped all new named replacement bodies,
including the canonical pair, in an already-free aligned sector range
above the existing control boundary. The ordinary file path, fallback
placement, COW page widths and recovery allowance stayed unchanged. The
replacement used the range on both real mounted profiles; neither
completed a refill. This moves the current replacement when it fits. It
does not show that a file turn leaves space for either next selection or
make that space reusable after the choice. Keep the broader turnover
requirement and do not iterate on named body ordering alone.

**Trial: right-size small placement pages.** Allow a nonroot page whose
complete frame fits in 1 KiB to take a 1 KiB slot within a predecessor-free
sector. Authenticate that spelling in the existing page header. Check the
same footprint, slot alignment, and parent fence in Store and native
admission. Root and larger slot rules remain unchanged. Sharing by pages
staged in one quote does not make unused pieces of a live sector reusable
by another turn. If existing fragmentation still pins the same number of
sectors, reject the change rather than cutting the recovery reserve.
The trial did not complete any mixed refill and stopped the Strict named
writer before its first overlapping flush. Keep the existing slot widths.

**Failure and cutoff.** A stale/no-fit quote changes neither allocator nor
selection. Durable but unselected staging still recovers the predecessor.
Once activation is attempted, a failed or uncertain write fences further
mutation until reopen resolves the selection. A selected missing or changed
extent refuses import or the exact read; never fall back to a predecessor
that might no longer be admissible. A reader pin or unresolved provider may
delay reuse, not invalidate an acknowledged root. Keep the existing medium
flush and exact readback checks. No independent journal commits allocation
changes, and no budget depends on a provider or on physical power loss
behaving like a process kill.

**First slice and acceptance.** Start by bootstrapping a small selected
allocation view through the ordinary Pool publisher on a Linux loop member.
Make two consecutive exact body and control turnovers on the same live
owner and reuse a previous control range only after its release is verified.
Cut before and after each selection and release, corrupt one selected body,
and hold a read across retirement. Check the selected file or volume, an
unrelated guard, and a retained snapshot on cold reopen. Separately run the
unchanged six-pass 256 MiB Strict and Writeback FUSE test and an ordinary
named ublk refill/flush journey; compare the actual bytes and p95 on an
equal-durability OpenZFS baseline. Until then keep the layout private. Node
width, bounded update charge, and sparse or fragmented input costs must
come from the implementation and measurement, not from earlier frame prices. The 256 MiB shared-owner fixture must first durably accept at
least the same 257,687,552 file bytes and the same complete-file cohort as
stock. A lower first fill must not buy a passing named overwrite or refill.
Then keep the same live named handle across the second and later FUSE
refills, with nonzero successfully flushed overlap on each pass. Cold
verification compares the whole named volume, filesystem data, and guard;
test throughput and latency separately at equivalent durability.

### Make the funded turn the unit of allocation and publication

**Decision for the next private implementation:** use one Pool-selected
placement and allocation view for both mounted file and named-volume
writes. Publish one complete prepared turn through that view, including
its bounded reclaim update. Do not retry the serial allocator over the
same media, or fund a body and look for the selecting closure afterward.
The first scope is the ordinary direct raw singleton. This is a choice of
publication unit, not a decision to ship the private mapped encoding.

| Path | What it owns today at `cd2db97044` | What to keep or change |
| --- | --- | --- |
| [Raw span and inventory](../../crates/tidefs-local-object-store/src/store/raw_span.rs), [`data_append_credit`](../../crates/tidefs-local-object-store/src/store/raw_span_wire.rs) | The selected inventory names one writable window; Data credit is the remainder of that window less the reserve. | Keep authoritative predecessor exclusion and the recovery allowance. Stop making one free interval carry payload, control, and recovery. No second placement authority in the span selector. |
| [Runtime root publisher and claims](../../crates/tidefs-pool-runtime/src/lib.rs), [`PayloadClaim`](../../crates/tidefs-pool-runtime/src/pending_payload.rs) | Runtime composes exact logical roots and protects other claims. `try_publish_combined_filesystem_checkpoint` and `publish_volume_writeback` already pass immutable dependencies to Pool. The staged file claim leaves a root placeholder. | Use the same logical callers. Exchange only the current claim for the complete prepared turn under the Pool owner; carry every other live claim. No addresses in filesystem or ublk code. |
| [Pool shared checkpoint](../../crates/tidefs-local-object-store/src/pool/mod.rs), [receipt selection](../../crates/tidefs-local-object-store/src/store/raw_receipt_selection.rs) | The shared prepare seals dependencies and a canonical receipt together, but expects one serial prefix. The witness and normals determine the canonical choice. | Keep the ordered prepare, exact readback, selection and completion. Replace the serial-prefix assumption with exact verification of the placements selected by that receipt. |
| [Native admission](../../kmod/src/ordinary/receipt.rs) | `admit_pool_root` and `admit_filesystem_writer` use the shared span/inventory and receipt wire and resolve selected births by replay. | Read the same selected placement view, using the same codec and validation rules as Store. Until a native writer has the same allocator, it must refuse writable activation on a private candidate rather than allocate against the old span. This cannot qualify a native cutover. |

**Why not the alternatives?** The existing serial path and an earlier
inventory turn are safe defaults for the current format. At the recorded
256 MiB mixed stop, however, the largest of 122 predecessor-free ranges
was 7,909,376 bytes, smaller than the 8,371,200-byte reserve alone. Moving
one body cannot fix that comparison. Two verified small control turnovers
worked on loop media, but requiring a second fit of the same small shape
made mixed refill worse. Detached bodies recovered more file bytes, but a
serial canonical publisher still blocked flush after a named attachment
until the private Runtime sent the whole closure through the map. Conversely,
that joined publisher did not establish the repeated mixed gate. Use the
successful recovery mechanisms as controls, not either private layout as a
replacement. See the [mixed refill results](../PRODUCT_BACKLOG.md#local-filesystem-data-durability-and-speed).

**One owner turn.** The dataset supplies an exact signed successor and its
changed dependencies, including reclaim and accounting. Before accepting
new buffered bytes, hold a bound for their complete drain; do not defer
that check to `fsync`. Runtime substitutes the exact turn for its own
bound at selection and preserves all other accepted charges. Pool validates
the selected root, member window and ordered births, then asks Store to
place the *entire*
write set: body and receipt extents, changed map paths, selecting records,
any marker or stop, and maintenance needed to reach the next safe stop.
Keep the current recovery allowance. Start with one recovery extent if it
fits without reducing the first fill. Otherwise name extents for the ordered
recovery steps in the same selected view: reserve the whole-frame ranges
for each step and keep them excluded on reopen until that step settles.
An in-memory hold, or a sum of available holes, cannot change the reserve.
If the recovery reader cannot verify and use those ranges at every cut,
keep the contiguous rule and reject the candidate on the mixed test. Price the peer's accepted writes and
read pins, snapshots and clones at the same frontier. A pending named
claim must remain spendable while the file is selected, and vice versa.
An unaccepted alternative is not a second outstanding reservation. A projected retirement
can help the following turn only after neither an admissible choice nor
an in-flight reader or writer can still reach it. Reprice the actual next
turn against that state; a fit for the previous shape proves nothing about
it. A refused quote does not write or spend a prior claim. Once an attempt
may have changed media, fence on uncertainty; recovery resolves it.

Select the allocation and logical root together and install the matching
live view before replying. Before selection, recover the exact predecessor;
a split must resolve under the existing receipt rules without borrowing
space from either possible view. Do not make a previous selection eligible
again if its space has been recycled. A selected missing dependency is an
integrity or media failure, not permission to scan or serve an older root.
The first implementation must name all modified readers, writers, selector
repair and offline import/export paths before changing the encoding. On
disposable media make that change in place; do not retain the old format
as a fallback. No change to mirror or clustered selectors in this slice.

**Bound the work as well as the bytes.** A useful turn writes changed
paths, not a second full inventory; count distinct media bytes verified,
copy bytes, selecting barriers, work still queued at return, and peak
RAM. Keep reclaim ordered by verified reachability. Reuse an unchanged
subtree only where the existing selected evidence suffices; never use
cached free space or a matching key as new evidence of retirement. The
[mounted overwrite census](foreground-storage-redesign.md#measure-reclaim-page-checks-on-syncs-without-inventory-changes)
found no duplicate page checks within preparation. If the candidate still
checks all reclaim pages per turn, it has not bounded that foreground cost.
A small Pool should pay for touched paths and bounded recovery without an
extra worker per dataset; under concurrent load the one Pool publisher
still serializes selection, so report its hold time and progress of both
writers. The expected gain is avoiding retained-inventory copies and
full reclaim walks, not a weaker flush or another worker lane. If the
drain, reopen, or publisher lock still pays global work on every turn,
that mechanism does not address the measured gap.

**Rejecting test.** On VM 104, start from actual mounted successors, not
a repeated synthetic quote. First reproduce the exact signed first no-fit
with session five's handoff. Keep the separately measured 9,190-byte
named turn as a competing demand, not a surrogate for the signed file
closure. Complete a file turn, a different named turn on the same live
owner and another file turn; show where the released selecting space is
actually used. Include a peer claim and a read held across retirement.
Cut staged, split, selected-before-reply and post-reuse states; check
cold FUSE and named ublk, unchanged read-only media, retained views, and
writable retry without a lost or double charge. Independently check native
read-only admission and writable refusal in the private trial. Loss of
selected evidence must refuse. Do not advance to integration based on the first fitting
range, two equal controls, or a mounted workload with smaller initial
capacity. Next run the unchanged Strict/Writeback six-copy gate, and match
persistence and load with OpenZFS for small flushed writes and mixed
refill, charging reclaim and export before scoring throughput and p95.
Apply the separate xfstests gate to affected supported rows. Keep this
private if either writer fails to make progress, recovery requires an
unselected allocation, the first-fill floor falls, or work moves from
sync to admission, recovery, or export without a whole-workload win.

## Implementation order and gates

- **First protect existing acknowledgements.** Refuse a full-tail operation on
  a Pool-bound member rather than run the in-place rewrite. Apply the same rule
  to reclaim metadata that runs out of append space. Verify the last durable
  image on actual ordinary Pool carriers. This is safe refusal, not successful
  reuse or full Pool capacity admission.
- **Then implement one reusable member allocator transition.** Start on one
  ordinary explicit-device Pool, with no cluster, cache, or optional offload.
  Make the previous and candidate allocator/placement images explicit, then
  exercise out-of-place relocation and verified reuse on the same live owner.
  Add mixed-member failure handling at this boundary, not in FUSE or ublk.
  Drive semantic retirement from the first real rewrite path and carry
  snapshots, clones and open handles through the same proof. Exercise real
  power cuts before and after placement, checkpoint and free publication.
- **Then bound work across datasets.** Connect the two dataset write paths to
  one admission and commit budget, preserving error ownership. Run FUSE and
  named ublk together against the same imported Pool with a fixed hot set and
  a working set larger than RAM. Under slow members and sustained load above
  service rate, accepted work, runnable retirement, replay, and retained bytes
  must stay within bounds while a small unrelated read and a finite sync
  frontier still make progress. Check degraded operation and return to normal.
- **Do not qualify on one benchmark.** Require repeated real physical reuse
  cycles without detach, exact recovery of acknowledged bytes across every
  exercised cut, and truthful full-pool behavior. Compare paired runs against
  OpenZFS with equivalent durability; cover sparse random, multi-MiB sequential,
  small-file archive, and mixed workload throughput and p95. Apply the existing
  [performance gate](../TEST_SIGNAL_POLICY.md#performance-acceptance), including
  timed filesystem tests. Record which failures were tested; process kill is
  not power loss, and a model does not certify kernel or device behavior.

The block-granular candidate on `425ae9b9` plus local edits is useful evidence,
not the allocator design. In one matching prefilled 256 KiB ublk trial,
loop-member bytes during FLUSH were 72,699,904 versus 413,696 for sparse and
1,175,552 versus 360,448 for contiguous writes. The separate 8 MiB sequential
trial cut `fsync` from 144 to 128 ms but increased member writes from 9.09 to
10.07 MB. Reopen readback was exact. It has not demonstrated all-interface
admission, recovery under power loss, or reusable physical space. Hold format
changes until they fit the shared write and allocation contract.

[zfs]: https://openzfs.github.io/openzfs-docs/Performance%20and%20Tuning/ZFS%20Transaction%20Delay.html
[bluestore]: https://docs.ceph.com/en/latest/rados/configuration/bluestore-config-ref/
[mclock]: https://docs.ceph.com/en/latest/rados/configuration/mclock-config-ref/
