# Restore ingest drain credit before admitting writers

A replayable filesystem ingest reply promises more than readable staged
bytes. After restart the Pool must still be able to finish the acknowledged
work without taking space from another writer or spending allocator recovery
space. Restore that obligation before opening writable admission. Keep
ordinary `fsync` on the existing direct path until this works on the mount.

This design covers filesystem ingest, not the existing replayable block
volume. [`PoolRuntime::open`](../../crates/tidefs-pool-runtime/src/lib.rs)
verifies the selected Pool composition and initializes an empty
[`PendingPayload`](../../crates/tidefs-pool-runtime/src/pending_payload.rs).
A `PayloadClaim` belongs to that runtime incarnation and disappears on
restart. It can stop a staged append from consuming a live sibling's
space, but it does not restore a selected obligation. Neither mounted
replay nor a writable child can be the first place that obligation is
counted: volumes, other datasets, and Pool maintenance share the allocator.

## Protect one bounded stream before acknowledging it

Start with one explicitly admitted filesystem stream on a plain raw
singleton. Prefer direct placement. If the final layout can reuse the
staged bodies, keep their exact receipts; do not copy the whole stream to
earn the same protection. Leave the first release candidate disabled if
direct placement avoids both the copy and a comparable durability barrier.

1. Select the stream's bounded reservation through the existing Pool
   publisher before issuing any replayable reply. Bind the descriptor to
   the Pool, dataset, stream birth, base and permitted coverage epochs,
   exact member geometry and protection policy. Reserve room for the log
   head and retirement separately from the stream payload. No new object,
   log, or wire format is selected by this design.
2. Reserve finishing space on the members that will actually write the
   remaining bodies, maps, receipts, commit and retirement records. Use
   the allocator's current framed bounds, exclude its recovery space, and
   keep peer claims and filesystem grants intact. Also reserve completion
   custody and [service](deferred-service-budget.md); neither is a byte
   credit. Hold a conservative upper bound for the whole bounded stream
   rather than adding a Pool selection to every small log advance. A
   stream that outgrows its reservation cannot publish a larger head.
3. Follow the [dataset intent contract](transaction-writeback.md#reserve-a-persistent-intent-log-per-dataset)
   for the actual reply point. The durable head, under the selected
   descriptor, must bind the exact logical sequence and recoverable
   payloads or their exact births. A prepared record, successful write,
   or member barrier alone does not grant replay authority. Do not select
   a second independent authority for the same effects. Final-layout
   completion still requires the final placement to be selected.

A single bounded stream need not take a new Pool lock on each write. The
owner can publish one fixed reservation and permit only the log advances
that fit inside it. Do not refund slack after a favorable measurement or
shrink the chosen failure policy while work is owed. To start, forbid
relocation of the protected region and changes to its roster while the
stream is live. A later policy change must transfer the exact liability in
an authority transition, not just reprice the old bytes on the new roster.

## Recover the exact liability under the Pool owner

Keep new mutation admission closed while establishing the selected Pool and
log authority. Existing authority recovery may run before the hold is
restored only if it cannot spend the reserved finishing space. Otherwise
protect the hold earlier or refuse the layout. Bind reconstruction to the
same recovered allocator owner that will admit new work. A preliminary
read-only inspection or a result from another import is not an admission
ticket. A recognized descriptor with invalid or
underfunded debt fails writable admission rather than behaving like an
empty stream. Unrecognized required format must refuse import.

For this slice, validate the bounded selected descriptor, head, ordered
records and exact operand births. Do not search append history by sequence
or key. Treat a gap, damaged covered operand, mismatched stream birth, or
unpriced member as an error. Compare the selected filesystem root's exact
coverage to the durable log head. Where an unrelated Pool commit is allowed,
it must carry the stream descriptor and current coverage forward. A newer
Pool generation alone covers nothing. Count records beyond the covered
prefix as unfinished. Keep a retirement hold on covered intervals whose
log space has not been retired. Do not spend room reserved for later log
advances just because the current head does not yet need it. Prepared attempts are not
replay authority, but their bytes still occupy space until safe reuse.

Reconstruct the persistent per-member hold before constructing a writable
carrier, admitting a new grant, or invoking the ordinary reclaim resume
in `PoolRuntime::open`. The allocator must subtract that hold from *all*
new allocation and placement paths, not only from `statfs` or filesystem
write admission. A writer may convert only its own exact claim alongside
the allocation it funds. Do not restore an already occupied byte as an
additional finishing charge if exact verified reuse or accounting proves
it no longer needs to be written. If uncertain, keep both occupancy and the
remaining finishing bound and refuse new admission if their sum does not fit.

Writable `PoolRuntime::open` can spend append credit before it returns
the owner. On a 64 MiB Linux file-backed singleton, read-only open left
a selected volume reclaim cursor pending. Opening the writable Pool
alone left the record frontier at 35. Constructing the runtime on that
same Pool handed off four objects, advanced the root generation from
5 to 7, moved the record frontier from 35 to 70, and reduced available
Data append credit by 5,064 bytes. The retained volume read back exactly
before and after recovery. A second writable open with no pending cursor
advanced neither the root nor the record frontier and spent no append
credit. This is a measured credit change, not a byte charge to use for
other reclaim plans. Linux log SHA-256:
`722496a62ace5af1fe58202eb275d3aff381bcc887ac7d8402545f87acf8898d`.

An earlier cut on the same carrier geometry exposed another spender.
After a committed object deletion but before its cleanup, read-only
`Pool` open left the handoff pending, kept the deleted object absent, and
read an unrelated guard exactly. Writable `Pool::open` advanced the next
record from 10 to 14 and used 1,099 raw append bytes while reconciling the
handoff, before constructing a runtime. A fresh read-only open saw the
completed cleanup and the exact guard; a second writable open spent no
more space. This is a raw frontier measurement, not a Data append-credit
quote or a maximum deletion charge. Linux log SHA-256:
`58f80dacf970084d851634ef2331a2bed1bacc48ed62af5e64a5b35c7ae03b27`.

For ingest, separate recovery of authority from append-spending cleanup.
Keep the same exclusive owner and member handles from replay to writable
admission. Recover the committed deletion view without reconciling its
handoffs, authenticate the selected root and ingest descriptor, then
restore the hold on the allocator that will serve the mount. Do not
return an ordinary writable `Pool` as an intermediate result. If the
root or hold fails validation, return without running append-spending
cleanup. Once the hold is in force, price both Pool deletion reconciliation
and Runtime volume reclaim against unheld space, or leave them pending
for a bounded maintenance turn. Continue to hide committed deletions
while cleanup waits. The closed inspection below does not restore a
hold or grant mutation. Audit other pre-Runtime mutations and
multi-member repair separately.

A private Linux probe opened a plain 64 MiB singleton on one admitted
writable member handle, replayed it once, and kept both the Pool namespace
and raw mutation gate closed. In separate fixtures, the Pool recovered a
committed deletion without cleaning it up, and the Runtime verified the
selected root with a pending volume reclaim. Neither fixture advanced the
raw record frontier during the probe; the unrelated guard remained exact.
The Runtime refused an ordinary write. The ordinary writable-open controls
still completed their cleanup. The probe did not restore a persisted hold
or convert the closed owner to a writer, and did not exercise torn labels
or a mounted carrier. Keep it private. Linux log SHA-256:
`04a94ee985d0f296a5c220698c4e76695d1b3af43728b9edd1e5e75c777210a3`.

`AdmittedPoolOpen::IngestStartupInspection` now gives the Runtime a
non-serving owner on the retained Linux singleton. It requires two
exact admitted labels, a settled raw span and receipt selection, a
clean stop, and the exact canonical root birth. A newer unselected
root cannot hide that birth. No mount selects this view, and it has
no transition to a writer.

For this one-member roster without a lifecycle extension, the exact
label comparison ends at the roster checksum. The surrounding label
regions also contain space for independent records; those bytes do not
have to match. Do not copy one region over the other to install a future
guard. Read back both encoded authorities on the retained handle before
selecting any ingest debt. The closed inspection does not write a guard
or let the ordinary import path recognize one.

On a 64 MiB Linux file-backed singleton, closed startup accepted exact
labels with different bytes in their surrounding regions. A valid
backup label marked with an incompatible feature still caused refusal
without changing the image. The test does not validate the independent
commit-record region or install a compatibility guard.

In separate Linux file-backed fixtures, Pool inspection replayed
once and kept a committed deletion hidden without completing its
handoff. A missing label or span selector copy caused refusal with
no media changes. Typed Runtime inspection left a volume reclaim
cursor pending despite a newer unselected root that cleared it.
Ordinary writable controls still drained their queues. These tests
do not establish hold restoration or both queues under one active
hold. Linux log SHA-256:
`68707f8006d33e7f311828813147bca3bc0ac3969131879c2e3e920cff425ad1`.

[RecoveredIngestDrain.v](../../proofs/local-root/RecoveredIngestDrain.v)
checks that starting work requires a verified hold from the exact owner
and root. It also checks that the two cleanup queues and a new writer
charge one residual budget, and that neither queue can spend when the
hold uses all available credit. These properties assume a conservative
charge for each complete operation; they do not supply those charges.

The existing selected file grant is a control for durable accounting,
not an ingest hold. On a 64 MiB Linux file-backed singleton, the root
selected a 4 MiB logical file grant. Both read-only open and writable
open withheld 4,928,512 bytes from the Runtime's unreserved append
capacity. Writable open completed a pending volume reclaim of four
objects with ample space, preserving the grant and the exact filesystem
root reference. A zero live projection did not release space to a
sibling; selecting the successor root with a zero grant did. The
fixture used synthetic filesystem root bodies and did not test cleanup
near capacity. Linux log SHA-256:
`a5d9b13d044521a9ef184689589556a5f18456859101eba8b1dc60a93dd185a8`.

With a selected grant on a raw singleton, Runtime now uses the mounted
reclaim path to price each deletion batch and its successor root together.
It leaves the cursor pending rather than falling back to unpriced deletion
when a turn does not fit. In the Linux pressure fixture, cold Data credit
was 4,919,441 bytes against a 4,928,512-byte held floor. Reopen left the
cursor, raw frontier, and all four candidates unchanged. After a selected
root released the grant, the next reopen finished the cursor. Removing
the new guard advanced the root generation from 5 to 7 in the same fixture.
Linux suite log SHA-256:
`c02bce5d0d638663ac8a666125add92d06f8ca8e533dcc35488c4baecf877d32`.
This changes Runtime volume reclaim, not the earlier Pool deletion queue.

Pool open still validates the full receipt inventory. On a direct raw
singleton it then reads only the subject's receipt slot to find a newer
receipt for each committed deletion. The other cleanup checks and writes
are unchanged. A Linux reopen completed two committed handoffs and one
prepared handoff without rebuilding the inventory. It preserved an
equal-payload successor and the still-live prepared subject. This bounds
receipt lookup work per handoff, not total open time or append spending.
The [slot model](../../proofs/local-root/SingleSlotReceiptCeiling.v) checks
that the exact lookup finds the same successor as the validated inventory.

For a committed raw retirement, singleton open can quote and append just
the remaining payload, receipt, and handoff retirement records, in that
order. It verifies the whole prefix after one batch barrier and only then
forgets the handoff. The Linux prefix test checked the exact remaining
record count at each cut and observed no full Pool-authority sync on the
batched path. The [funding model](../../proofs/local-root/RawDeletionPrefixFunding.v)
checks that a cut cannot increase this quote or move the handoff ahead of
its remaining records. Linux log SHA-256:
`93ea37510d306b69d26bdfe59f4b16bd52cff82e6c6eee8f5fa2e3ab3a5efaa4`.

Ordinary open still has the legacy path for a clean refusal. A protected
open must instead leave an unfunded handoff pending. Do not apply the
short quote to ordinary deletion: that path can also append receipt-bound
reclaim metadata.

A failed post-barrier retirement check aborts writable Pool open before
the bootstrap topology roster can rewrite either label. In the Linux
fault test, the first retirement reached disk, the next handoff stayed
pending, and both labels were unchanged. A fresh open verified the
persisted state, completed the pending handoff, and upgraded the labels.
This does not move receipt-ceiling repair, roster upgrades, or canonical
selector completion behind a recovered ingest hold. Protected startup
must explicitly defer those writes or refuse before doing them.

The closed ingest owner has no live receipt-generation cursor. Its
append quote still sets aside the first cold writer's generation refill,
including any bounded span gap that the refill barrier may consume. A
ceiling with no usable next generation yields zero credit. The Runtime's
unreserved quote also keeps selected file grants charged. Neither quote
reserves a physical scratch range or authorizes a write. In particular,
the refill allowance is not permission to append a fresh marker on every
retry of an assigned completion.

Linux singleton tests checked the exact refill deduction against ordinary
inspection, zero credit at generation exhaustion, and the Runtime quote
with a selected 4 MiB file grant and pending volume reclaim. Inspection
left the images unchanged. Linux log SHA-256:
`092317610eb8eba969086fbb640bc98753ad9402a53c704e981915d3bd3716e7`.

Writable open on an already admitted plain singleton now replays the
Store once on the retained member handle. It validates the full receipt
inventory against the durable generation ceiling before opening the
mutation gate. The Linux regression counted one replay rather than two
and observed byte-identical media after a conflicting generation caused
refusal. Path-based open and split mirror repair still use separate
preflight and activation passes. This removes a duplicate scan under
the import claim; it does not change when cleanup runs or measure mount
latency. Linux log SHA-256:
`b924ace776898893dbf1c03e0ff881a1a964b2054ffe19d3cebe03811d7f96a5`.

### Drain before serving on the first protected singleton

For the first carrier, restore one hold and finish its exact assignment
before serving ordinary mutations. Do not start by reserving credit
inside an otherwise writable Pool: raw Store entry points, Pool open
cleanup, and Runtime cleanup do not all enforce that hold. The shared
residual budget above remains the contract for a later carrier that can
serve unrelated writers while it drains.

1. **Keep the import claim and member handle.** Use the admitted,
   non-writing Store replay on that handle. Keep both the Pool namespace
   and raw mutation gate closed. Admit only the complete plain singleton
   with one selected, readable root and a converged receipt ceiling.
   Withhold label or selector repair, roster upgrade, pack attachment,
   and bootstrap writes on this path. If recovery would need one of them
   to determine authority, refuse rather than infer an empty hold.
2. **Verify and reserve on that owner.** The Runtime checks the selected
   composition and exact ingest dependencies without completing the
   selector or starting volume reclaim. It binds the hold to that same
   Pool owner and the selected root birth. A mismatch or underfunded
   hold returns an error before any write. The ordinary volume probe,
   a caller-supplied byte count, and a second path-based open are not
   sources of recovery authority.

   Closed startup now carries the payload birth, receipt birth, and
   selector's receipt digest from the same raw read that supplies the
   composition bytes to Runtime. An unselected append does not replace
   this identity, even when its payload bytes are identical. The closed
   identity is a distinct in-memory type, not a serving selection or the
   durable hold descriptor. A future hold must still bind the exact
   dependencies and workspace under custody.
3. **Run only the named completion or retirement.** Use the restored
   finishing reservation for the assigned operation. Do not return a
   writable `Pool`, expose unrestricted mutable Store access, or enable
   labels that admit another serving writer. Both cleanup queues stay
   pending; committed deletions still hide their old receipts. If an
   append or its readback is uncertain, fence the owner and resolve the
   same assignment on a fresh replay under a renewed claim.
4. **Serve only after exact retirement.** Verify the assigned completion
   and durable retirement and establish that prior I/O custody ended.
   Release only the unused completion credit; keep occupied and retained
   ranges charged. For the first reserved reclaim trial, finish that
   turn before enabling ordinary writes on this same owner. Resume both
   queues as bounded work from the resulting frontier. Do not rescan the
   member or assume the queues finished because open succeeded.

The current raw checkpoint admission refuses while any Pool deletion
handoff is pending. Reusing that blanket check would deadlock at exact
fit: completion would wait for cleanup that cannot spend the reserved
space. The reserved completion must instead prove that its exact
dependencies, receipt slots, and assigned ranges are disjoint from
unresolved handoffs in the selected replay view. Refuse an overlap before
the first replayable reply, and keep later mutations from introducing
one. Until that is enforced and a reserved completion works with an
unrelated handoff still pending, keep replayable replies disabled.

On a direct singleton, Data and Metadata share the same physical payload
and receipt slots. The indexed fast-read witness now refuses a same-key
handoff from either class. The Linux regression kept both records present
on reopen, refused the affected key, and read an unrelated key with the
same bytes. This checks name overlap for the read witness, not physical
range disjointness or permission to publish a checkpoint.

An empty payload slot and receipt slot do not mean the handoff is retired.
Ordinary cleanup can clear both before removing its own record. The
singleton absence check used by mounted patch planning and bounded rebake
also checks for a same-key handoff in either class. It checks the recovered
index under the existing Pool owner; it neither reads the member again
nor runs cleanup. An unrelated handoff does not block the absent key.
This check is not sufficient to authorize a protected completion.

Test exact fit with one unrelated committed deletion and one pending
volume cursor. Require the completion and retirement to select while
both queues remain pending, then verify both can finish. Repeat with an
overlapping handoff, a newer receipt for the same bytes, and one byte
less than the finishing bound. Refuse each before making either queue
spend space. Cut between completion and retirement: the next owner
must retire the selected result, not run the completion again.

**Is this good enough?** A first carrier may add restart latency, but
should not turn recovery into a full-media scan per stream or write
payload twice when direct placement can keep the exact receipts. Keep
the pause local to the protected owner. Do not extend this design to a
wide Pool by making unrelated sites wait on one singleton drain. Measure
time to writable service, member reads, appended bytes, and exact
recovery against direct placement and the matched OpenZFS/Ceph durability
floor. Reject the design for wider use if time to writable service grows
with unrelated work instead of the bounded assignment. Do not qualify it
with warm ingest throughput alone.

Reuse the rule that unselected releases are not spendable, not the file
grant field. That field prices logical unwritten bytes for the current
layout; it does not bind a stream, log head, exact operand births, or
per-member completing and retiring costs. An ingest descriptor must
bind those under the existing selected Pool authority. Counting its
debt only in Runtime's `unreserved_capacity` would still leave early
Pool cleanup free to spend it.

**Is this good enough?** Do not run a read-only preflight and scan the
same member again to restore the hold. A second full replay increases
restart I/O on inexpensive media and makes recovery on wide Pools wait
on another pass, without proving the two opens observed the same choice.
On the first carrier, test a committed deletion and a pending volume
reclaim alongside a hold that leaves neither enough unheld append space.
Verify both queues stay pending and new claims cannot consume the hold;
then retire the ingest debt and show that both queues can finish and
reopen cleanly. The two measured costs are not admission constants.

### Keep the descriptor in the selected Pool closure

For the first singleton, select at most one bounded ingest descriptor as
a required dependency of the [canonical Pool root](../../crates/tidefs-pool-runtime/src/pool_root_wire.rs),
not as an optional dataset property. Bind the reference to the exact descriptor birth and
digest using the existing Pool read authority. Keep the filesystem's
coverage bound to its exact semantic root. A Pool-wide hold must be
discoverable before opening a dataset or resuming either cleanup queue.
An absent dependency, wrong birth, or failed read must not look like a
selected root with no stream. Count the descriptor, its protected inputs,
and the retirement reference in reachability and reclaim decisions as
long as an admissible root still needs them. This is a placement and
ownership decision, not a byte layout for the shared root wire.

The current Runtime open path checks required dataset-root objects before
resuming its volume reclaim queue. A Linux regression on a 64 MiB
file-backed singleton removed one selected filesystem root body or
replaced it with a valid object of the wrong digest. Both cases refused
Runtime open without changing the selected Pool root, the raw record
frontier, or the objects awaiting reclaim. Restoring the exact payload
let the same cursor finish. This control verifies payload identity under
the existing opener, not an exact ingest birth or protection from earlier
`Pool::open` cleanup. Linux log SHA-256:
`ded3d7bdc47a421df9b1da38e355208923df3f368cabccf92fef5a321186b6cb`.

The follow-up restored the identical bytes under a fresh placement
receipt without republishing the Pool root. After cold reopen, the
ordinary dependency check accepted the bytes and let reclaim finish.
The same strict Pool read returned the newer receipt generation, even
though the object key and payload digest still matched. Linux log
SHA-256: `409470fb27729a1ddf037d9831757b348ae7f9200ca620907d44c5328bb21ac3`.

For ingest, bind the expected receipt to the authenticated Pool and
topology, and check its generation and exact receipt identity as well as
the payload digest. Compare evidence from the same strict observation;
do not pair bytes from one read with a receipt looked up later. Do not
persist `RawReceiptIdentity`: its offsets and index locations belong to
one process. If the assigned workspace also binds a physical range or
record birth, verify that separately. The existing digest-only dataset
dependency stays unchanged.

A private Linux singleton probe exercised that comparison with both
cleanup queues pending on the same closed owner. A fixture descriptor
under the selected filesystem root named placement generation 1 and the
exact receipt fingerprint. The comparison accepted generation 1 and
rejected generation 15 with identical payload bytes. In both cases the
member image stayed byte-for-byte unchanged, the committed deletion
stayed hidden, and the guard remained readable. The ordinary writable
open control finished both queues. The probe did not restore a persisted
hold or grant write access on a match; the comparison ran in the fixture,
not an installed opener. Linux log SHA-256:
`5b4706825c4476f9c4c71b1dcd0884f57c326d743f508b4f37a6650e182a9916`.

For the carrier gate, make a mismatched receipt fail writable admission
with both queues still pending. On a match, restore the durable hold
before enabling writes. At exact fit, leave both queues pending until
the hold retires, then verify both can finish and reopen cleanly.

A Linux Runtime regression tested the existing filesystem grant under
append pressure. The raw Store indexed a newer, complete Pool root that
cleared the grant, but its receipt was never published. Cold Runtime open
recovered the old receipted root and kept the 4 MiB grant charged. It left
the volume reclaim cursor and raw record frontier unchanged; a normally
published release then let reclaim finish. This checks which typed root
controls the Runtime queue, not whether Pool deletion cleanup waits or a
recovered ingest hold can be installed. Linux log SHA-256:
`c8a2847311f03453f59025e6825deb55e07ee8680397a63b333bab359753bd8b`.

| State in the selected root | What an unrelated edit may do |
| --- | --- |
| Reservation, no completion assigned | Carry the exact descriptor and coverage unchanged. It cannot convert or release the hold. |
| Exact completion assigned | Wait. Carrying the descriptor into a new Pool root would replace the completion's assigned predecessor, even if the filesystem payload is identical. |
| Exact completion selected, retirement pending | Carry the exact completion and retirement reference unchanged. Do not retain the old write permission or release any space still needed for retirement. |
| Exact retirement selected and prior I/O custody ended | Carry forward the charge for retained ranges until the reclaim rules permit reuse. Omit the descriptor only when neither recovery nor accounting still needs it. |

After completion, a later root must retain proof of the exact selected
completion. A newer root generation, by itself, is not that proof.

Keep the reservation separate from the exact assignment. Reserve the
workspace before staging the bounded stream, but do not pin the Pool's
root while waiting for more input. Assign only a closed group with its
exact inputs and enough reserved resources to finish and retire it. If
the group or its dependencies change before assignment, reprice under the
current owner or keep direct placement. After assignment, use the
existing selector to settle that exact completion; do not replace the
predecessor just to unblock a sibling. If the last retirement is unclear,
keep its hold and resolve strict recovery first.

A reservation with no acknowledged work still needs an explicit close.
Stop further log-head advances, verify that the durable head contains no
uncovered effects, and wait for outstanding I/O custody to end. Only a
selected successor can return the hold; do not infer cancellation from
disconnect, timeout, or loss of the in-memory writer.

[RecoveredIngestDrain.v](../../proofs/local-root/RecoveredIngestDrain.v)
checks that any sequence of admitted unrelated edits leaves the exact
descriptor and its hold unchanged, that an assigned predecessor cannot
be replaced by such an edit, and that release after completion needs
exact retirement and ended custody. The model assumes the protected
projection is verified; it does not implement that check, or define
cancellation of a reservation before any reply.

**Is this good enough?** One descriptor reference keeps ordinary root
edits from copying a log, and does not add a per-write selector barrier.
The exact assignment can still make all writers wait on one group. Test
the charged wait on a cheap singleton and the effect on unrelated writers
at checkpoint scale. Do not extend the singleton's Pool-wide stall to a
wide Pool. If the assigned window erases the batching benefit at the same
durability floor, keep the direct path rather than accepting a longer
stall. Compare the whole stage, finish, and retirement path, not just the
reply latency.

### Refuse incompatible writers before cleanup

Bind the ingest descriptor to the existing selected Pool root. Keep the
descriptor distinct from the filesystem's logical file grant and from
any compatibility marker. A new dataset-root field or Pool-root version
alone is too late to stop an old `Pool::open` from reconciling deletions.
Readers that do not understand the hold must refuse before such writes.

The existing Pool-label incompatibility check is a candidate for this
early refusal. A Linux singleton fixture with a committed deletion pending
used an unassigned test bit, not a new format feature. Writable `Pool::open`
refused two marked copies and either marked copy alone. It also refused a
legacy/marked pair with the same topology generation as conflicting
authority. The refused opens left both label slots and the pending cleanup
unchanged. With only the legacy copy left, writable open reconciled the
deletion and advanced the raw frontier. Linux log SHA-256:
`75277123a33d46d65d6736607f86726fa9fb8aca004bee3a063f3fdb1990632e`.

The foreground userspace CLI also refused the mixed pair, the two marked
copies, and either surviving marked copy on an exported singleton with a
committed deletion still pending. All four refusals left the member's
bytes and modification time unchanged and left no import claim. In the
same fixture, direct writable Pool open with only the legacy copy still
reconciled the pending deletion. The test did not mount a filesystem or
exercise native custody. Linux log SHA-256:
`05a557ddd67e781fbd7980afc08da839de84129c6987aac76189e379726b78d8`.

Before selecting the first ingest debt, acquire exclusive custody, publish
the compatibility guard to both singleton label copies, and verify both
exact images after the barrier. A split or uncertain result cannot select
debt. Preserve the guard through label repair, export, and subsequent
administrative rewrites; retiring one stream is not a downgrade. The guard
does not identify the debt and never selects a root. Recover its exact
descriptor only through the ordinary selected root. The Rocq model checks
that the two-copy precondition excludes legacy open after either copy is
lost. The fixtures establish refusal only for the ordinary userspace
opener and CLI. Audit native and other writable consumers before
allocating a bit or writing a descriptor, and test fresh import at each
guard cut.

`with_exported_ingest_inspection` takes a local diagnostic import record
before it opens the exported singleton. The callback consumes the read-only
Pool and must finish all member I/O before returning. The import helper
then releases only the exact import record; if both the callback and the
release fail, it reports both errors. This excludes competing local
imports, not native writers. The caller must exclude writes outside local
import.

Before Store replay, closed inspection also checks that the raw member
identity matches the labels and that the destroy witness is clear on the
same handle. Intact labels alone cannot rule out an interrupted destroy.

For the first singleton, install the guard while the Pool is exported,
under a dedicated offline operation. Hold the exact member and exclude
existing writers through the last readback. The userspace import record
alone does not establish exclusion against the native carrier's block
claim. Verify both custody boundaries before enabling this operation;
do not expose it through ordinary import, export, or repair.

Keep the exact local import record for the entire operation, including
member acquisition and release. On Linux, use the existing native
ordinary member claim as the candidate for lower-device exclusion. It
checks the actual block device, restricted writer accounting, and absence
of partition aliases. The offline operation must run on that claimed
member and revalidate the Pool and label bytes there. Do not pass an
unrestricted writable descriptor back to the CLI or reopen by path to
write. Release the member after the I/O and final readback are terminal;
only then release the import record. Neither claim alone proves both
forms of custody. A regular file remains useful for label-cut tests but
does not qualify this native block custody path.

`RecoveredIngestDrain.GuardCustody` checks the acquisition and release
order. In the model, a verified member claim follows the import record,
and neither claim can be released while label I/O is outstanding. It
assumes the native claim actually excludes writes; it does not prove
that the installer holds it.

Do not substitute userspace `O_EXCL` for verified write exclusion. On a
disposable 64 MiB Linux loop member, an ordinary writable open and a
writable `O_EXCL` open coexisted in either order; a second `O_EXCL` open
failed with `EBUSY`. The probe did not change any member bytes or run
the native module. Linux log SHA-256:
`773a35c01c6b59388e130601ddb2730f10774d7f04fc1c60fb25110076ae5034`.

Extend the [native block custody trial](../../validation/ublk-to-native/README.md)
to test the installer on the retained member. A live ordinary writer
must make installation refuse before the first label write. While the
installer holds both claims, test that a competing import and native
attach cannot obtain write custody. When write exclusion is ineffective
or the device identity differs, refuse without changing the image.
Reacquire after release and test interruption between the label writes.
This is a one-time operation: do not add a kernel round trip or an
import lock to the steady-state ingest path.

Use the existing label encoder to derive a marked image that changes
only the incompatibility flag and the checksum that covers it. Keep the
same Pool, member, topology, layout, roster, and exported state. Write
only the encoded discovery records, not the surrounding label region.
Write and verify the backup first, then the primary. After the second
barrier, read both exact marked images on the retained handle. Never
select debt from a successful write call or from a single marked copy.

| Cold observation (primary / backup) | Dedicated offline operation |
| --- | --- |
| Exact old / exact old | Start at the backup. No ingest debt is authorized. |
| Exact old / exact marked successor | Verify the backup is the exact encoding derived from the primary. Write only the primary; then verify the pair. |
| Exact marked / exact marked | Verify both after a barrier without rewriting either. Open only through the protected startup path, which must still authenticate the selected root. |
| Anything else, including a torn mate or a different valid label | Refuse without rewriting either copy. Do not treat this as an empty hold. |

The mixed pair is a provisioning cut, not an ordinary import view. A
short first write can leave a legacy witness readable; this is safe only
because no ingest debt can have been selected at that cut. Once the pair
is marked, losing either copy must never restore legacy access. The
first implementation does not automate recovery from a torn mate. An
uncertain write fences the operation; a later exclusive owner must
classify the media again, not resume from the last issued write.
Revalidate the selected root on that owner before taking on any debt;
the guard does not attest to the root or the available space.

`RecoveredIngestDrain.InstallGuard` checks these decisions given exact
observations. It does not establish exclusive custody or media ordering.
No incompatibility bit or installation command is allocated by this
design.

A Linux file-backed test used an unassigned bit to exercise the ordered
writes. After a short backup write, read-only open still saw the legacy
frontier and pending deletion. The test reset that cut before exercising
the exact old-primary/marked-backup pair. The ordinary Pool writer
refused that mixed pair, the settled marked pair, and either surviving
marked copy, without changing the member image. Prefix writes preserved
the independent commit-area bytes. This is a byte-cut test of Pool
admission, not an installer or a physical power-loss test. Linux log
SHA-256: `cb921d7f1043226ce575286ef810c6524676d0b0165f9953f368698025e96ff2`.

The ordinary native filesystem and block-volume entry points both call
`Member::clean_identity` before reading the receipt selector. That path
requires identical label prefixes and exactly `POOL_LABEL_V1` in the
incompatibility mask. The source therefore rejects a split or a marked
singleton before native recovery writes. This is a source audit, not a
boot or mount result. Other native entry points are not covered.

Do not ship an allowlist-only change. Userspace `Pool::export` and the
administrative device-state publisher rebuild labels through
`Pool::build_label_with_state`, which derives the incompatibility mask
from runtime state. A private Linux probe added only a test bit to the
allowlist: open kept both marked copies, but export and administrative
publication each dropped the bit from both copies. The guard object
remained exact on reopen. The separate CLI label export derives its
successor from the selected label and keeps that mask; this does not
protect the Pool rebuild path. Probe log SHA-256:
`cf52e4ceb4ca80648904ba8f4d4da9da8fec81c27651bc94617aff3e151bf71c`.

The common Pool label builder now retains the persistent incompatibility
mask from the selected label family. Import refuses disagreement about
that mask across selected members. The administrative-offline bit still
follows live device state and can clear when the member comes online.
Ingest activation still needs custody and readback through the dedicated
installer. A successful export or repair must not leave a
legacy fallback while any selected root can contain ingest debt.

**Is this good enough?** Charge the guard once per enabled Pool, with no
label work on the per-stream or per-write path. If an install or repair
path cannot preserve the guard without adding publication work to each
checkpoint, keep direct placement instead. Do not trade a short warm
write for another compatibility scan on every import.

## Make restart use the same space

An ordinary append grant that fits once does not fund arbitrarily many
crashes. A drain can consume a prefix, crash before selection, and return
with both an unfinished obligation and less free space. Start with staged
bodies that already satisfy final placement. Use the durable record to find
their verified births without a scan; commit their mappings through the
ordinary publisher. Final control writes need the same restart property:
their reserved range or exact re-entry identity must be known before issue
and legal to reuse once custody ends. Do not fall back to appending another
copy of a prepared prefix. Until the allocator can prove that restart
property for control records too, a residual reserve cannot enable a
replayable acknowledgement. The first implementation may have no eligible
geometry. Fence on uncertainty and report the shortage; do not promise
progress through lost media.

| Cut | What a fresh owner can do |
| --- | --- |
| Before a durable head advance | Ignore the prepared interval as replay authority. Keep any attempted occupancy until safe reuse. |
| Durable head, before final root selection | Revalidate and restore the unpaid finishing bound. Resume only through the reserved path; do not let an ordinary writer take it. |
| Final root covers the interval, before durable log retirement | Do not replay covered effects. Keep the remaining retirement reserve and the log region pinned. |
| Exact durable retirement, with provider custody ended | Release the corresponding liability. Do not free physical bytes that are still linked or whose births are not reusable. |

Those conditions do not require two root publications. For the first
whole-stream singleton, [select logical retirement with the completion](#retire-the-frozen-head-in-the-completion-root).

A clean stop or crash does not manufacture evidence of request completion.
A new owner may rely on the kernel release or provider fence it actually
observes, not on loss of contact with the previous process. Don't recycle a
stream ID, a log position, or a staged birth from an earlier incarnation to
make a retired sequence appear current. Treat selection uncertainty through
the existing strict recovery path. Nothing here changes dirty close errors,
allows a weaker sync at saturation, or publishes an `fsync` from unselected
staged data alone.

### The current singleton publisher does not reuse an unselected prepare

The ordinary raw singleton publisher verifies the current predecessor,
then allocates a generation and appends the root and its prepared receipt.
Reopen can recover the predecessor without recovering a retryable append
reservation. Completing a partly selected multi-member decision is a
different authority path; it is not permission to promote a wholly
unselected singleton prepare.

Two Linux loop trials [measured the same new control occupancy on every
attempt](../../validation/performance/hosted-singleton/DIRECT-INGEST.md#retry-an-unselected-control-append).
The first two attempts prepared the exact same root payload and faulted
before selection. Each used a fresh root and receipt birth. Cold reopen
kept the predecessor. Only the third attempt selected the successor.
Reusing staged data does not fix that control-space leak across retries.

Keep the current publisher for direct ingest. Before enabling replayable
replies, require an exact re-entry contract from the Pool control allocator:
identify the held range and original operation before issue, verify any
prepared births against the same selected parent and closure, and bound
both retry and cleanup without spending a fresh ordinary prefix. If the
exact prepare is incomplete, use only a separately proven safe, reserved
retry range; otherwise refuse this geometry before acknowledging. Do not
pick a prepare by equal payload bytes, by the newest record, or by the
presence of a valid receipt alone.

### Bind receipt authority before acknowledging the stream

Price receipt generation publication separately from the root and its
prepared receipt. The ordinary Pool allocator advances past the entire
durable generation ceiling on writable reopen. Its next allocation can
append and sync a new ceiling before the root append even starts. Both
[retained control traces](../../validation/performance/hosted-singleton/DIRECT-INGEST.md#retry-an-unselected-control-append)
show that write on every attempt. Reserving more general-purpose
generations in the old owner does not give the new owner a retry identity.
Keep the ordinary burn-on-reopen rule unchanged.

The first candidate needs one Pool-selected, write-once completion
assignment for the exact interval it will acknowledge. Bind the receipt
identity, stream birth and interval, exact dependency closure, and
reserved physical ranges. The completion's expected predecessor is the
exact selected root that carries the assignment, not the earlier root
used to publish it. Obtain that identity from verified selection. If the
completion encoding depends on that root's digest, bind the deterministic
encoding inputs rather than including a self-referential digest. Fund,
publish, and verify the assignment before the head acknowledges the
interval. The assigned generation must be newer than the predecessor's
receipt and excluded from ordinary allocation, including allocation for
the assignment's own publication. Keep the physical ranges out of
ordinary placement and reclaim. For the first trial, serialize any
commit that would replace the assigned predecessor or change its
dependency closure. That includes unrelated writers if they share that
exact selecting root. Neither a later generation nor an equal payload
transfers the assignment.

On recovery, read the selected assignment and current selector first.
If the exact completion is already selected, finish retirement without
issuing another root or allocating another generation. If the predecessor
is still selected and the exact prepare is intact, the recovered Pool
owner may resume only that assignment, after validating the receipt and
its exact births and proving the previous provider's custody has ended.
The ceiling remains a validity check, not permission to reissue a
generation. There is no general API to reclaim a burned number.

A torn prepare needs its own recovery argument. Before admitting the
head, prove either that one reserved, still-unselected range can be
restored to the exact assigned bytes repeatedly without aliasing any live
birth, or that the selected predecessor protects a different bounded
completion protocol. A finite list of fresh retry slots is not a bound
on repeated recoverable stops. Keep replayable replies off when this
argument is missing; if an already acknowledged stream hits an unmodeled
or inconsistent state, fence new writes and preserve its debt for
recovery rather than dropping it. No current carrier implements this
completion assignment.

#### Bind the assignment without storing its own receipt digest

Keep the assignment in the typed canonical Pool root that freezes the
stream. Use one bounded, versioned record. An absent record is not an
empty hold when a selected frozen head requires it. The first carrier
admits one assignment and no change of member, topology, or policy while
it is live.

| Store in the assignment | Recover from the retained owner |
| --- | --- |
| Pool and member identity, topology, stream birth, terminal head identity and exact interval | Verify the retained member and the selected typed composition before binding the assignment. |
| The containing root's expected Pool generation and raw root and receipt birth numbers, allocated for this publication | Match the observed numbers and take the actual predecessor receipt digest from the verified selector and exact records. Do not store that digest in the root it authenticates. |
| Exact dependency identities, or references to immutable roots that authenticate the same bounded closure | Resolve those identities through the selected inventory and authenticate the frames on the retained member. Physical offsets of existing dependency records are observations, not durable identity. |
| Completion's assigned record births and receipt generation, framing version and deterministic inputs, and exact reserved workspace ranges | Rebuild the same framed image from the bound predecessor and dependencies. Revalidate alignment, exact fit, and exclusion of the reserved ranges in every recoverable view before any write. |

Reserve the enclosing publication's own record births after settling
any earlier refill or administrative writes. If the owner cannot keep
those births for this publication, do not select the assignment. The
completion has a separate receipt generation. Do not use the Pool's
semantic generation, a Store record number, and a receipt generation
interchangeably. Copying an old assignment into a newly born root does
not renew it. To change it requires a new admission, not a second use
of its generation or workspace.

For the first singleton, identify a dependency by its key, member-local
birth and authenticated content, scoped by the selected Pool, member and
topology. Verify both the payload and its placement receipt where the
contract requires an exact receipted dependency. A content digest or an
ordinary immutable-object reference alone does not distinguish an
equal-content replacement with a different birth. When inventory
relocation preserves a verified birth, use its resolved address rather
than rejecting it solely because the offset moved. This does not allow
topology change, substituted bytes, or reuse of a different birth.
Check that the resolved set is exactly the required closure; a successful
check of a subset is not enough. Keep a bound on dependency count and
framed bytes so an untrusted descriptor cannot enlarge the verification.

Closed Runtime inspection now tests this binding with a fixture-only
envelope around the typed composition. Pool first authenticates the
selected root and receipt. Runtime then checks the envelope's Pool,
member, topology, semantic generation, and enclosing record births. It
uses the encoded hold, landing range, predecessor inventory identity and
exact terminal-record reference, not caller inputs. The inventory identity
is the existing member-scoped span selector seal, which binds the selected
descriptor and its inventory. A different selection cannot pass on matching
geometry alone. The closed reader checks for two aligned slots outside
the hold, append window, inventory metadata and every retained frame. The
check walks the already recovered history in memory, then rereads the fixed
selectors once for both ranges. This admits only a closed predecessor
with an unoccupied landing; it does not authorize an install or recognize
an installed completion. The terminal record sits under the dataset and
stream birth's key and binds the filesystem root's key, digest and
generation. Its payload and receipt births must precede the enclosing
root. Only that record supplies the byte map. `TFSIFRZ2` names the
destination inode and inode generation and gives its final logical length.
Each row gives a positive logical length and names one whole receipted
object that predates the terminal record. The first offset is zero; each
following offset is the previous end. The reader rejects overflow and
requires the last end to equal the logical length. It checks each encoded
object length independently, verifies identical repeats once, and rejects
conflicting identities. The earlier experimental terminal format did not
bind the destination or logical lengths and is not accepted here.

One 8 KiB terminal record and up to 64 rows share 256 positioned requests
and 8 MiB of framed bytes. The envelope cannot raise those limits. They
do not bound the preceding Store replay or typed composition checks.
This verifies the selected terminal record, not that a live publisher
has frozen its head or stopped further advances. The envelope does not
reserve the range or authorize a write. Ordinary Runtime refuses it.

Keep the canonical selection small and pay the extra pair of frame reads
only at closed inspection. The flat map bounds memory and avoids a second
map copy. It is not a large-stream format: a wider carrier needs a bounded,
authenticated map root and worker credits, not a higher singleton cap.

The assigned workspace is different: its addresses are part of the
contract, not a lookup result. Moving a dependency does not move the
workspace, and spare bytes elsewhere do not replace it. If the previous
recoverable inventory can still allocate or replay the proposed range,
first publish and settle an inventory that excludes it. Do not count the
assignment's own root as proof of that exclusion. On cold reopen, verify
the same ranges against the selected inventory and every still-recoverable
predecessor. Do not allocate another range on a mismatch.

The successor may carry the now-known predecessor receipt digest: it is
not the successor's own digest. Bind it and the frozen assignment identity
to the completion and its retained charge, so recovery does not have to
read a retired log to identify the work. This does not make the successor
selectable before its inventory and receipt are both verified.

Verify the bounded closure and the workspace once at assignment and
again on recovery, not on each streaming write. Reuse the inventory
already loaded by startup rather than persisting a second physical map.
That keeps CPU and I/O bounded on inexpensive hardware. Peers must not
serialize on a cluster-wide dependency walk; this singleton proof does
not qualify a distributed or recurring ingest path. If the closure
requires scanning unrelated data or cannot be bounded at the declared
guarantee, use direct placement. No format bit or wire encoding is
allocated by this design.

`RecoveredIngestDrain.BindFrozenAssignment` checks the identity and range
rules given an authenticated root and verified inventory. The first
carrier test must compare relocation with replacement at equal content,
and refuse an assignment copied to a new root birth or redirected to an
equally large range. Refusal must leave the image and both queues
unchanged.

The closed Pool can verify a batch of plain receipted dependencies. It
compares both record births and the expected digest of the receipt wire,
then checks that receipt against the payload. On a 64 MiB Linux
file-backed singleton, it accepted a relocated frame at the original
birth and refused the original identity after an equal-content
replacement. It also refused a mismatched receipt digest. Inspection
left the member images unchanged. The test did not verify a whole
descriptor, its closure, or its workspace. Linux log SHA-256:
`40caa3948a71fb403831f7bdc47e920ee5f0790269d756ab394625ecf40c8fa9`.

The batch takes one budget for positioned read requests and framed bytes.
It accepts at most 64 sorted, unique keys, checks the pending handoffs
once, and charges the total before reading any dependency frame. Charge
the whole admitted batch even if a later read or verification fails; an
error cannot refill the budget. The Linux test admitted an exact fit and
refused a budget short by one request or one byte before reaching an
intentionally mismatched receipt digest. This bounds dependency reads
after startup replay; it does not authenticate the completeness of a
descriptor or bound replay itself. Linux log SHA-256:
`463c87caa4154cb5d13c414e59091cdedb3cc2e69d39bac5068fc49487e0ec85`.

#### Retry in a range excluded from ordinary replay

Reserve one fixed physical range in the selected assignment. Align and
pad the reservation so an interrupted transfer cannot damage a live
neighbor in its failure unit. Exclude the entire range from ordinary
append, reuse, and replay under every predecessor that strict recovery
can still choose, including selector repair. A range that is free only
in the current in-memory allocator is not eligible. Verify both the
reservation and these exclusions before the durable head can advance.

A checkpoint staging gap does not prove that exclusion. The current
Store planner protects retained records, selected checkpoint metadata and
the replay prefix through its stop header. It can offer bytes farther
along the same active window because a checkpoint stages under the
exclusive owner and can change the window at selection. An ordinary
append recovered from that same predecessor can still reach those bytes.
The Linux regression filled a sector from that gap through a normal
append after reopen, then reopened again and verified both the predecessor
guard and the new record.

Closed startup can check one aligned range against a settled checkpoint.
It excludes the whole append window, the checkpoint metadata, and the
records already loaded in the retained inventory. It rereads only the
fixed span and receipt selectors, not the inventory. The inventory walk
is in memory and belongs to cold startup, not the streaming write path.
The check assumes continued member custody. It neither charges the range
nor prevents a later checkpoint from changing the geometry.

A separate Store trial installs one held range in the authenticated
checkpoint inventory. Every ordinary userspace successor carries that
same range and excludes it from staging, relocation and the new append
window. The wire extension is 16 bytes plus a marker in the existing
address-width byte; the legacy inventory decoder rejects the marker.
Only the fixture installs a hold. This does not establish a native
installer or retirement. Closed Runtime inspection now requires the
range named by the selected envelope to equal that installed hold.
A free range, a subset, or a partly overlapping range does not qualify.
Store replay has already checked the hold against retained records and
the append window. The equality check rereads the fixed span and receipt
selectors without walking the history again. It grants no write authority.

Writable Pool reopen refuses a recovered hold before receipt repair or
deletion cleanup. It checks the Store state from the actual opened handle
without another scan. This keeps restart closed on a fixture hold; it does
not stop a writer that was already open, and does not replace native claim
or old-reader admission checks for a future installer.

On Linux file and loop members, the check accepted the proposed range
under the settled predecessor and refused it once the successor inventory
retained a frame there. Mixed selectors and a selector change after open
also caused refusal. A separate Store test refused overlap with a
retained log, the selected descriptor, and the ordinary append window.
The closed Pool checks left the image unchanged. Linux log SHA-256:
`4e4c1b2a0b5c0a2ff517304873193a727cb0d984363c396c3c8fc5251667dc31`.

For ingest, check the proposed aligned range against the **whole**
ordinary append window, not just its written prefix. Also exclude the
selected descriptor, retained births (including history and unresolved
handoffs), and any additional interval reachable through a surviving
selector. An unsettled selector is a refusal on the first carrier.
Keep the range out of subsequent checkpoint staging and successor append
windows until exact retirement; a gap returned once does not persist that
exclusion. Reuse the authority and range information from the retained
owner's replay. Do not rescan media or copy the staged stream to obtain a
second observation of the same geometry.

If the exact predecessor is still selected, reopen the same assignment
only after the previous writer's custody has ended. Reconstruct the
complete framed image from the assignment and its protected inputs:
same addresses, births, receipt generation, dependencies, and framing.
Rewrite only that range, then seal and reread the exact image before it
can become selectable. No intact header, matching payload checksum, or
partial readback can replace this check. A tear may leave any contents
inside the range; ordinary replay must neither scan it nor stop at its
damaged bytes. Do not repair the tear by appending to the ordinary tail
or advancing the receipt ceiling. If selection is unsettled, resolve it
before rewriting; if the completion is selected, retire instead.

Use the existing Pool authority for the transition from reserved bytes
to selected records. The current raw span inventory excludes held ranges
when placing a checkpoint, but that is not a recovered ingest reservation.
Nor does the ordinary singleton receipt publisher select a completion
from an excluded range. Do not attach this range to one selector and its
root to another unless strict recovery already verifies the exact pairing
at every interrupted selection. Refuse if a recovered root cannot resolve
its reference, or if an allocator can reuse the range while recovery
still needs it. Do not add a separate selector or weaken strict import
to make this geometry eligible.

Current raw import recovers the span inventory and receipt selector
separately. It scans the recovered inventory and append ranges, then
looks up and verifies the exact receipt birth named by the receipt
selector. It does not require the two selector generations to match.
Read-only import does not repair either selector. The writable sync
path repairs each from its own surviving choice.

A Linux regression on a 64 MiB file-backed singleton used the real Store
open path with synthetic receipt bodies. The old inventory with three
valid successor receipt selectors refused read-only and writable open
because the successor birth was absent. The new inventory accepted the
predecessor receipt it still retained. With one damaged copy of each
selector, read-only open returned that same receipt and guard without
repairing the slots. Writable sync repaired the slots without changing
the chosen inventory or receipt. Log SHA-256:
`e868a5042c7851deea4f5ef46509c2381bd28b3f3da7e6f84282c3216ea41f3e`.

#### Publish reachability before choosing the completed root

At `tidefs/tidefs@f796dc10f`, `scan_block_device_for_index` starts with
the selected inventory and adds records from its recovered spans.
`apply_raw_receipt_selection` finds the named receipt birth in that
history before doing an exact frame read. It fails if the birth is
absent or retired. Neither it nor the strict Pool root reader searches
an excluded range for a plausible receipt. The regression above is the
control: the old inventory cannot open with the new receipt selected,
even when all receipt selector copies agree. Keeping that inventory
unchanged and pointing the existing selector at an excluded receipt
does not work. Don't add a side lookup or a second choosing record to
make it work.

Use the same canonical receipt selector to choose the freeze root. Its
receipt authenticates the composition, which names the exact terminal
birth and receipt. The append cursor locates records; it does not choose
the freeze. The closed reader requires a clean stop in the ordinary
append window even when a tear leaves the selected receipt and its
dependencies intact. Keep this check. Put unselected retry bytes in the
held range outside ordinary replay so they cannot obscure the stop.
If the chosen root needs a damaged record, refuse even if the
predecessor is readable. This assumes the fixed selectors remain
recoverable under the admitted fault. It does not authorize dropping an
uncertain suffix on an ordinary writable open.

Select once at freeze, not once per candidate append. That keeps the
fixed selector I/O off the streaming hot path. Charge bounded closure
verification separately from ordinary replay. The singleton serializes
canonical root selection; account for that wait, the frame reads, and both
freeze and drain in any equal-guarantee comparison. Do not copy this
singleton ordering onto each client of a wide Pool.

For the first private trial, use the existing selectors in order. Let
`I0` be the predecessor inventory, `I1` an inventory that adds the sealed
completion, and `R0` and `R1` the exact predecessor and completion
receipt choices. `I1` changes reachability, not the logical choice:

1. Select the assignment before acknowledging the interval. From that
   exact predecessor, bound the successor inventory, its descriptor,
   the new frames, and the space to retire the completed interval. Bind
   the Store frame numbers as well as the Pool receipt generation. Start
   with one protected singleton. Once the assignment is selected, keep
   both cleanup queues stopped and block ordinary appends and unrelated
   span changes until retirement. The separately funded head must not
   advance the ordinary append frontier or consume an assigned birth.
   Do not return a serving owner while `I1` makes unselected records
   reachable. Refuse if the plan cannot stage the full inventory and
   frames outside every surviving predecessor view's append window and
   live ranges. A virgin append window that reaches the end of the member
   may need to be narrowed and settled before the assignment can be
   selected. Keep the new frames outside `I1`'s append window as retained
   births. Reuse staged payload births that already meet final placement;
   don't reserve or write a duplicate payload just to publish reachability.
2. With `I0/R0` still settled, write the deterministic prepare, seal it,
   and reread the exact frames and inventory. Install `I1` through the
   existing span selector. Preserve every birth needed by `R0`, including
   the assignment and all its operands. Use fresh keys for new dependencies;
   a second physical birth under an old dependency's key is not enough.
   In `I1/R0`, the strict reader must still return the old composition.
   The successor root frame can shadow the old indexed root only if the
   existing receipt-bound read still resolves `R0` and the protected
   opener checks the exact predecessor birth and dependency closure.
   Equal payload bytes alone do not satisfy that check.
3. Before writing even the `R1` witness, verify both span selector copies
   name `I1` and that the recovered view can resolve the exact `R1` prepare.
   Then use the existing receipt selector to choose `R1`. On cold `I1/R0`,
   never rewrite the now-indexed frames; authenticate the installed
   candidate and proceed only with that selection. On `I1/R1`, resolve
   retirement from the exact selected completion, not by running the
   operation again. Refuse `I0/R1` rather than completing a guessed
   inventory or rolling back the receipt. Before proceeding from a repairable
   partial choice, validate the exact surviving view and its references,
   use only its existing mate repair, and verify convergence. Do not repair
   past an unresolved or contradictory pair and do not rewrite an
   inventory or frame still reachable from any surviving selector.

   The Store's existing receipt selector now rechecks both fixed span
   copies before it writes a witness for an inventory-only prepare. It
   compares the retained choice without rereading the inventory. A
   mismatched copy fences the owner until reopen. This gate does not
   install `I1` or establish custody for a held range.

An external payload pointer would not solve this on its own: a control
root and receipt would still have to reach selection, and retrying an
ordinary control append spends a fresh prefix. The ordered trial reserves
addresses for the control frames too.

Keep the completion landing range separate from the exact selected hold.
`I1/R0` still needs the old root's exact hold, and the inventory decoder
rejects retained records that overlap it. Reserve the landing slots and
both encoded inventories before the first write. Count each slot's full
frame, and count the descriptor and aligned inventory for each image.
The landing slots remain outside both ordinary append windows. `I1`
names those same frames; it does not copy them again. A future installer
must also prove custody and fund retirement before selecting the
assignment. The fixture verifies layout and selection, not that grant.

#### Verify the installed prepare against the frozen assignment

Do not treat an occupied landing or a valid child receipt as a completion.
Store can verify the exact frame births, the receipt's prepared flag and
parent birth, and that its bytes authenticate the root frame. It cannot
tell whether that root completes the assigned filesystem operation.
The current signed rebake path verifies that meaning separately, then
Runtime encodes the next typed Pool composition and Store selects it.
Keep that ownership split on cold recovery.

Bind the expected completion in one direction. The selected predecessor
commits to the exact immutable final mapping and typed filesystem root
reference, their bounded receipted dependencies, and the inputs that
fix the completion: assigned births, placement receipt generation,
landing addresses and the resulting member record frontier. Fix or admit
those inputs before selecting this closed assignment. Cold recovery must not
allocate a generation, sign new filesystem bytes, or pick whichever
mapping it finds in the landing. From those inputs and the verified
predecessor, Runtime can construct the expected composition, including
the exact stream closure and remaining charges. The completion may bind
the now-known predecessor receipt digest. Do not put a hash of this final
completion or its receipt in the predecessor: that would make each
root's digest depend on the other. The receipt for the completion then
authenticates its canonical bytes using the existing canonical format.
Reject a plan if its inputs cannot fix those bytes without trusting any
part of the prepared pair. A digest of the immutable mapping is not a
substitute for its retained birth and checked receipt. Fixing the final
mapping this early is a restriction of this closed trial. Do not put
rebake work on the replayable reply path. That path needs a durable
source and funded completion credit before replying, not an already
rebaked mapping. If the background worker computes the mapping later,
bind it under the existing canonical selection before installing `I1`;
charge that publication to the background operation, not to each append.

Classify the two slots from the same settled inventory and exact selected
predecessor. Use the recovered history to check every framed intersection,
including retired records and frames starting before a slot. Compare the
span and receipt selections on the retained member before accepting the
observation. Separately bind the inventory choice: require the exact
assigned `I0` or its intended immediate successor linked to `I0`, not
just a higher epoch or the same hold. For the closed trial, `I0` can be
settled before the assignment is appended in its window, so the
assignment can name `I0` without a self-reference. Do not adopt a newer
choice mid-check. The link proves ancestry, not that `I1` contains the
intended state. Check its assigned metadata address and append bounds,
and the predecessor's recorded closure and charges, independently of
the two frames. A correct pair in an unrelated inventory is a conflict.

The closed reader now distinguishes a settled descriptor linked to the
assigned inventory from an unrelated descriptor. It derives the parent
identity from the already authenticated link and rechecks the selectors
before reporting the distinction. Both cases still refuse. Recognizing
the parent does not authenticate the assigned successor geometry or
either prepared frame, and the reader does not follow the older pointer.

At the closed Pool boundary, the installed-pair check takes an independently
derived root, the frozen receipt plan, both assigned births, and the exact
successor metadata and append ranges. The plan uses the existing strict
receipt encoding with its two payload digests zeroed. Pool fills both
digests from the derived root, without rerunning the placement planner or
reading candidate data to construct the expectation. It checks every
retained frame that intersects the two landing slots. Only the exact pair
can reach bounded frame readback, strict receipt verification, and the
fixed-selector recheck.

Closed Runtime derives the prepared composition from the selected
predecessor and the assignment. The assignment binds the new typed root's
digest, exact receipted birth, the pre-append record frontier, and the frozen
receipt plan. The prepared bytes carry a distinct marker and the already
selected receipt digest. Ordinary root decoding cannot treat those bytes as
a selectable composition. After checking the pair and reading the exact typed
object within the same dependency budget, Runtime still exposes only the
predecessor. This checks the typed object's bytes, not its signed filesystem
graph or the stream's retirement and charges.

Reserve record births before publishing the frozen root. A generic Pool
drain after publication can append deferred accounting records and spend the
assigned birth. The verifier refuses that shifted frontier instead of
replanning around it.

| Landing under the selected predecessor | Recovery result |
| --- | --- |
| Neither slot intersects any retained frame | Unused in this inventory. Ignore the slot bytes, which may contain a torn retry. This is not permission to write. |
| Exactly the assigned root and prepared receipt occupy their respective slots | Verify both complete frames within their slot budgets. Match root bytes to the expected composition and the exact receipt to its assigned identity, generation, roster and selected parent. Preserve the predecessor's whole closure as well. If all checks pass, report an installed prepare; a later custody-bound attempt can verify and select it without rewriting. |
| Mixed selectors, a partial pair, extra intersecting rows, wrong births, damaged frames or an inconsistent completion | Refuse. Do not search other births, free the slots, repair a selector or fall back to treating the landing as unused. |

Scan the already recovered history once, retaining at most the two
expected locations. An unused landing needs no frame reads. An installed
one adds at most 8 KiB of framed reads to the closed inspection budget;
neither path adds work to streaming writes.
This favors inexpensive members without making replay constant-time.
Do not turn this singleton pass into a cluster-wide checkpoint scan:
wider carriers need member-local bounded lookups under the same selected
identity. The design has no measured advantage over equal-durability
OpenZFS or Ceph and does not change the mounted performance gate.

#### Validate signed state and frozen stream coverage separately

An exact prepared pair proves which bytes the assignment intended. It does
not prove that the typed filesystem root is signed, that all its dependencies
are reachable, or that its file contains this stream. A valid signed graph
can still describe a different write. Check all three before handing any
completion evidence to a later custody-bound attempt:

1. **Runtime** binds the exact predecessor, terminal head, read-only member,
   and assigned typed successor. Keep the terminal mapping in logical order;
   sorting and deduplicating frame reads must not replace the mapping used to
   check coverage. Runtime exposes only the predecessor, even if all the
   checks below pass.
2. **Filesystem** verifies the successor under the caller's root
   authentication key. Extract the read-only graph walk from the signed
   rebake fixture rather than moving its worker, signing, or publication code
   into Runtime. Reuse its authenticated transaction envelope, metadata and
   namespace checks, and content layout and chunk checks. The filesystem
   checks receipt generation where the layout names it. Pool resolves the
   exact protected births from the recovered inventory and verifies receipts
   and payloads; a missing assignment operand is not a request to read the
   latest object under that key. Do not follow redirect targets or paged
   manifests in this trial. Keep existing signed-rebake graph caps.
3. **Filesystem** compares the verified destination graph to the selected
   base and ordered stream. For the first direct-reuse carrier, bind one
   existing empty regular file in the assignment. Admit only whole, plain
   staged chunks that already have the final file's identities and can cover
   its entire `[0, final_size)` without holes. Include the logical lengths,
   not the encoded frame lengths, in coverage. Match the destination inode
   and each normalized `(offset, length, exact receipted object birth)` in
   order. Refuse other file or namespace changes in this carrier. Check the
   empty base and unchanged state against authenticated predecessor state, not
   an assertion in the prepared graph. A general rebake that changes chunk
   boundaries or copies bytes needs a separate bounded equivalence check.

One read ledger covers the frozen head, both filesystem graphs, and the
coverage operands. Keep the existing 256-request and 8 MiB framed-byte
ceiling for the first carrier; a graph that doesn't fit refuses. Charge
before issuing a frame or batch, including failed reads. Use checked bytes
already held by the graph walk to compare logical rows; do not reread the same
chunks just to prove coverage. Any reused observation must name the same
protected birth and receipt under the same retained member. Drop all evidence
on failure; the later owner must establish custody and recheck the selected
identities. This ledger does not bound raw inventory replay or the ordinary
typed-root catalog open, which are separate costs.

Closed Runtime now hands an installed prepare's read input to a callback on
the retained Pool. The selected assignment declares any additional exact
births needed by the two graph walks. Runtime keeps the terminal key order
separate from the sorted, deduplicated read batch. It can hand off the typed
successor and already verified terminal operands once without rereading them;
other reads must match a declared birth and spend the remaining budget. This
handoff does not authenticate filesystem signatures or establish coverage.
Linux graph inspection verifies both signed graphs under the supplied
key. It reports no graph for an unused landing and refuses a bad signature
even when the prepared pair passes the raw checks.

A separate Linux coverage check accepts one previously empty regular file
with the exact ordered plain chunks. The target's size and data version
may change; its other signed inode fields, all other inodes, and the
logical namespace must match. The signed superblock may advance its
generation and add the exact file length to logical usage. Its remaining
fields must match. The check refuses snapshots, extent maps, other
nonempty file content, orphans, quotas, reservations, and any selected
reclaim index or indexed companion work it would need to interpret. It
does not select the successor or authorize retirement or acknowledgment.

#### Recheck coverage under the owner that can select it

Treat a closed inspection result as a diagnostic, not as evidence a later
writer can redeem. The local import record excludes other local imports,
not native writes. The selector owner must hold the exact import record
and verified lower-member write exclusion from the first check through
terminal I/O. It must not open the path again, convert the read-only Pool
into a writer, or return an ordinary writable Pool while the hold is live.
Ending either claim invalidates every observation from that operation.

On the retained member, recover the settled roster and clear destroy
witness, then bind the selected predecessor receipt, its frozen assignment
and terminal, the installed inventory, and the derived successor receipt.
Check both closures and the signed coverage under that custody. Use one
cumulative read grant for the owner's check, including the final selector
readback. Reuse verified observations while the same owner retains custody
and their exact identities still match; a new owner must verify them anew.
Before issuing the receipt witness, verify both span copies name the exact
installed inventory and the receipt selector is still settled on the
predecessor. A conflicting or partial receipt choice goes through cold
classification, not another witness write based on cached coverage.

The successor must carry exact whole-stream retirement and retained-range
charges in the selected composition. The installed inspection pair now
checks a record for the exact closed head and its assigned ranges. It is
not a selectable successor and does not establish physical reclaim or
reply eligibility. The owner must also
fund the remaining selector writes, bytes and barriers, and preserve the
nonoverlapping ranges reserved for retirement. Take the remaining credit
from the selected assignment, not from spare capacity discovered after the
freeze. If any check or coordinate fails, issue no new witness. After a
write with an uncertain result, fence this owner and recover the exact
selector choice. A witness alone does not release space or send a reply.

`IngestCompletionWorkspace.PreWitness` checks the conjunction of retained
custody, fresh identity and coverage, settled selectors, retirement and
funding. It assumes the carrier verifies those inputs; it is not evidence
that lower-member custody, selector writes or crash recovery work.

**Is this good enough?** Keep the final readback bounded and make installed
retry select existing frames without copying stream bodies. On a cheap
singleton, inadequate reserve or too much readback work should force
direct placement before taking on ingest debt. At equal durability,
account for the claim, readback, both selector turns, and later reclaim.
For concurrent checkpoint streams, require independently protected
admission and retirement; do not extend the singleton's pause to a whole
Pool. None of this establishes an OpenZFS or Ceph performance win.

On Linux file and loop members, test an exact signed completion, a correctly
signed graph with reordered or substituted stream chunks, a different inode,
a bad signature, a missing retained row, and exact-fit and one-short read
credit. Each refusal must preserve the predecessor, disk image, and retained
charges. Use chunk contents of equal length in at least one substitution, so
length and signature alone cannot pass. This is future carrier acceptance,
not evidence of selectable completion, retirement or replayable replies.

`IngestCompletionWorkspace.SignedCoverage` models the join: the installed
pair, the verified graphs, unchanged unrelated state, and funded reads are
inputs, not consequences of the signature. Accepted coverage requires the
same inode and an exact ordered list of logical chunk identities. The model
assumes the filesystem normalizes a complete interval without holes and the
Pool authenticates each identity; the carrier tests must exercise both.

**Is this good enough?** Reusing verified chunk identities avoids a second
body pass on a cheap singleton. The restriction turns a large or rechunked
write into a refusal, not unbounded recovery work. On a wider carrier, use
bounded authenticated mapping pages and compare ordered ranges in parallel
under one admitted budget; do not grow the singleton scan or put the graph
walk on each acknowledgment. The design gives no measured comparative win.

The ordered publication model below permits `I1/R0` only for an inventory
that preserves the entire predecessor closure and contains the exact
completion. Different selector generations prove neither. This is a
candidate, not a claim that today's public API implements the transition
or that a cramped singleton has room to stage `I1`. Do not acknowledge
on the strength of the prepare protocol alone.

Cut the first carrier before and between the span selector writes,
between span readback and the receipt witness, during receipt selection,
and before retirement, with both cleanup queues pending. Check exact
predecessor and successor closures, including an equal-body wrong birth
and an unrelated guard. A retry must not grow the ordinary frontier or
receipt ceiling between attempts. Installing `I1` may consume the
assigned Store sequence numbers once; it must not allocate a new set on
retry. A recovered `I1/R0` retry must not rewrite installed records. A
newer receipt with `I0` must refuse without cleanup. Reject
this candidate if it needs another root choice or cannot recover those
cuts within the original reservation. After the receipt witness write,
erase each span selector copy in a separate arm. The survivor must still
name `I1`, whichever receipt wins.

A private Pool test on 64 MiB Linux file and loop block members installed
the successor root and receipt outside a deliberately narrowed append
window. With the old receipt selected, read-only open returned the old
root and its exact dependency with either mixed span pair or the settled
successor pair. The inspection did not repair the span copies. Selecting
the prepared receipt exposed the new root and its already placed
dependency without appending another record or raising the receipt
ceiling. Pairing that receipt with the old inventory refused import. The
unrelated guard remained exact and the committed deletion stayed
pending throughout the successful opens.

The test uses a synthetic root body that names a real receipted object.
It does not prove that the Runtime restores a hold, preserves a pending
volume reclaim cursor, or can retire the interval. It reconstructs
persisted selector states; it does not simulate physical power loss.
Linux log SHA-256:
`662568177654cc20da9bf9056ad51a90430e0c329ff58a161d8d22cc2498d6c4`.

[IngestCompletionWorkspace.v](../../proofs/local-root/IngestCompletionWorkspace.v)
checks that any number of torn rewrites preserves the predecessor, cursor,
receipt ceiling, and bytes outside the range. It also checks that
selection eligibility requires a seal and exact readback, and that a
completed or disputed choice cannot rewrite. The model assumes range
isolation, deterministic reconstruction, and verified authority and
custody. It does not show that the current selectors can install the
pair or that a device confines a tear to that range.

Use the existing publisher as the control. Cut separately during ceiling
publication, before and after the prepare seal, after selection, and
before log retirement. Repeat the preselection cut with the same assignment
and verify that occupied bytes and the ceiling do not advance on re-entry.
Offer a competing allocation to the reopened Pool and check that it cannot
take the held space or generation. Tear the same reserved slot repeatedly
at its header, body, and final record, and include a valid but unrelated
receipt below the ceiling. Test the previous selected view, a recoverable
selector repair, and a failure after the completion is selected. Verify
that the final case retires without rewriting the selected slot. Recover
the exact old or new root and guard on each cut; no new acknowledgment is
valid merely because reopen worked.

**Is this good enough?** Keep direct placement for small syncs and for
members with tight headroom. The candidate pays to encode and verify a
member-wide inventory (up to 32 MiB today) and settle its selector pair
before root selection. Do not pay that bill on every file or checkpoint.
Consider it only where enough already-protected payload can amortize the
inventory, extra barriers, exclusive interval, and retirement against
direct TideFS and matched OpenZFS/Ceph. Use the existing inventory size
limit and a single bounded workspace, not a growing reserve per writer.
A wide Pool cannot serialize its checkpoint workload behind a singleton
drain or encode all members' inventories for each stream. Limit the trial
to one owner and compare the entire interval through recovery and
retirement. This design establishes no equal-guarantee performance gain.

### Retire the frozen head in the completion root

The current filesystem intent owner requires reopen after a failed final
head sync. It cannot append or retire the uncertain head in the same
owner. That fence does not record a successful freeze on disk.

For the first singleton, finish one entire frozen stream birth or do not
use this path. Select its final mapping and a **closed-through record**
in the same canonical root. The record is durable log retirement for
that exact birth and head, not an instruction to append a tombstone on
the next open. Do not try this for a prefix with an uncovered suffix.

1. Stop earlier head advances and end their writers' custody. Bind
   the exact Pool, dataset, stream birth, terminal head identity and
   interval to the completion assignment. Select that assignment before
   a replayable reply. If the bound head is not yet durable, allow just
   that exact head publication under the assignment. Verify it and all
   its operands before replying. Every restart of the assigned
   predecessor must refuse further advances. A volatile writer lock is
   insufficient. The completion root must cover exactly the frozen
   interval and name its final mapping and outstanding physical charges.
   A sequence comparison or an empty volatile queue cannot prove closure.
2. Select the completion through the ordered inventory and receipt
   path. Carry the exact closure and retained ranges in the completed
   root. Use the existing selected receipt to authenticate the root;
   do not require the root body to contain its own receipt digest. A
   torn, unresolved or older choice cannot assert retirement. An old
   selected root still requires the exact log and completion credit.
3. If reopen verifies the completing receipt and root, check the exact
   closure and final dependencies. Do not read the retired log to
   rediscover whether the stream ended. Until the selectors settle and
   prior provider custody ends, neither release credit nor allow reuse.
   At `fbb5d3015`, a surviving old normal receipt copy can still win
   over a newer witness (`raw_receipt_wire::select`). The witness alone
   cannot release anything. Use existing verified mate repair if needed;
   do not allocate another Store birth or receipt generation. After
   settlement, reconstruct the unused completion credit from the
   selected state each time. Do not apply a refund delta on each reopen.
4. Logical retirement consumes no second append. It does not make old
   bytes free. Keep the charged log, metadata and workspace ranges out
   of new append windows and allocation until the existing retention
   and inventory path can prove they are unreferenced in every
   recoverable view, including retained readers, snapshots or clones.
   Staged bodies reused by the final mapping are live data, not retired
   log space.
   Fund that physical cleanup and its control writes separately; it
   cannot depend on first spending the space it is about to recover. Use
   the [reserved inventory turn](#reserve-the-inventory-that-returns-the-log).
   Any later root that drops a reference must either carry forward the
   charge or have exact evidence of physical reuse authority. Reuse an
   address only with a fresh stream birth. The first carrier need not
   recycle a busy log in place, but must bound occupied retired space:
   do not admit a second protected stream until the first workspace can
   safely be reused. If cleanup cannot fit, refuse the protected mode
   rather than drain on borrowed capacity.

The read-only `TFSICMP1` check reconstructs the prepared bytes from the
verified predecessor receipt and terminal. The closure names the dataset,
stream, exact terminal body and receipt births, receipt digest and whole
logical length. It carries the exact hold, landing and installed inventory
ranges, not their aggregate size. The ordinary append window is not a
retired range. These are assignment charges, not the full physical-reclaim
plan: the check does not identify a dead log inventory, reserve `I2`
scratch, or free any range. The existing selector still chooses `R0`.

`RecoveredIngestDrain.WholeStreamRetirement` models the distinction:
matching closure with settled selectors and ended custody permits
releasing finishing credit; it cannot free a range retained by any
recoverable view. It assumes verified bytes, range bounds and custody.

On a private singleton, stop after the successor witness, after either
normal receipt write, and after the final verified selection. Repeat
cold open at the same cut with both cleanup queues pending. Check exact
old or completed composition, unchanged record frontier and receipt
ceiling during reopen and selector repair, and no new replay of the
closed stream. Substitute a partial closure or a wrong birth with the
same sequence; require refusal. Before physical reclaim, a competing
allocation must still see the retained ranges as charged. After exact
reclaim, verify one fresh birth can reuse the space without replaying the
old head. This test remains open; a real closed head, a restorable hold
and a bounded physical reclaim must precede replayable replies.

**Is this good enough?** Removing a retirement append saves a barrier
only if completion already needs the selected root. A narrow singleton
still needs space for the retained log and a funded reclaim turn; use
direct placement when it cannot keep both. A global stream-close gate
would serialize HPC checkpoints on the slowest writer. Keep this trial
local; any wider design must retire independently protected intervals
without losing cross-root retention. Charge the retained bytes, the
admission pause and eventual physical reclaim when comparing with
matched OpenZFS/Ceph. Do not count logical retirement as recovered
capacity or an equal-guarantee speedup.

### Reserve the inventory that returns the log

For the first singleton, choose one no-copy span checkpoint for physical
reclaim. Keep the completion receipt and root selected throughout. The
reclaim inventory `I2` drops only exact dead log births and changes the
span view that excludes their ranges. It does not publish another Pool
root, mint a receipt generation, or append per-record tombstones.

The current raw checkpoint provides the selection mechanism, not the
reservation. At `tidefs/tidefs@e96667912`, `checkpoint_staging_gaps` covers
the active replay prefix through its stop, not the full append window.
`plan_raw_checkpoint_with_omissions` can also decide to copy retained
records. A normal checkpoint quote or a sum of dead bytes therefore does
not promise this reclaim. Reject a layout that needs relocation for the
first trial. Do not change ordinary checkpoint planning.

Before a replayable reply, identify the aligned log range the turn will
return and reserve a separate scratch range for the `I2` descriptor and
inventory. Keep that scratch out of live frames, the log, `I1`'s metadata,
and the full append windows of every relevant recoverable view. The
successor window must also exclude the scratch it will select. Charge
scratch alongside the prepare space, not against the bytes reclaimed
later. The raw format charges an aligned descriptor block plus the
padded encoded inventory: for an aligned base,
`align_up(ALIGN + encoded_bytes, ALIGN)`. Use the existing encoder's
bound for the maximum admitted retained rows, including the completion,
and the existing format limit. Check exact addresses as well as bytes.
Do not claim space from the allocator's recovery floor or pending sibling
obligations. Reserve the bounded work and service for staging, readback,
selector publication and recovery. No copy of reused live payload is in
this quote.

Use the frozen assignment to bind the reclaim addresses and deterministic
inputs to the exact closed head and member geometry. Do not embed the
successor inventory's digest in the completion root it must retain.
Before admitting the assignment, show that no retained view needs the
log-only births after completion. Pin that conclusion through selection: old
roots must not be able to gain a fresh reader, snapshot or clone that
requires the retiring bytes. Revalidate under the recovered owner. Keep
the selected completion, its exact dependencies, and every unrelated
pin or handoff. Do not interpret dropping a log reference as retiring
a staged body the final mapping still uses. Both startup cleanup queues
must leave the reserved ranges and plan alone; run the reclaim turn before
opening ordinary admission on this first carrier.

With settled `I1` and the exact completing receipt, stage the entire
`I2` image in its reserved range, seal and reread it, then use the existing
two-copy span activation. Keep all old log bytes intact while `I1` could
still be chosen. If cold recovery finds only the exact predecessor, it
can rewrite the same unreachable scratch after custody ends. A surviving
`I2` must instead be verified and settled by repairing its mate; never
rewrite its selected image. Refuse an inconsistent choice. The recovered
view must establish the exact reclaim from its selected inventory, without
requiring the dropped log births to remain readable. After settlement,
verify the `I2` window and the unchanged completing receipt and closure.
Derive the returned ranges from the selected geometry, not by adding a
refund on every open. The `I2` scratch is now selected metadata and is
still occupied, not part of the return.

#### Check the retained inventory without the old log

Under retained write custody, compute `I2` by removing only authorized log
births from the exact `I1` inventory. `I2` keeps the same next record birth
and leaves `R1` selected at the same receipt ceiling. Preserve the layout,
every other row (including its address and kind), and unrelated inventory
metadata. A key is not a birth: dropping one historical row must not remove
or promote another row for the same key. Reject relocation or any change
to the projection inputs between preparing the completion and staging
`I2`; do not derive a different return under the same assignment.

Commit to the full ordered `I2` inventory. Zero only the checksum fields
of the two preassigned completion rows to avoid a dependency on the final
`R1` bytes. The digest still covers both rows' keys, births, addresses,
payload lengths and kinds. Match the mask by exact key and birth, not by
key alone. Require one row for each of the two distinct identities. All
other checksums stay in the digest, including earlier births of either key.
Verify both original frames and the receipt under the exact `R1` choice.
The projection digest cannot stand in for that verification.

Use the BLAKE3 derive-key context `tidefs:raw-member:ingest-reclaim-projection`.
Feed the Pool and member GUIDs, then the member data limit, metadata
start and end, append window start and end, and total row count. Encode
each number as a little-endian `u64`. Follow those fields with the exact
inventory header, omission table and encoded rows in their stored order,
replacing only the eight checksum bytes in each named row with zeros.
The header carries the address width and exact next birth. Use the
member's canonical width and the existing inventory byte limit. `I2`
has no held-workspace trailer. Check the actual metadata extent against
the charged scratch reservation and the returned range against the
expected window. Those independent assignment fields are in `R1`; do not
substitute the reserved scratch length for the encoded metadata extent.
Do not hash the selected descriptor or `I1` selector seal into this
commitment: those also depend on the final `R1` bytes. The fixed row
widths let the planner calculate the metadata extent before encoding
`R1`. Refuse if the staged image differs from that plan.

The Store planner and verifier use the same encoder and field order.
Compute the digest during the checked row traversal of the sealed
inventory, before append replay, with one hasher and no second row
buffer. Verify the descriptor's full image digest and the ordinary
inventory invariants as well, including unique births and disjoint
ranges. Do not retain the old rows or read their payloads to recompute
the digest. The projection adds work linear in retained rows on the
background turn or cold open, not per append or file handle. This does
not remove the member-wide inventory cost or justify a shared Pool lock.

On cold `I2/R1`, check the projection of the sealed checkpoint, not the
Store history after append replay. Later ordinary appends can change
that history and overwrite returned log bytes. Compare the committed
frontier with the inventory header before replay, and check the exact
window and scratch against the descriptor. Verify both selector sets
before exposing the return. Existing raw decode checks image integrity
and row geometry, but does not check this Pool-specific projection.

#### Fence ordinary startup at the reclaim descriptor

Use distinct descriptor magic for `I2`, covered by the existing
member-bound descriptor seal. Do not use the absence of the old hold or
an inventory flag that an ordinary parser might ignore. The current
`raw_span_wire::Chain` rejects unknown descriptor magic before following
it. Both userspace `raw_span::Active` and kernel `ordinary::checkpoint`
use that decoder. Keep ordinary decoding fail-closed when adding the
guarded decode mode. Neither an ordinary opener nor an older reader may
fall back to `I1` just because it cannot interpret the newer choice.
An `I1`-only observation stays on the held path; a valid `I2` pointer
with an unreadable descriptor is not an `I1`-only observation. This
changes no ordinary descriptor or append path.

Route guarded reclaim through the retained import and member write
custody, not an ordinary Pool open followed by a mode change. Keep the
destroy and export checks before any mutation, and leave both startup
cleanup queues untouched. On the same member, first authenticate the
selected `I2` and verify its projection, the exact `R1` completion and
both selector sets. The span has two copies; the receipt has two normal
slots and a third witness. For a surviving `I2` with an older span mate,
require the immediately preceding generation and the exact predecessor
pointer in the descriptor. For a surviving `R1`, repair only conclusively
invalid slots: `I2` was not staged until all three receipt slots named `R1`,
so a valid `R0` mate contradicts the publication order. An I/O error is
not an invalid copy. Refuse a different valid choice or changed
observation; do not reconstruct a selector from remembered state.

If needed, repair only invalid `R1` slots first, rechecking the exact
survivors and repair destinations immediately under custody. Keep the
exact authority untouched. Sync and reread all three slots.
Only then repair a missing or exact predecessor span mate, with the same
survivor and mate recheck and readback. Do not call generic selector repair
or rewrite the selected image or completion. A failed repair ends this
attempt; on reopen start from observed bytes again. Grant the trial
append window only after rereading both selector sets against the exact
verified choice. Keep the first carrier on `R1`: no new receipt choice,
ordinary checkpoint or startup cleanup in the trial.

The read-only typed inspector requires three matching receipt copies
unless the caller supplies the exact `R1` generation, birth, and digest
from independently verified preparation. With that expectation, one
matching copy is enough only if every other copy matches or was fully
read and failed authentication. A valid `R0`, even in the witness slot,
is a contradiction, not a missing copy. The inspector reports which
receipt copies are invalid; it does not apply ordinary witness rules.

It also reports a settled span, a fully read but invalid span copy, or
an immediate predecessor whose pointer matches the marked descriptor and
whose offset matches the assigned prepared metadata. After verifying the
inventory and frames, it rereads both selector sets byte-for-byte. The
current receipt generation marker must be an authentic plain frame for
this Pool, with a birth before the completion pair. The placement
receipt generation cannot exceed the marker's ceiling. The inspector
never searches older markers or replays the returned window. Short
reads, changed bytes, and contradictory valid choices refuse. It neither
repairs nor exposes the returned range. Ordinary open remains fenced;
a successful observation is not a durable handoff.

Do the check once per acquired member, not per file open or I/O request.
A settled startup adds no writes. A recoverable split needs at most two
receipt slot writes and one span slot write, with one barrier and readback
per repaired selector set. It must not copy live payloads to recover.
On a slow member those barriers can still dominate
restart latency. Keep the singleton recovery turn local to its member;
do not make other members wait on it unless they share the same authority.

#### Bind retirement to the selectable typed composition

For a future selectable completion, build `R1` as the ordinary typed Pool
composition with the completed dataset root and one fixed-size inline
retirement record. The current `TFSICMP1` inspection envelope is not a
selectable root. Do not feed it to the ordinary decoder or accept a
failed ordinary decode as an instruction to try inspection.

Use the shared `pool_root_wire` layout with an explicit presence bit and
exact length; no new root version or alternate decoder. The record binds
the selected predecessor receipt, closed stream and exact terminal
birth and digest, typed dataset root and target length, funded ranges,
and the expected `I2` projection, geometry and frontier. Check duplicated
identities against the ordinary typed fields. The ordinary composition's
checksum and the existing receipt authenticate the whole value. Keep the
ordinary member replay lower bound distinct from the exactly committed
inventory frontier. The latter is checked on the sealed checkpoint,
not against the cursor after ordinary replay.

Closed filesystem inspection derives signed coverage in the existing
bounded graph walk. The `tidefs:ingest:signed-coverage:v1` BLAKE3 context
binds the selected freeze receipt digest and births, member and topology,
both filesystem root references, the exact terminal, target inode and
length, and the ordered logical intervals and receipt identities. It hashes
only after the signed graphs and unchanged-state checks pass. This is
point-in-time evidence, not a grant. The owner that can select `R1` must
verify it afresh before quoting and staging the typed root and receipt in
the exact landing slots. Bind the projected inventory before encoding
the root: mask only the checksums in these two rows, and authenticate
both frames separately. A separately stored retirement record would add a body
and receipt and would introduce two more checksum-dependent rows to
handle. Keep the evidence inline instead. Verify `I1` and the installed
typed pair under the same retained custody before permitting the `R1`
witness. A structurally valid but different binding is a refusal, not a
new plan. The existing pre-witness write budget and coverage gates still
apply; no check here authorizes a replayable reply.

Keep the binding with `R1` while that root is selected or recoverable.
An unrelated edit cannot erase the binding under `I1` or `I2`. After
settled, reverified `I3`, the next unrelated ordinary root may omit it
without publishing a separate cleanup root. This is not permission to
delete `R1` while it is still reachable. An `I3` that remains selected
after a later receipt choice is checked as an ordinary image; do not
require the new root to name retired log births or to repeat the binding.

`PoolRuntime::open` and native `ordinary::catalog` and `ordinary::publish`
consume the shared layout. The native writer currently patches ordinary
rows in a copy of the old root; it cannot silently carry a stale binding
forward. Update shared decoding and each caller together. A reader that
does not implement binding validation must refuse that root before
mutation or cleanup. For the first carrier only guarded userspace is
eligible to verify the binding and finish handoff. Even a settled `I3`
does not grant native admission while the selected root carries an
unsupported binding. Test native refusal on those bytes before admitting
a bound root there. This singleton binding needs no per-request object
read, root growth per append, or all-member lock. It does not qualify
equal-guarantee throughput.

[IngestCompletionWorkspace.SelectableCompletion](../../proofs/local-root/IngestCompletionWorkspace.v)
checks that only the exact installed and verified typed candidate can be
selected, and that omitting the binding needs reverified handoff. The
model assumes exact encoding and custody. It also distinguishes a valid
receipt for a different closure or projection from observation of the
expected completion.

The retained exported-singleton inspector implements only the settled
`I2/R1` check. `TFSPOOL1` authority byte `4` adds one 384-byte inline
record after the ordinary sections. It cannot coexist with the replicated
or external pack bindings. The inspector compares the installed root and
receipt plan with independently supplied expectations from the closed
assignment, then checks the typed filesystem row and the exact sealed
inventory. It reads neither the returned window nor the discarded log.
Ordinary open still refuses the marked member; there is no publication,
selector repair, trial append, charge release, or `I3` admission.

#### Publish an ordinary handoff without another root choice

Verify the ordinary composition and its exact signed dependencies while
still guarded. Do not select a second receipt just to change startup mode:
that adds another commit and allows cuts where the receipt and span imply
different ownership. The handoff changes only the span.

Under retained custody and with trial writes stopped, stage a no-copy
checkpoint `I3` in separately funded scratch. Preserve the exact replayed
state, including any trial appends, the record frontier and `R1`. Include
the trial rows in the inventory and exclude them from the new append
window. A new epoch by itself would hide those appends. Preserve `I2`, its
reachable rows, and its entire append window until `I3` settles. Do not
fund `I3` from the space that settling it will release. If the full image
and a usable append window do not fit without copying, decline this
handoff before starting the trial that depends on it.

Give `I3` distinct sealed descriptor magic. An ordinary descriptor would
let userspace choose the newer adjacent selector and repair the split on
its first append. Both ordinary carriers currently use the shared span
decoder. Pass the observation that both selector slots matched into its
`I3` check. A missing split-predecessor pointer does not mean settlement:
the selector chooser also returns no predecessor for a lone survivor.
Refuse `I3` in ordinary open before inventory reads unless both slots
name the same exact generation, address and descriptor digest. An
unsupported descriptor or typed root still refuses; two `I3` copies do
not replace ordinary receipt and composition validation.

Under retained custody, route the observed choices as follows:

| Span observations | Next step |
| --- | --- |
| Exact `I2` only, with an identical or conclusively invalid mate | Guarded `I2` startup. |
| Adjacent `I2` and `I3` in either order; `I3` names the exact older pointer | Verify marked descriptors, `I3` inventory and settled `R1` in guarded recovery. Check the original observations again before repairing only the older span slot. Do not resume trial appends. |
| One `I3` and a conclusively invalid mate | In guarded recovery, verify the sealed `I3` inventory and the current ordinary receipt and replay before repairing the mate. The slot may have been lost after settlement and later ordinary appends, so do not require the old `I2` image or the retired log. |
| Two identical `I3` choices | Continue through ordinary admission; the span gate alone does not grant access. |
| Conflicting valid choices, unread slot, or selected descriptor that fails verification | Refuse without fallback or repair. |

A conclusively invalid mate is a selector whose bytes were read
successfully but failed decoding or its seal check. An authenticated
selector with unreadable or damaged metadata is not an invalid slot that
can be overwritten. For a mixed pair, the older descriptor identifies
the reclaim transition; do not load its inventory or the retired log to
repeat the already frozen `I3` replay. Neither slot order changes the
rules. Ordinary admission uses the two selector reads it already makes;
it needs no additional inventory scan or per-request check.

After both `I3` copies verify, ordinary operation can advance its receipt
and replace the checkpoint under its existing rules. The next ordinary
checkpoint can use ordinary magic. Its publication must start from a
settled `I3`, not bridge a mixed `I2`/`I3` state. It cannot discard evidence
still needed by a selected root, pin or recoverable predecessor. `I3` itself
does not mint a receipt, advance the record frontier, or authorize an ACK.
Charge the extra image and span barriers once in the background handoff,
not per application write. Let `I3` serve as the next checkpoint rather
than immediately doing another identical checkpoint. If the image and
barriers cannot be amortized on a slow member, or many members would have
to serialize their handoffs, this singleton mechanism does not qualify as
a recurring ingest path. If guarded trial appends are unnecessary in the
recurring path, prefer one projected checkpoint that both reclaims and
hands off. That path must still verify the projection before exposing any
bytes, and prove that every mixed choice stays guarded; it is not an
optimization of this trial's recovery rules.

In the first trial, return one exact aligned range through the settled
append window during the guarded trial. Do not also count it as protected
workspace.
To reserve it for a later assignment instead would require keeping it
outside every ordinary append window. Count only bytes available after
accounting for the raw stop and existing floors. To admit another
protected interval, quote fresh scratch while the current descriptor is
still retained. A return that cannot fund another full cycle does not
qualify a recurring ingest path.

[RawReclaimInventory.FixedWorkspace](../../proofs/local-root/RawReclaimInventory.v)
checks that the scratch cannot be paid with the predicted return, that a
recoverable predecessor or pin blocks reuse, and that recovery cannot
restage an installed inventory. It assumes verified geometry and exact
observations; it does not prove that the current allocator offers them.

[RawReclaimInventory.ClosedIngestProjection](../../proofs/local-root/RawReclaimInventory.v)
checks that the projection retains exactly the non-dead rows, that
masking changes only the two named checksums, and that a matching
projection alone cannot authorize recovery. The model assumes an
authenticated dead set and an exact projection identity; it does not
prove the wire encoding, digest, or Store replay implementation.

[RawReclaimInventory.ClosedIngestStartup](../../proofs/local-root/RawReclaimInventory.v)
checks that the reclaim choice never falls back to ordinary open, that
span mate repair needs settled receipt authority, and that both selector
sets must settle before exposing the trial window. It assumes verified
observations and custody, not atomic writes or a working carrier.

[RawReclaimInventory.ClosedIngestHandoff](../../proofs/local-root/RawReclaimInventory.v)
checks that either valid mixed span order stays guarded, conflicting
choices or unread slots refuse, and ordinary admission requires two
identical `I3` choices. Staging requires the receipt witness as well as the
normal slots. The model assumes verified descriptor identities and does
not implement admission or repair.

Try this on the disposable raw singleton with a typed completion root,
both cleanup queues pending, and an exact-fit scratch reservation. Refuse
one allocation unit short or the same free byte count split into unusable
gaps before any replayable reply. Repeat short inventory writes, cut
before and after each selector write, and reopen without growing the
record frontier or receipt ceiling. Keep a guard and a reused live body
exact; a retained pin must prevent the return. After settlement, let a
trial allocation cross the returned interval while preserving the
selected descriptor. Then test a second funded cycle rather than assuming
the occupied `I2` scratch is back in reserve. This Runtime test is open.
For cold `I2/R1`, change an unrelated row, a completion row's location or
kind, or the inventory frontier under a valid Store image seal. Refuse on
the projection check. Separately change a masked checksum and show that
the unchanged projection does not bypass exact frame verification.
Neither failure exposes the return. The positive control
must reopen after reusing the range and verify the projection without
reading the old log. Exercise ordinary userspace and native refusal on
both orders of a mixed span pair and on a settled `I2`. Guarded negatives
include `I2` with a valid `R0` mate or witness, and a changed survivor
before repair; assert no writes. With invalid `R1` slots, verify only
those slots are repaired before the span mate. For `I3`, cut at staging
and both span writes, test both mixed orders on native and userspace,
then lose one `I3` copy after an ordinary append. Reopen without reading
`I2` or the dropped log. Check unchanged `R1` and frontier across the
handoff itself, and refuse a one-block-short `I3` reservation.

A private raw Store test on 64 MiB Linux file and loop block members
checked the geometry for one encoded reclaim image: the aligned scratch
fit exactly, but one block less and the same space split into two smaller
gaps did not fit. Two partial writes in that scratch left the old view,
complete log and record frontier intact. Both mixed span pairs recovered
the new inventory without repairing either copy during read-only open.
The old window refused a 4 KiB payload. After repairing the mixed pair,
the same append landed at the start of the returned 16 KiB range. Cold
reopen verified the new bytes, the unchanged completion root and receipt
locations, and the unchanged scratch image.

This test supplies the dead log row and the reclaim geometry directly.
It does not test Runtime funding, a retained pin, both cleanup queues,
or a second cycle. Selector cuts are persisted byte states, not physical
power loss. Linux log SHA-256:
`32e28c02732e7f20cdc58f75239836455ebcfec19e225dcf075daf5d172ad11d`.

**Is this good enough?** A no-copy reclaim still writes a member-wide
inventory and waits for two selector writes. At equal durability,
reject it for small groups, fragmented cheap devices without room for
both images, or workloads where closure and reclaim stall the next sync.
Do not serialize a wide Pool on this singleton turn. Compare through the
next funded interval with direct TideFS and matched OpenZFS/Ceph, including
reopen, bytes temporarily withheld and checkpoint tail latency. Keep
replayable replies disabled until the whole cycle works on a real carrier.

## Mounted truncate and refill

### Keep nomination indexes until the full batch can retire

**Rejected for mixed refill.** The private partial-retirement build
recovered exact accepted content in both mounted profiles, but the
unchanged first-copy floor still missed by 13,550,549 bytes. Keeping
nomination history protects retries; it does not free enough space
to restore mixed capacity. Do not advance this strategy by
widening the retirement or placement search.


For an ordinary singleton, a full semantic scan can authorize retiring
an obsolete immutable reclaim page without removing the canonical roots
or old index that led to it. Recovery reads only the selected index. A
later completeness scan can still nominate any remaining page from its
historical index; an already absent pair is an idempotent omission.
Removing an index in the partial selection would lose that information.
Keep every historical index and all its root births whenever any named
nomination cannot retire. Drop only typed pages excluded by the current
and held graph and verified by Pool, plus the independently verified file
subset. Mirrors and any pending handoffs keep their current rules.

This reduces physical records, not the reserve or the cost of an unchanged
checkpoint search. It adds at most one existing bounded projection on a
failed full scan. A clean no-fit keeps all remaining nominations; an
uncertain install retains the existing reopen fence. Verify both a pinned
page and an unrelated current page on the Linux loop, remove the pin after
reopen and require the old retained index to nominate the remaining page.
Reject the trial as a mixed refund if it does not restore the pinned first
floor and exact replacement without a weaker cold outcome.


Keep ordinary FUSE writes on the existing authenticated Pool root selector.
The protected-ingest fixtures above do not give mounted admission a range
or enable early replies. In the pinned 256 MiB mixed-tree run on
`50a3b3cd1`, the selected filesystem graph and its ordinary receipts left
at most 7,818,804 bytes before the first replacement truncate, even when
the projection gave all other space back and charged no inventory. The
current 8,371,200-byte
reserve alone exceeds that upper bound; admitting even one data byte
would require another 552,397 bytes. The bound excludes the existing stop
and applies to that measured layout and representation, not every full
Pool. Repacking the same live bytes or parking the same reserve elsewhere
on the member cannot supply those bytes at that cut. Start before this
frontier or change the amount that must remain live.

The mounted owner supplies the exact successor it will select: old
accepted work, truncate or replacement data and mapping, signed filesystem
root and manifest, and the reclaim records coupled to that root. Charge
required finish writes, including intent retirement when it has a disk
record; do not assume that a clean in-memory intent costs the same. The
Pool planner supplies the ordered framed placement, including the typed
Pool root, receipts and any generation marker, selection and stop costs.
Keep other holds and the recovery allowance outside that spend. A quote
must bind the observed selection, member cursor and receipt identity.
A clean refusal leaves the accepted image and both frontiers unchanged;
an uncertain selector fences the owner. Bytes retired by the new root
cannot fund staging that root while the predecessor is recoverable.

Moving the existing inventory when the bound exceeds positive Data
credit is not enough. The trial left fewer files short on the mixed tree,
but more files short on four of six paired uniform-copy runs. The next
planner must check the current selecting append and a disjoint, fundable
continuation at the proposed frontier before committing a move. Build
that check from actual framed records, inventory staging and live holds,
not leftover byte count or a smaller reserve. A search result says only
that this layout is a candidate; actual successor admission still prices
the exact whole publication under the same owner.

After a verified selection, price the next complete publication again at
its actual frontier. Do not turn the first quote, a queued deletion, or
an offline range assignment into ordinary admission credit. The mounted
caller owns the quote and retry; the raw planner owns placement, release
and the verified selector. Reject the design if it preserves only the
first replacement, clips any stock first-copy prefix, or fails the next
funded publication. The [pinned two-copy gate](../../validation/fuse-full-copy-reuse/README.md#pinned-generic077-with-a-mixed-file-tree)
checks both FUSE profiles with distinct second-copy bytes and exact owner-loss
recovery. No new on-disk format or recovery-floor change is implied here.

In an archived diagnostic that preserved the stock first copy, the Strict
pre-truncate cut had one lane wide enough for a contiguous 180,224-byte
inventory and descriptor. Whole live records also needed that lane,
leaving 64,272 bytes there. An offline reconstruction placed all 127
whole relocations and 43 independent 4 KiB control sectors in disjoint,
predecessor-free ranges with no spare sector in that layout. The existing
control image needed 44 sectors. On that cut, a split control representation
would have to save at least one sector in this placement, including any
index and authentication overhead. This is not a bound on all placements,
a selected checkpoint, or evidence that subsequent replacements fit.

A separate trial narrowed each checkpoint row's birth field using the
authenticated exclusive frontier. At the captured frontier this saves six
bytes per row, but does not reduce the bytes held by the selected file
graph. On VM 104, the first fills matched `4402340d5` in both profiles.
The uniform second copy fell from 222,035,968 bytes to 198,443,008 in
Strict and 198,836,224 in Writeback; no run reached copy three. The mixed
tree recovered all 231 paths exactly after owner loss, but still left
49 paths short in both profiles. Keep this format off `master`. Smaller
staging does not ensure a usable successor, and the same live graph
still has to coexist with it.

### Reuse a large, already-synced truncate

A singleton with one nearly full file can recover most or all of its
space after idle maintenance. Immediate refill can instead advance the
active root before retirement and consolidation expose that space. This
is different from mixed copy, where the live graph can leave no initial
space above the reserve.

At the successful file sync boundary, use the existing bounded reclaim
slices for a large queue behind an empty inode on a raw singleton. The
first turn may still start in the exhausted initial serial span. The
owner must have no dirty mutation, held claims or file grants. Continue only while the verified walk or handoff makes progress;
stop on a clean refusal or fence further writes on uncertain publication.
Keep the selected truncate, protection walk, queue batch rules, and
read-pin checks unchanged. There is no new credit until Store verifies
its selector. Ordinary small sync, reservations, and mirrors keep their
current scheduling. Reject if both profiles cannot immediately refill
the entire old length and recover exact bytes, identity, ACL and guard,
or if a retained view loses data. This does not claim `generic/077`.

When the retirement leaves a small authenticated survivor set, the idle
repack may still matter even if the selected window spans most of the
member. Skip it only when the member has less headroom than the minimum
accepted gain. The exact window must still fund that gain, with the same
copy bound, retained lifetimes, disjoint staging and readback. A snapshot
may prevent the gain; its mere presence neither grants nor blocks reuse.

When a user-addressable snapshot retains data, a queue can still contain
protected rows after unprotected extents are retired. Allow the same
non-retiring repack to check its fit while those rows remain. Otherwise
prefer ordinary retirement before repacking, so the first repack does not
carry still-reclaimable records into another inventory. Retention is only
an ordering hint. The Store's exact live-set limit, reader pin checks and
successor verification apply to either order without exception.

Finishing an already-retired large release can justify a small repack
that idle maintenance alone would not schedule: moving the same bounded
survivor set to recover a few final allocation quanta. Require at least
one aligned quantum of additional window and no decrease in current
append room. Ordinary idle still requires its usual material gain.

### Let the selected file mapping own plain singleton body placement

The existing path pays for a body and its separate placement receipt, then
includes the same body's address in raw inventory. Both inventory
spelling changes and alternate inventory banks still pay that live cost
and must fund a separate physical release. The other alternative, the
private root-bound trial, demonstrated that the signed root can bind
body custody without selecting a new raw inventory. Its one 32-slot
fixed group, with 132 KiB slots for 128 KiB chunks, is not a capacity
model for the full filesystem. At 1,964 such chunks, that padding alone
would cost 8,044,544 bytes before mapping pages. Neither expanding that
group nor disabling receipts on the ordinary path is the design.

Take the bounded changed-path route in the [foreground design](foreground-storage-redesign.md#select-a-bounded-mapping-update-not-a-new-member-inventory).
On a plain singleton, the file map names the complete range, birth and
verified digest directly. The selected Pool root binds the file map and
physical allocation changes together. The raw inventory keeps its
existing role for legacy Store control records; it does not hold a
second writable row for the new body. Start by using the existing
root-bound trial's checks of exact birth, selector settlement and read
lifetime rather than creating a second writer or an adapter-level
allocator. Use the actual encoded record length instead of fixed slot
padding; bound fragmentation and staged records explicitly. This changes
body authority, not the recovery allowance or the publication barriers.
Store owns disjoint physical reservations and verifies their bytes; the
filesystem alone can say which ranges an inode or retained view names.

The first integration must select zero truncate and its exact release
obligations through the same mounted entrypoint used by `cp`. Charge all
coexisting live and staged bytes for the next real publication, including
control receipts and forward retirement, before accepting it. Live file
and snapshot maps, the recoverable predecessor, exact reader pins and
nonterminal I/O each keep their ranges held. Cold open verifies the
selected closure and reconstructs those exclusions before granting
writes. A clean no-fit leaves the selected state intact; a possible
selection fences reuse until recovery. A damaged selected body must not
return bytes from its predecessor or read as a hole.

The literal-prefix trial on VM 104 kept the original logical body and
receipt but moved 44 bytes into the selected placement leaf. The pinned
mixed first fill remained below stock in both profiles. The separate
mixed FUSE and named ublk gate lost 128 KiB from first fill, then left
short files on every replacement despite exact cold recovery. Charging
fewer bytes for the body is not enough if the same turnover still pays
for the external receipt, its routing entry, and the changed pages. Do
not tune the literal prefix or lower the reserve. Test removal of a
separate live placement dependency with the actual retained roots and
control publications charged.

The follow-up variable-span trial packed both small and full bodies
without a separate per-body receipt. Selector cuts confirmed reuse at
an exact range and new birth only after selection; cold open rejected
a corrupt selected allocation page. But an exclusive arena would trade
one space failure for another: ordinary control records cannot borrow
its idle sectors, and file writes cannot borrow ordinary idle space.
The next mounted slice must fund both from the same existing Store gap
calculation. Supply authenticated file ranges as occupied space, not as
independently writable inventory rows. Keep predecessor and active I/O
holds through the existing selector and charge the successor's actual
staging demand. Do not copy the disposable arena or its full directory
index into the production format.

Before closing the serial replay window, settle the predecessor's ordinary
Store transaction under the exclusive member owner. Take the next placement
quote and encode the selected frontier only after that drain. The mapped
barrier does not complete serial transactions. A drain with an uncertain
outcome requires reopen, not a second publisher. Check this on mixed files:
zero truncate can leave a serial size-change manifest or auxiliary table
pending at this boundary. Once mapped, prepare and fund the full change
through the selected path. In particular, a large dirty metadata set or
reclaim queue cannot fall back to a serial prepublication batch after
changing EOF. If the combined change does not fit, refuse before mutation
or settle an independently funded, already accepted prefix first.

Compare unchanged Strict and Writeback six-copy and pinned mixed-tree
gates. Keep every stock first-copy prefix, then require every replacement
prefix and exact metadata after owner loss, successful writable continuation,
and read-only reopen. Cut separately before and between selector writes;
protect a retained snapshot and a held read across deallocation. Include
write volume and tail latency against the equivalent OpenZFS path. A
small fixture proving exact reuse, an offline packing witness, or a more
compact mapping that does not make the next mounted publication payable
is not an acceptance result.

## Check the recovery boundary on the carrier

[RecoveredIngestDrain.v](../../proofs/local-root/RecoveredIngestDrain.v)
checks the capacity gate, exact retirement identity, and the space trap
when prepared occupancy survives a failed attempt. It also checks the
minimum re-entry gates for a selected completion assignment. It assumes
verified selected rows, correct per-member costs, and that exact re-entry
and any required torn-write recovery were proved by the carrier. It does
not establish those assumptions for the current publisher.

Use a mounted disposable raw singleton with a real sibling volume. Hold
just enough append space that the sibling request fits only if it can spend
the ingest reserve. Cut before the durable head, then after the head but
before final coverage. On fresh import verify that the latter case protects
both the ingest cut and the sibling's earlier acknowledged bytes, and
refuses new allocation against the restored reserve. Repeat the cut after
partial drain to show that recovery does not consume another fresh prefix.
Cut after final coverage and before retirement; assert no second replay and
no early reuse. Verify exact bytes, sparse layout, and selection, then test
that the capacity becomes available after retirement. Include a bad birth
or mismatched policy and one member short of reserve. A process kill is not
a power cut or evidence of device failover.

**Is this good enough?** On inexpensive hosts, the reservation must stay
small and optional; it must not buy faster replies by holding most of a
nearly full device hostage. Prefer exact reuse and direct ingest to a second
full copy or a second media requirement. On wider systems, charge each
shared member and selector and bound recovery work, not just the number of
streams. Compare the same replay and final-layout floors against matched
OpenZFS or Ceph as applicable. Include steady-state writes, p95 sync,
import, full drain, retirement, and peak occupied space. A fast reply that
slows checkpoint drain or exhausts retry space does not qualify. The
[direct-ingest evidence](../../validation/performance/hosted-singleton/DIRECT-INGEST.md)
does not clear that gate. This is a prerequisite, not a feature enablement.
