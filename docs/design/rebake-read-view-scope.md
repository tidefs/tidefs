# Preserve unrelated read views during signed rebake staging

Keep unrelated open-file views during a verified, append-only rebake step.
Withdraw the moved file's view before that step, and close Pool-wide detached
admission before the selector path. If the owner cannot establish the narrow
scope, it must defer the optional move. Never infer the scope from the file
named by the request or from a successful barrier.

This is a release design, not an enabled path. The [private mounted trial](../../validation/performance/hosted-singleton/REBAKE-SEAL-TIMING.md#keep-an-unrelated-open-read-eligible-during-the-hold)
showed that an already-open 256 KiB direct read of another inode could return
exact bytes during a held dependency seal. It did not detach the seal, prove
unchanged authority through selection, or exercise the release carrier's
admission, fresh opens, small reads, or close.

## Bind the scope before issue

The mounted owner constructs a private one-inode scope from the authenticated
source and the exact operation it will issue. Bind it to the Pool and owner
incarnation, dataset, replacement attempt, selected predecessor, inode and
its live signed key and data version. Use the existing exact capture and birth
checks; neither the worker nor the caller can mint the scope. A reused inode
number, equivalent logical bytes with a new birth, changed mount ownership,
or a spent attempt does not authorize reuse of the scope.

For the first release candidate, require the clean plain singleton profile,
no other writable carrier on the Pool, and the existing bounded signed
single-file replacement. Preserve the namespace, file attributes, snapshots,
protection policy and placement epoch. Do not copy the QA-only root-mount
switch: [the current owner](../../crates/tidefs-local-filesystem/src/lib.rs)
already has a primary open-read slot range. Let the installed open-read
admission decide which requests qualify.

Authorize preservation only for one staging issue whose complete effect is an
append of fresh dependency records and receipts. Check vacancy, reserve and
exact source births under the owner. Do not keep unrelated views if the
operation can repair or rotate authority, move the raw window, overwrite a
reachable key, process pending deletion or retirement, fold another inode's
work into the seal, or invoke a broader fallback. A successful signed successor
validation later does not establish those earlier effects. In particular,
comparing inode records and committed keys near installation is too late to
justify preserving views during the first seal.

The [test-only bounded rebake](../../crates/tidefs-local-filesystem/src/recovery/bounded_rebake.rs)
provides useful boundaries: `PreparedChunkMove::seal` and
`SignedSuccessor::stage` keep staging separate from selection. In the
[Store](../../crates/tidefs-local-object-store/src/pool/mod.rs), the
protected-staging branch already checks the exact prefix, including its
terminator, against the current raw window and runs a single funded issue
without the ordinary repair or rollback fallback. Bind the scope to that
branch at the call to `issue_funded_replacement_stage`, after the exact
plan and debit, before it changes the index or receipt frontier. The owner
must check view-gate readiness before charging an unissued step. A capacity
quote or a checked endpoint on its own is not that binding.

The public staging call is not a witness of this branch. It first verifies
the live selector, receipt, root and generation marker. Exact all-existing
inputs can then issue a standalone data barrier without an append. A mixed
batch reads the reused pairs before and after the funded append. For the
first scoped candidate, require all-new pairs; refuse mixed or all-existing
inputs rather than widen the scope or remove existing verification. Leave
the existing restage behavior unchanged for the serial caller. The
[raw singleton trace](../../validation/performance/hosted-singleton/REBAKE-SEAL-TIMING.md#distinguish-funded-append-from-exact-restage)
checks the branches and refusal cuts, not the mounted gate.

At each staging boundary, take the independent
[service debit](deferred-service-budget.md) before I/O. If the Store cannot
promise an append-only issue without a broader fallback, leave that step
unqualified. Do not turn broad invalidation into permission to run optional
work on an unbounded shared route.

## Use the same gate as detached read admission

Order transitions with the existing open-view admission and pin acquisition.
Take the Pool owner before the short view-table lock, not the reverse. Check
that the ticket and append effect are still current under the owner. If the
view-table lock is busy, defer before issuing. Remove every binding for the
moved inode, not just the supplied handle. Retain only views already eligible
under the normal rules and for the same owner. Never publish an old view from
the scope record after releasing the owner.

| Owner step | New detached read admission |
| --- | --- |
| Preparation or pre-issue refusal | No new policy; leave existing views alone. |
| Verified append-only stage | Moved inode withdrawn; unrelated eligible views can still take their existing member pins. |
| Final read and selector step | Close admission Pool-wide and clear the open-view slots **before** calling the Runtime selector path. |
| Refusal after slots were withdrawn | Do not restore old slots. Once the owner proves the predecessor is still selected, healthy and installed, ordinary admission can create fresh views. |
| Selection and live install | Keep admission closed until the existing root seal and the bounded mounted install both succeed. Later opens may publish fresh views. |
| Uncertain append, selector failure, or install failure | Close admission and clear views before returning or releasing the owner. An uncertain effect follows the existing fence and recovery path; never reopen admission merely because a worker or barrier returned. |

Do not hold the view-table lock across member I/O. The first scoped staging
path may complete an already admitted unrelated read only through its
immutable mapping and live member pin. Define admission at pin acquisition
under the view gate. A read already admitted before closure retains its
pin until terminal collection; closure cannot reclaim its bytes. If an issue
can make even that previously admitted mapping unsafe, it is not eligible
for scoped staging. The append-only proof must hold for a short or failed
write too: a read may have pinned after issue but before the owner observes
the error. It must still be reading unchanged predecessor records. Withdrawing
a view cannot revoke a page already accessible to a client. For selector
uncertainty or failed install, retain the mount stop and reopen requirements
in [the mounted install design](foreground-storage-redesign.md#install-the-sealed-successor-before-replying-to-the-mounted-caller).

The detached source uses the Store's shared index, not a copied index.
Keep its lookup lock out of the member wait as well. If the admitted
read still needs a lock held through the barrier, the scoped view has
not bought foreground progress. Do not copy the whole index to fix that.

Keep the first selector boundary deliberately broad. The
[Pool Runtime](../../crates/tidefs-pool-runtime/src/lib.rs) can encounter
an error after issuing selector work or during the final root seal. Checking
`publication_requires_reopen` after the call cannot close the earlier
admission window. The signed fixture's `try_select_and_install_file` now
clears the shared table before `Validated::select`, while still holding
the Pool owner. It does not publish new views during selection or install.
For a release carrier, reuse the ordinary owner fence rather than
adding a parallel release latch. Implement the gate in the existing view
path, not as a second cache or another lock around every `pread`.
An owner fenced by a rebake cannot open new detached views in the same
incarnation. Resolve the old provider's custody and verify the selected
root in a new owner before admitting new views.

The open-read publisher now checks `PoolRuntime::publication_requires_reopen`
under the existing Pool owner borrow, before adding a binding or building
a new view. The Store can still supply a detached source after a
Runtime-only failure; that source does not make the installed inode
current. The check does not revoke a pin that was already acquired or
replace withdrawal before selection.

In [two Linux loop holds](../../validation/performance/hosted-singleton/REBAKE-SEAL-TIMING.md#close-new-detached-admission-at-the-final-staged-root-read),
neither the moved file nor a sibling dataset could take a new detached
pin during the final staged-root reread. A sibling read with an existing
pin completed before release. This checks the signed fixture and shared
view table, not a held selector write or a production FUSE transition.

The signed fixture now checks validated record births under the same
owner borrow before withdrawing views. On a Linux file-backed singleton,
an inherited dependency with identical bytes and a new receipt birth
refused without member I/O or a credit debit. Both views stayed installed
and a sibling read returned exact bytes. Cold reopen kept the predecessor
and snapshot. The fixture still closes all detached views before admitted
selector work; this does not enable production rebake.

A sibling `fsync` can also change the Pool selection without changing
the source dataset root or any validated birth. The signed installer
checks the exact Pool capture under the same owner borrow before clearing
the view table. Runtime still classifies the stale attempt; it cannot reach
the final read or publication on that attempt. On a Linux loop member,
both views stayed installed and returned exact bytes. Removing the
capture check withdrew both views. See the [refusal and recovery test](../validation/performance/hosted-singleton/REBAKE-SEAL-TIMING.md#preserve-detached-views-on-a-stale-pool-capture).

## Acceptance on the mounted carrier

[RebakeReadViewScope.v](../../proofs/local-root/RebakeReadViewScope.v)
checks the scoped admission rule, closed selector and fault admission,
and the separation between view withdrawal and pin release. Its effect
and owner inputs are assumptions. It does not prove the Store's append
classification, linearization under the Rust locks, read completion after
an actual device stall, or carrier behavior.

Use the existing dependency hold as the rejection test for the production
boundary. Hold the same first pre-selector barrier; verify an already-open,
traditionally eligible guard read completes exactly, and verify a new moved
file read cannot use its former view. Then hold the final selector path and
verify neither view can acquire a new detached pin. Exercise an already
pinned guard through closure and collect it before reclaim. Reject mismatched
birth or attempt and a stage that would turn over the append window. Inject
uncertain append and selector failures plus an install failure after the
final seal, then check no new view admission and no clean rebake success.
After stop and custody drain, verify exact selected file, sparse layout,
guard and retained snapshot using the real read-only reopen. Record process
cuts separately from device or power loss.

**Is this good enough?** A narrow view withdrawal preserves useful work
without a new worker or extra read cache on a small host. It cannot remove
a physical device stall or make time spent under the same selector disappear.
On a wide host, avoid global revocation during verified disjoint preparation,
but do not relax the first selector fence to chase aggregate throughput.
Measure offered foreground p95, completion/backlog and full rebake drain on
the installed mount, with the same durability and matched OpenZFS settings.
The private loop fixture makes no OpenZFS, Ceph, or scale claim. If the
mounted performance dependency or the shared-queue blocking bound still
fails, leave the production route disabled instead of extending the fixture.
