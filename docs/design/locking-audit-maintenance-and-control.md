# Locking audit: maintenance and control

This pass of the [locking audit](locking-audit.md) traces the ordinary mounted
paths at `ea2908768`. The later reclaim evidence in `967757415` is noted
separately. A work budget limits how much a batch attempts. It does not
bound time to get the owner, time in member I/O, or time to acknowledge stop.

## Live routes and their wait scopes

| Route | Held through the work | Concurrency consequence |
| --- | --- | --- |
| Explicit `pool scrub`; scheduled segment scrub | The socket routes `pool scrub` **directly** to `SharedPoolDatasetOwner::handle_live_pool_owner_admin_request`, not through the adapter engine. `live_pool_scrub` holds the Pool owner through mounted content selection, read, and verification. Two checksum workers for eligible plain single-member records do not release that guard. Separately, optional `MountedBackgroundScrubService` opens a backing-directory object store and the mount loop ticks it under the scheduler mutex, with a one-record/1 MiB cap. | Worker parallelism is not foreground isolation. The separate scheduled scan is not proof of bounded mounted Pool verification, and its synchronous I/O can delay the mount loop even without the Pool owner. [Dispatch](../../apps/tidefs-posix-filesystem-adapter-daemon/src/live_owner.rs), [mount services](../../apps/tidefs-posix-filesystem-adapter-daemon/src/lib.rs), [mounted content check](../../crates/tidefs-local-filesystem/src/vfs_engine_impl.rs) |
| Idle reclaim and raw inventory checkpoint | On an ordinary writable local explicit-device mount, `MountedIdleReclaim` is best effort. Both work detection and tick try-borrow the owner; they skip busy owners. The tick holds it while advancing a protection traversal or handing off up to 16 queue entries; synchronous receipt I/O can overrun a planning time budget. Raw checkpoint is one branch of the tick and can perform verified prefix replay, copying, sync and selector publication. Close/pressure can drain through synchronous paths. | Under steady contention there is no observed admission guarantee for ready reclaim; a large tick can delay foreground I/O in the other direction. The owed unlink turn between successful checkpoints prevents one local scheduling failure, not all ENOSPC. The scheduler supports a foreground preemption flag, but this mount path installs it without a traced FUSE request producer. Even a working flag is only checked between scheduler units, not during a device call. [Scheduler](../../crates/tidefs-background-scheduler/src/lib.rs), [mounted reclaim](../../crates/tidefs-local-filesystem/src/lib.rs) |
| Replace, rebuild, remove, and repair | The live socket holds the secondary-mount inventory guard across these Pool-wide routes and refuses if a secondary is attached. Inside, the Pool owner stays held across pre-rebuild sync where required, receipt reconstruction, authenticated root reconciliation and topology publication. Resume is separately fenced; missing-member rebuild requires explicit read-only rebuild-only mode. | Roster and placement epoch changes need a real cutover boundary. Copy/verification work need not ultimately hold the attachment inventory or stall every read; separating it requires a pinned predecessor, a stable target identity, and a short checked publication that cannot activate partial repair. Do not equate rebuild-only namespace refusal with a successful hot rebuild. [Admin guard](../../apps/tidefs-posix-filesystem-adapter-daemon/src/live_owner.rs), [topology and repair](../../crates/tidefs-local-filesystem/src/vfs_engine_impl.rs), [Pool lifecycle](../../crates/tidefs-local-object-store/src/pool/mod.rs) |
| Snapshots, volume resize, and admission | Mounted snapshot routes can hold the secondary-mount inventory while selecting a dataset and dispatching to its engine; the engine then takes the Pool owner. Rollback uses that engine across initial sync, daemon generation invalidation, synchronous FUSE notification, replacement, and post-invalidation. Volume lifecycle mutations hold the block-export state mutex through checking active exports **and executing** the mutation closure, including any subsequent runtime I/O. | Some lifecycle conflicts are real (same export, rollback versus dirty pages). Global mount or block-export registry locks across execution make unrelated status, attach, or stop paths wait as well. FUSE notification reaches a synchronous `writev` on the FUSE FD; a lock cycle through the kernel is not proved by that call alone. [Routing and admission](../../apps/tidefs-posix-filesystem-adapter-daemon/src/live_owner.rs), [rollback](../../apps/tidefs-posix-filesystem-adapter-daemon/src/fuse_vfs_adapter.rs), [notification write](../../crates/tidefs-fuser/src/channel.rs) |
| Status, trim, and compaction | Mounted `pool status` takes the engine for `statfs`, releases it, then borrows the Pool for topology and capacity. These are separate observations, neither an independent liveness signal nor an atomic snapshot. Device/property queries can route directly to the Pool. The raw mounted compaction path is the checkpoint above; explicit retention compaction and `discard_unused`/`trim_blocks` are lower helpers, not evidence of an ordinary mounted TRIM service. No live CLI/daemon call to those TRIM entry points was found at this pin. | Give read-only status a bounded, generation-stamped projection that can report staleness during an owner stall. Future physical TRIM must establish the exact device, allocation birth, and nonreuse while a discard is outstanding. Do not reuse the volume's logical discard path as proof of physical release, or hold the Pool owner across a helper's device calls and inter-batch sleep. [Status](../../apps/tidefs-posix-filesystem-adapter-daemon/src/live_owner.rs), [lower trim helpers](../../crates/tidefs-local-object-store/src/pool/mod.rs) |

The [mounted scrub hold](../../validation/mounted-scrub-workers/README.md#separate-the-owner-hold-from-the-member-pin)
separates two waits: a fresh open waits while the owner is borrowed, and
the scrub worker wave's exclusive pin also blocks an already-open read
that could bypass the owner during the manifest read. Moving the worker
does not make the pin shareable or isolate the backing queue. The
[missing-mirror rebuild fixture](../../validation/missing-mirror-rebuild/README.md)
checks a specific recovery carrier, not bounded interference while serving.
The reclaim record `967757415` reports improved unlink handoff and a longer
run still hitting ENOSPC at 447 synced MiB. That run retained fewer filesystem
reclaim entries but ran out of an aligned append window; transaction metadata
retirement is independently tracked. Do not treat all exhaustion as starvation
or try to solve it only by raising scheduler priority.

## Verify a live volume rollback without holding the serving lock

Volume rollback uses the same complete retained-volume verifier as snapshot
scrub. The Pool captures the typed snapshot and its live predecessor and
pins the retained graph. The serving owner releases the Pool lock after
each turn of one map object or up to eight payload references. It does not
hold the block export registry between turns. This bounds the objects per
turn, not the latency of a read or of the complete scan.

The final turn rechecks the owner, placement epoch, exact snapshot and live
predecessor, and mutation admission before appending. A newly active export,
changed predecessor or incomplete scan cannot select the snapshot. A refusal
leaves the live root alone; callers can retry against the new state. Offline
custody still runs the complete verifier under exclusive ownership. Neither
path repairs damage or changes the selector protocol. Read verification
assumes the pinned placement stays immutable under the same owner and epoch;
it is not a guarantee against fresh media damage after a checked read.

## Serve the selected survivor during mirror copy

Scope: one mounted, recovery-only, two-copy Pool with exactly one survivor.
Do not enable degraded writes. Keep the existing on-media recovery authority
and the requirement to export and reimport after publication. The user outcome
is exact live reads during copy and an exact writable successor that retains
its snapshots. The reference profile must enforce the same degraded write
refusal and final copy width; a baseline that accepts writes at width one is
not a matched durability comparison.

On installed `220dd99e4`, `live_device_rebuild` takes the engine's
mutable owner through `complete_mounted_missing_member_rebuild`. That scope
includes receipt discovery and reconstruction, candidate barriers, filesystem
and snapshot root reconciliation, and final topology publication. Dividing
the rebuild into calls without dropping the owner around media waits does
not help. The [foreground fixture](../../validation/missing-mirror-rebuild/README.md#foreground-reads-during-rebuild)
shows that holding just the rebuild caller after a candidate sync blocks an
already-open FUSE read on an otherwise idle memory-backed lab.

The fresh regular-file candidate's blank scan is a distinct, read-only
phase. The topology guard still excludes another mounted topology change,
but the scan retains only the opened candidate descriptor; the selected
survivor and the mutation capability stay with the owner. The file lock
excludes a cooperating creator. At rejoin, verify the live fence, owner
instance, predecessor roster and epoch, the named inode and retained file
stamp, capacity and nonoverlap. Then run the existing root authentication,
pending-label publication and recovery protocol before writing the candidate.
This assumes managed, cooperating file custody; neither an advisory lock nor
an inode stamp protects against arbitrary writes to the underlying device.
Raw block candidates and interrupted replacements are not detached by this
step.

For the remaining copy and cutover, keep one fenced lifecycle permit.
Separate the selected
read view from candidate preparation and reserve bounded work for each:

1. Under the owner, bind the job to the Pool, original roster and canonical
   selection, exact replacement identity and topology epoch. Capture only
   authority that the existing rebuild admits. A read uses the authenticated
   survivor and exact selected receipt and physical birth, with the read pin
   keeping those locations from reuse. A checksum-valid candidate is not a
   read authority. Reject the operation if the predecessor cannot stay pinned
   within the configured budget; do not make a whole-dataset copy or keep
   unbounded per-file state in RAM to make this work.
2. During copy, give a bounded worker batch exclusive writes to authorized
   candidate ranges. It may read the pinned predecessor, not resolve newer
   roots or mutate survivor selectors. Keep the foreground admission
   independent from candidate I/O and reserve service for both lanes. Do not
   lend a mutable Pool or Store handle off-owner. Reserve enough recovery
   capacity for a batch, and leave the old selection and its ancestry intact
   on refusal or loss. Where source repair or rotation is required, route it
   through checked owner publication; it is not an ordinary off-owner copy.
3. Rejoin using the exact durable job binding. Confirm the candidate payloads,
   publish receipts/roots in the existing ordered authority, and keep final
   roster publication behind the existing complete-root and durable-pair
   checks. Hold cutover exclusion only for the work that changes visible
   authority. A read already admitted on the survivor either finishes from
   its retained exact view or fails verification; timeout never authorizes
   reuse or takeover. Stop and export must account for workers and pins;
   a resumed job starts from durable lifecycle and selector evidence, not
   from the previous process's completion queue. Use the existing publisher
   direction rather than add another selection mechanism.

Fresh single-Store regular-file candidates are prepared in a private
Store; no mounted Store leaves the owner. The owner persists the pending
lifecycle first. Only the matching reservation can stage one bounded
noncanonical payload captured by the strict read path on the selected
survivor. The existing topology guard excludes detach and export through
the handoff. The mount remains read-only and concurrent readers keep
using the existing survivor path. Before and after each append and sync,
the candidate checks that its name still denotes the retained descriptor.
The owner rejoins only the exact live reservation, same roster and epoch,
matching media stamp, capacity and nonoverlap. These checks assume
cooperating custody; a file lock is not protection against arbitrary raw
writes during a barrier.

The sealed frontier avoids a second payload barrier only for a strictly
earlier birth on this Store. The owner still rereads and compares its
bytes before using the existing receipt publisher. A failed stage cannot
join; cold retry trusts the durable pending evidence, not the volatile
frontier. Canonical roots, raw-device candidates, interrupted rebuilds and
unsupported transforms do not take the detached payload path. Current
payload tenure is at most one 2 MiB object; the scan pages through the
existing index 32 keys at a time. Receipt discovery and final publication
still run under the owner.

This targets the payload barrier specifically. At `c1ec42301`, the counted
candidate-sync hold resolves to `copy_missing_replica`'s strict candidate
sync, not the subsequent placement receipt or final roots. Earlier double-copy
experiments served this window but lengthened the later serialized turn. Do
not accept that result: measure the longest paced read and total time to the
first durable write against the same-build baseline as well as both held
windows. If receipt and root publication still consume an unbounded interval,
keep that gate failed; an unchanged stored read path may not see a mixture
of the predecessor root and unrelated new placement generations.

The copy-phase implementation must pass the candidate-sync hold with exact
FUSE read progress, both existing blank/prefix cut rows, wrong-target refusal
without extra media changes, and exact snapshot/live/first durable-write
readback after cold reopen. Extend the hold to a fresh open and a read through
reconciliation before claiming general foreground service.
[`MissingRebuildStoreScope.v`](../../proofs/local-root/MissingRebuildStoreScope.v)
keeps namespace writes outside the rebuild capability. The
`DetachedCandidateBatch` model in
[`MissingRebuildRead.v`](../../proofs/local-root/MissingRebuildRead.v) checks
exact job rejoin, pin retirement and recovery after terminal custody. It
assumes the byte verification, durable pair and roots checks, and durable
selector recovery that the implementation must supply. It neither proves
scheduling progress nor authorizes reading from an unselected candidate.

On low-memory hosts, a bounded batch and foreground budget must fit even
with one worker; at scale, measure shared survivor queue saturation and the
cost of the final join separately. Reject this design if it achieves progress
only from page cache, copies an unbounded inventory, releases reproducible
read authority before publication, simply moves the full-copy stall to the
join, or starves repair. Measure near-full and cold/warm runs with equal
retention and degradation policy before claiming parity. There is no measured
media or scheduler deadline for the cutover at this point.

### Rebuild receipt and root publication

Three phase-specific FUSE holds now distinguish the remaining failure:
copy receipt sync, live-root reconciliation and fallback-root rotation.
The [mounted fixture](../../validation/missing-mirror-rebuild/README.md#foreground-reads-during-rebuild)
requires a fresh open and a pre-opened direct read to finish within each
hold. The baseline stalled in all three windows; the candidate payload
hold was already green. The exact-view implementation passes these
preparation holds on plain regular-file members; the selector hold instead
requires no foreground completion until the writer resumes.

Do not drop and reacquire the mount lock between arbitrary receipt writes.
A new receipt can disagree with the generation bound by an unchanged
manifest, and the raw current-index view follows receipt overwrites rather
than an authenticated predecessor. Nor is cloning the mount or reimporting
the survivor a remedy: it duplicates inventory proportional to capacity,
competes for exclusive media custody and cannot reserve the ranges it reads.
A warmed page cache hides both problems.

The next publication experiment should keep **one selected read view and
one writer**. Bind the read view to the admitted root, survivor descriptor
and predecessor births. Publish replacement work in funded, bounded batches
through the existing Pool writer. Quote the predecessor before overwriting
a current index entry and retain it until the cutover has verified the full
successor closure. Use existing history and range pins; do not capture a
second inventory or prewarm file bodies. Read admission must resolve the
namespace and manifest from the *same* root as the quoted receipt and
payload. A receipt generation mismatch is not itself a reason to trust
current placement. Reuse, including near-full checkpointing, must either
prove ranges disjoint or wait for the applicable pins, never for a timeout.

Start with the exact receipt publication path on the existing admitted
regular-file carrier, but exercise an actual fresh namespace open and
read, not just reads on pre-granted handles. Keep both root rows red until
the publisher can leave that same predecessor selected through live-root
reconciliation and fallback rotation. A pre-selection crash must recover
through the existing durable job, not through a volatile read view. A
verified successor can switch admission only in one turn; a fenced or
ambiguous selection closes admission rather than guessing. The unchanged
read-only/write-refused mode and no-candidate-read rule apply throughout.

The `PredecessorPublicationView` model in `MissingRebuildRead.v` specifies
this boundary: a receipt prefix or prepared roots cannot change admission;
root, member and both births must match; an ambiguous selection admits no
new predecessor reads; and range reuse needs the verified successor and
zero live pins. The model assumes correct quote formation and a correct
mapping from on-media observations to the four cuts. An implementation must
provide those separately.

Reject the experiment if it grows per rebuilt object beyond the existing
index/history, prevents existing near-full recovery, or cannot show both
foreground progress and bounded publisher progress at equal guarantees.
Measure cold and warm FUSE reads, first durable write after reimport,
small-media rebuilds and the retained live/snapshot bytes after the two
existing cuts. Add cuts on both sides of selection and an uncertain barrier
before qualifying read continuity across that selection boundary. Keep the
raw-device path and full production/release gate unqualified until tested.

#### Publish the read view before the final owner turn

A read that misses the view and starts waiting on the owner mutex cannot
use a view published later. Build and publish the predecessor view before
copying the candidate payloads, then release the mounted owner. A reader
that arrived during view construction can take the owner during private
copy, rather than queue behind receipt rebuild and root rotation. Readers
arriving at the later join see the already admitted view. If the view
cannot be formed, retain the serialized path. Recheck the exact selected
dataset reference and the mounted namespace under the owner before join;
if they no longer match, close the view and refuse the job. The view owns
no candidate descriptor; a copy refusal drops the read scope and retains
only the existing durable retry evidence. Selector exclusion is unchanged.

This changes the handoff order, not the allowed bytes or selection rules.
It does not promise a scheduling deadline or remove stalls across later
selector and re-arm turns. The paced read, exact hold and cold-cut results
must distinguish those paths. The current trace also identifies repeated
full namespace load at fallback re-arm; address that separately by
proving which freshly authenticated references are unchanged rather than
reusing a namespace solely because the filesystem generation matches.

In matched unoptimized FUSE runs, early publication moved two of three
longest reads from 738–746 ms to 460–464 ms; the third still took 713 ms.
The preparation, selector-exclusion and candidate-refusal holds passed.
A separate traced run showed all three longest reads enter immediately
after receipt preparation closes the view. They still wait for final
owner release, missing the later re-arms. Early publication alone is not
a fix for paced continuity.

The next reader experiment must distinguish “no scoped read view” from
“the scoped view is closed until the next publication”. When a rebuild
holds the owner, a supported foreground operation must be able to retry
on a new admission or take the owner on release, not enqueue irrevocably
on the owner mutex. The wait carries no namespace or media authority.
Use one versioned notification for arm, withdrawal/end and owner unlock;
check the version after subscribing, and retry admission with a fresh
view. Never wait while holding a raw range pin, the owner, or the view
lock. A bounded scope or unsupported request must still reach the ordinary
owner path; stale or fenced authority must never convert into success.
Test a read entering during a selector hold and completing during the
*next* preparation hold while the final owner is still locked. In the
same test, start a fresh path lookup during the selector hold. FUSE
can dispatch its GETATTR before the pre-opened READ; parking GETATTR
on the owner can block both, even if the READ would retry correctly.
Keep both operations on the same admission rule. The following mount
and cut tests remain independent requirements.

#### Reuse the fallback publisher's checked view

A matched trace of installed `86a8e9fb` and `96076eebf` on the same
regular-file FUSE workload reproduced the regression. The three paced
runs took about 874–875 ms and 1,025–1,027 ms, respectively, from rebuild
start to the first durable write after reimport. On the newer build, the
receipt rebuild and content relocation durations stayed within about
2 ms of the baseline, but four re-arms each spent about 25–26 ms in full
transaction validation. Rereading the authenticated manifest took under
0.2 ms per call. Removing that extra read did not improve time to the
first durable write in a separate debug build. Neither experiment is an
OpenZFS comparison. `first-write-investigation/checks.sha256`:
`a531ea11dc5198a659c62123d8d00793334675f9675dfd8d71f987c511315813`.

Test a short-lived publication witness instead of a second full content
walk after an unchanged-namespace fallback publication. Keep the first
full re-arm after receipt relocation: the logical namespace or content
paths can have changed there. For each later rotation, let the same owner
carry authority only from its own successful checked publication into its
next re-arm. Bind the witness to the dataset, exact typed immutable root
reference, signed root bytes, and exact in-memory inode, directory and
allocator identities. The witness requires a freshly verified selected
root which matches that reference and those bytes, a matching authenticated
manifest from the new root, a quiescent mount and a fresh joined raw read
lease. Readers still check selected placement, physical birth and payload
bytes for every admitted object. A failed or uncertain publication cannot
return a witness. Stale, malformed or missing evidence never authorizes
reuse; use the existing full re-arm or refuse it as appropriate. Never
carry a witness to a cold owner, raw unsupported route, or a different
rebuild; this changes neither on-disk recovery nor the three fallback
publications. A repaired or resumed owner still checks the full closure.

Do not promote the authenticated manifest alone, a filesystem generation
or `sealed_metadata` to a namespace proof. Do not retain decoded content
or add a second index. The witness holds one bounded envelope and Arc
references for one owner turn; it saves full content walks on a small
machine without consuming another worker slot. Larger mirrors can still
saturate at receipt rebuild and the first necessary full walk; it does not
bound those stages or solve raw-carrier read progress.

Reject the change if the same-source optimized pair cannot eliminate
repeated content walks and materially improve rebuild-to-first-durable
write without worse paced read tails. Check both foreground operations
across two selector holds, exact live and retained readback, both missing
slots under near-full refusal, candidate substitution and sync errors,
and the cold before/after/repair cuts. Include a mismatch case for each
witness binding and an uncertain publication that yields no witness. Keep
the older installed baseline and the equal-guarantee reference gates
separate; faster local re-arm alone cannot pass either.

The December 17, 2026 guest check built separate optimized CLIs from
`13614629a` with and without the witness. The first pair used a shared
Cargo target that returned byte-identical executables; discard it. With
separate targets, the three untraced paced runs reduced median rebuild
time from 707.8 to 653.1 ms and time to the first durable write from
870.1 to 820.3 ms. Read p95 stayed in 0.20–0.24 ms, p99 fell from
18.85–19.08 to 8.91–9.15 ms, and the worst observed read moved from
38.69 to 40.55 ms. In a separate traced run, the first full re-arm still
took about 18 ms, and the next three fell from about 18 ms each to
0.21–0.24 ms. These are development builds, not the signed package or an
OpenZFS comparison.

The prototype passed the mounted selector crossing, candidate substitution
and copy-sync refusal and all 22 capacity rows. The canonical-selector
before/after cuts and both two-cut repair rows recovered the exact
prior live and retained bytes and resumed the same pending member GUID.
These were QEMU cuts, not host power cuts. The binding test rejects an
altered dataset, root kind, key, digest or generation, and independently
rejects replacement inode, directory and allocator maps. Altered signed
bytes fail closed; an injected post-write, pre-sync error yields no
publication and leaves the prior reference selected. The Rocq model
checks reuse given the observed exact bindings and a fresh lease, not
the storage implementation or physical persistence.

| Guest evidence | SHA-256 of manifest |
| --- | --- |
| Untraced separate-target FUSE pair | `0d2ee78c3427a16f4c6dadb11240c55fc5f4282ab33f29d65de98d4a931c6251` |
| Traced separate-target FUSE pair | `b57952a2dccea7bc4b77e4173375a9ddb94fc9a6c899aa716a07a347aad2c048` |
| Capacity and recovery evidence summary | `d92e8619e559455029f1a5faa5837f00d54e0b19ec004ef717b41e25c196b966` |

#### Cold retry after root reconciliation starts

Fresh rebuild, partial receipt rebuild, and root reconciliation are not
interchangeable. After receipt evidence is stable but before topology
selection, the recovery mount chooses the exact survivor's canonical root
before the candidate joins. Resume that same root. Do not select by the
highest generation across the old-roster survivor and the joined candidate.
A newer unselected canonical payload cannot displace the selected birth.

For this turn, require the exact pending member binding, stable evidence
and a converged receipt ceiling. The two selected raw receipts must be
identical or immediate physical parent and child on the configured pair.
Both must authorize exactly that pair. Check the survivor's selected birth
and the other member's matching bytes before changing either member. A
candidate with the newer choice must prove the survivor's receipt is its
immediate retained parent and read that parent's payload, not a search
by hash. A lagging candidate must already hold the exact selected bytes
in the prepared append. A shadowing append can be replaced only with the
bytes already authorized by the survivor. Select the same receipt wire
again only where repair is needed. A second cut must leave the survivor's
selection unchanged in meaning and leave the same exact retry available.
No match means refuse without authorizing another topology or root. This
is not the healthy-roster rule for finishing a prepared canonical
transition, nor does it confer authority to read from the candidate while
a foreground read scope is live.

#### Near-full refusal must leave an exact readable view

A complete receipt count does not prove that the filesystem can finish
reconciliation. The small-media fixture found `ENOSPC` before topology
selection even though every rebuild receipt verified. The same mount
returned `EIO`; a fresh survivor import recovered the acknowledged live and
snapshot bytes and the same pending replacement GUID.

When all receipt pairs verified and the exact missing-member operation is
still pending against the old durable roster, the mounted owner can use the
same historical generation check as a cold survivor after the mutation scope
ends. The current payload and receipt still pass the ordinary strict
replicated read; the historical receipt must name the same survivor and
missing peer, and match the current payload's length and digest. The
historical match is not a selector decision or a new candidate-only read.
An indeterminate Pool selection does not admit this joined-roster check.

The mounted preparation must fund receipt work and the full root closure
on each required member, including live, retained and fallback roots and
publication overhead. Capacity must be measured against the actual append
window and retained allocations, not free bytes from `statvfs`. If full
funding is not possible, refuse without orphaning the still-selected read
view. Selection uncertainty is different from a known preflight shortfall:
keep the reopen fence for the former. Do not equate exact recovery after
export with continuity on the present mount. Compare the smallest passing
layout with the measured refusal and a larger, otherwise identical pool.

After reconciling the roots, the same exclusive rebuild turn must refuse
an unselected raw successor if the actual Data append window has no credit
above the recovery reserve. This keeps the predecessor topology selected
and the exact replacement pending. It cannot revoke a successor whose
labels already selected it: finish that pending lifecycle record instead.
A positive balance is not a guarantee of any particular write size, nor is
this final check a substitute for funding the whole closure before it starts.

#### Fund the cold successor, not only the rebuild owner

The [installed raw-loop sweep](../../validation/offline-transfer/README.md#offline-verified-1fe24b6b0)
is red at 17,936 and 17,952 KiB for either missing member. Both intact
controls accept the 8 KiB durable write; the rebuilt successors refuse
it in `write(2)` after a successful writable import. Both acknowledged
versions recover. In a separate software trace at 17,952 KiB, one run
had 98,433 logical append bytes after receipts, 80,999 after snapshot
reconciliation, 54,065 after the live root, and 16,373 before and after
label selection. The cold writer observed 7,798 bytes against an ordinary
11,281-byte buffered claim. The other missing slot observed 18,638 at
selection and 10,063 on the cold writer. This trace counts the current
allocator's permitted append budget, not physical bytes written during
open. A cold writable Pool starts above the durable receipt generation
ceiling and prices a new marker and its seal; the rebuild can still be
using its reserved generations. Other mandatory recovery work, such as a
selected volume reclaim cursor, must be charged separately if present.
Private diagnostic manifest `loop-capacity-positive-credit/checks.sha256`:
`2e9a42aed6bc9a53e57a4a81f454feec5ecf73519816c1b77c0e64b34331a27e`.

An observation-only build of the same revision ran the existing Data
append-credit calculation at cutover with the cold receipt cursor. In
both slots at 17,936, 17,952 and 17,984 KiB, its result matched the raw
credit of the cold Pool and of the returned runtime. The two 17,936 KiB
quotes were zero; the 17,952 KiB quotes were 8,719 and 10,123 bytes; the
17,984 KiB controls retained 40,463 and 40,343 bytes. There was no pending
volume reclaim in these histories. This checks the marker charge at those
append heads, not the cost of the full closure or of later open-time work.
The diagnostic and Coq reserve arithmetic checks are separate from the
installed archive, in `diagnostic-rebuild-cold-quote-1fe24b6b03d8537da3217c3f689750dc115f1f33`
on the same archive volume. SHA-256 of `run-and-proof.sha256`:
`9e33fc459e317ec28114fa2f57344ff1bd7b544f14d6d1b767abda58d92888b1`.

The existing no-omission inventory checkpoint planner found no safe
window on the short member for either failing geometry, at cutover or
immediately after the receipts, snapshot, and live-root phases. The
observed member was checkpoint-ready and had no active Store read pin.
The phase estimates came from this workload's measured append costs;
no checkpoint was installed and the tests still failed at the same
write boundary. Do not rely on that planner to restore the missing
credit after spending the root closure. The separate `checks.sha256`
for the cutover-only and multi-phase observations are respectively
`ccb7bcc0d9029472615a76fdb9fc4873c4f20eafde505e670160fd9fa3f043a2`
and `27ca3d90e61a8c5e9ca439eb60df3ba4219728388a666217678bf630ced4c91a`.

`4cfadbe1c` changed the immediate generation-marker quote to use the
actual post-marker span geometry; deferred projections still use the
worst-case gap. The strict marker costs 288 bytes with no seal due at
this frontier. The focused build and FUSE loop test ran at `3f0b9db23`;
only Markdown changed before integration. Both 17,952 KiB replacements
now pass the durable cold write and readback. Both 17,936 KiB replacements
still select a writable roster and fail the write; their intact controls
pass. The remaining cutover guard must price ordinary successor work,
not assume positive raw Data credit is a funded turn. See `InventorySealBudget.v`
for the cursor arithmetic, and the archived `gate-final/checks.sha256`
`064c2b7c104b1b1d04b9eeb00800693c473cd06d14da0e42a811b4135b1b63b6`
for the carrier cases (including those two expected reproductions).

`1722adb97` requires enough warm and cold Data credit for the normal
minimum buffered file claim, selected grants and existing holds before
selecting a new raw roster. It prices the smallest nonempty write from
the ordinary manifest, chunk and canonical-root costs, not a byte
threshold fitted to the sweep. The strict FUSE loop test requires the
same pending GUID and path on a cold survivor after refusal. Both slots
refuse safely at 17,920, 17,928 and 17,936 KiB; both slots at 17,952 and
17,984 KiB still pass the durable write, exact cold readback and scrub.
The 17,936 and 17,952 KiB intact controls pass. The blank and durable
receipt-prefix process cuts pass separately; a Pool test also resumes
an already selected successor without requesting a fresh quote.
These are development-carrier results, not an installed-package or
physical power-cut result. The strict sweep and process-cut manifests
are `b1cbe82e3c3fcbb83b99313715cdb03520ded400fa48d9a4f91d4f8fcde908d7`
and `891142256e9ee85837cbd7e363c9cc4008ee5b1c240eb14ff5a27a6aee584c00`.
The guard runs after the receipt/root closure. It does not replace an
earlier quote for the entire closure, exact metadata publication or
reclaim work performed by a writable open.

The `16d9e80c5` reclaim hold also shows why the one-byte floor was
insufficient: preserving retry subjects increased immediate credit just
past that floor. At 17,936 KiB the cold writer still saw exactly the
quoted 9,253 bytes. The one-byte claim was 2,806 bytes; the actual 8 KiB
buffered claim was 11,281. No import-time credit decrease was needed to
reproduce this failure. At 17,928 and 17,952 KiB the cold quotes were
1,343 and 25,125 bytes respectively. See `tiny-quote/checks.sha256` under
`exact-candidate-16d9e80c.eDCtZV`, SHA-256
`abfd9d4e2e88e636a4f440dad850ab70b30636ac1281ea610234ced7c675e571`.

Use a concrete first ordinary turn: two filesystem accounting blocks at
offset zero in a new empty regular file. Price its full and tail chunks
using the mounted writer's framing, manifest rows and selected canonical
root length repriced on the joined roster. Use the same chunk grain as the
next owner; changing it changes the quote. Include held grants and check
both warm and cold Data credit before publishing any successor label.
The bytes are a reference operation, not a threshold on raw space. This
chooses a meaningful small write over arbitrary write sizes or a second
management-only allocator. The quote is constant work, paid once by the
exclusive rebuild owner with no new media records or foreground tax; it
can refuse to select a pair that could fund a smaller write. It does not
by itself fund mandatory cold ingest/retirement, file creation metadata
or all filesystem barriers. The real carrier must still verify create,
write, file/parent sync and cold reads at the boundary.

The next implementation experiment should quote the actual successor
closure under the existing exclusive rebuild permit. Inspect the selected
live and retained roots, immutable metadata batches, reusable exact
receipts, and all four fallback slots. Charge the real record and barrier
cost on each member in publication order, including the cold receipt
marker and any obligatory open-time work. Use the ordinary write planner
to check that a cold successor has a funded data and metadata turn at the
same replica width, without counting recovery reserve as data space. A
quote is not a second selector or permission to write through the
recovery mount. It becomes invalid if the admitted identities, selected
root, append heads, or receipt reservation change outside the plan. Use a
bounded walk with the existing inventories, not a second inventory or a
cache of file bodies. Keep refusal before the first successor label and
retain the exact pending binding. Already-selected labels always take the
existing finish-forward path, even if a fresh operation would now refuse.

Do not raise the current guard to a tuned byte constant. That would hide
this workload while leaving different roots, receipt geometry and cold work
unpriced. Likewise, do not skip fallback slots or reclaim old generations
based only on the prepared successor: a cut can still require the
predecessor. A checked relocation or reuse pass can reduce the cost only
if it keeps every selected and pinned lifetime and pays its own writes.
The first experiment should leave the layout and publication order intact
and expose which existing planner operations need a nonmutating quote.
No on-media change or new write-size guarantee is proposed here.

Reject the experiment if the smaller already-readable refusal loses either
acknowledged version or changes the pending GUID, if an admitted successor
at either measured failing geometry still refuses the durable write, or if
the larger rebuilt control unnecessarily refuses. Repeat both missing slots,
the matched intact control, and the blank/prefix/selected-successor cuts.
For a refusal, check the still-mounted direct read, write refusal, and
cold survivor. For success, check a cold writable reimport, the transfer,
file and directory barriers, then exact cold reads and scrub. Measure
additional walk cost and memory against the same-build path: small hosts
must not hold a second index, and large mirrors must not pay a full-graph
scan per batch or hold foreground read admission across an unbounded walk.

## Stop, cancellation, and ownership return

- **Mounted export.** `request_shutdown` holds the unmount/secondary inventory
  across normal unmount and secondary join/close; it refuses a failed normal
  unmount rather than using lazy detach as proof. `pool export` waits for a
  separate completion, not just admission of the command. The mount loop
  disables its scheduler, drains attached carriers, stops the clustered RPC
  owner, joins the primary FUSE session, and calls `close_mounted` under the
  Pool owner. That close stops its internal background runtime and can wait
  on final sync and reclaim. The configured grace period does not bound
  those joins, the block-export condition-variable wait, or member I/O.
- **Preserve error distinctions.** The mounted path accumulates carrier-drain,
  RPC-stop, close, label-export and lease-release results. The label-export
  branch at this pin gates on mounted close, not all preceding drain results;
  lease release is attempted in its own later step. This is not a demonstrated
  stale-device failure. Before weakening or splitting the owner, trace which
  drained-with-error results mean revoked I/O versus custody still outstanding.
  A final error reported to the operator is not by itself proof that no
  successor can attach.
- **Admin transport.** The listener spawns a thread per accepted live-owner
  connection and joins those threads when stopping. The per-stream read
  timeout governs reading the request, not the command's lock or device wait;
  reply writes and that wait are separate. A stop request and diagnostics
  need reserved service and bounded admission. Do not authorize an arbitrary
  admin request to hold a lifecycle permit indefinitely.
- **Clustered POSIX orphans.** Explicit remote `Release` dispatches engine
  release and removes the bridge row on success. Engine release may discard
  a parked plan and finalize a zero-link inode on last close. Transport close
  removes the session but does not invoke that branch; writer changes clear
  bridge tables, not engine handles. Multiple same-incarnation sessions are
  intentionally not equivalent to a permanent disconnect. A reconnect grace
  needs bounded handle/owner state and an exact retirement rule; expiry must
  resolve all old handles, not just drop routing entries. Never execute
  release I/O under the ingress/observer lock. [RPC owner](../../apps/tidefs-posix-filesystem-adapter-daemon/src/cluster_vfs_rpc_owner.rs),
  [bridge](../../crates/tidefs-vfs-rpc/src/vfs_engine_bridge.rs),
  [engine release](../../crates/tidefs-local-filesystem/src/vfs_engine_impl.rs)

## What the smaller boundary must prove

Keep lifecycle admission short: reserve a versioned per-dataset or member
transition, stop new conflicting work, then release the registry before
quiescing or joining. Commit the actual change only after validating the same
transition and custody. Give publish, repair, reclaim, retirement and recall
bounded admission and a service share; skip blocked jobs without spending the
last runnable slot on them. Never wait for a member, RPC reply, notification or
thread join while holding a dispatcher or registry another completion needs.
Keep per-member and per-dataset budgets even on a small host with one worker;
increase concurrency with independent work, not the size of an unbounded queue.

Focused acceptance should hold a foreground barrier with a ready reclaim tick,
then hold a maintenance operation while another dataset reads and status or
stop executes. Separate wait-to-start, time holding guards, and time in device
I/O. Add a held opener or lost peer, ensure dirty/unknown state is not silently
released, and verify exact successor bytes and bounded pin retirement after
quiescence. Prove completion under explicit fair-service assumptions; no
scheduler can guarantee a successful write to a failed member. No new carrier
runs were made for this source pass.

## Wake the attached ublk queue for close decisions

A mounted owner can enqueue detach just after the ublk queue starts a 100 ms
wait. When Linux completes `TRY_STOP_DEV` on a separate control ring, the last
block tag may also retire before that result is available, leaving another
empty wait. The Linux 7.0.0-44 withdrawal trace showed both waits in the same
close; `TRY_STOP_DEV` itself returned in 12–15 ms in those repeats.

Give each attachment one private Linux eventfd. The owner posts the detach
request or sets the existing shutdown flag before ringing it. The safe-stop
worker publishes completion before ringing it. The serving thread alone arms
one level-triggered poll on its existing data ring and consumes the counter;
a signal before poll arming or several signals at once still cause a recheck
of the request and result. Keep the existing timeout as fallback, including
when the eventfd or its poll cannot be used. Do not start a helper to poll the
data ring or wake on ordinary writes.

The doorbell is neither a block request nor a stop decision. Its completion
must not retire a real FETCH or COMMIT_AND_FETCH tag, including in the final
ring sweep. Continue serving Linux I/O while normal stop is undecided. Busy
refusal preserves the disk incarnation and accepts further I/O. Only the
successful kernel decision, the existing tag drain and final storage flush
permit a clean detach reply. Standalone original disks retain their existing
control path. The model `proofs/host-device/AttachedUblkWake.v` checks the
separation under a private level-triggered counter; it does not verify Linux,
Rust memory ordering, or media durability. Repeat the real busy, socket-loss,
synced detach and exact reopen arms, and measure untraced withdrawal separately
from serial `fsync` throughput.
