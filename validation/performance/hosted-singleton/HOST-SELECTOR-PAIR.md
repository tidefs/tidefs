# Canonical receipt selector pair on the host write lane

The private singleton candidate submits both copies as one job on the
existing host-wide write lane. The request carries 160 immutable bytes:
the exact predecessor and its successor. The worker derives the fixed
member offsets and copy order, checks both old copies, issues one write,
`fdatasync` and readback for each successor copy, then rechecks the first
copy after the second barrier. A failed or uncertain post does not become
a second media attempt. The worker holds the received member and import
descriptions for the job; it has no authority to choose or install the
Pool's live root. The owner accepts success against its own predecessor.
Selector repair stays local.

This test carrier still waits inside the existing FUSE callback. It is
not a change to mounted scheduling. While the worker was held, an
independent ordinary WRITE on the same mount stayed in the kernel; the
owner did not consume it from `/dev/fuse`. Another Pool did a fresh write
and sync through the other provider worker. Releasing the first Pool
allowed both same-mount files to sync and reopen exactly. The companion
body-hold control still allowed independent same-mount file sync.

| Worker cut or fault | Observed outcome |
| --- | --- |
| Before copy 1 | No sync reply. After owner death, import refused until the provider died. Cold reopen returned the predecessor. |
| Before copy 2 | No sync reply. The first copy had crossed its own barrier. Takeover still refused during provider custody; cold reopen returned the exact successor. |
| Erase copy 1 during copy 2 | The post-barrier readback refused `fsync` and retry with `EIO`. The surviving copy recovered the exact successor. |

Every row checked the peer's acknowledged bytes and guard, the original
Pool's guard, and the unselected second file. These were owner/provider
process cuts on disposable file-backed Linux singleton media, not power
cuts. The [Rocq model](../../../proofs/local-root/HostedSelectorPair.v)
checks the predicates for posting, exact completion and owner acceptance;
it does not prove socket transfer or mounted progress.

Keep the runtime private. This validates the provider step, not a
performance result or a new release. The next implementation must park
the FUSE reply and release dispatch and the owner while a verified prepare
holds one publication ticket. While the selector is held, prove that a
second same-mount file reaches the member and completes its own body
barrier and readback, without starting a second selector. Retain the
exact cut rules and the takeover refusal. The previous
[matched singleton comparison](BUFFERED-SELECTION.md#matched-openzfs-bracket)
still fails the OpenZFS gate.

| Artifact | Revision or SHA-256 |
| --- | --- |
| Runtime source | `405dcd4b6ffeccf1b2d0b7083f1c9b3294532b90` |
| Mounted fixture | `b5ccc7738cfeeb2f73fd2ea4b950b754654b0d8f` |
| CLI | `0bd44304da3b37c13eb0f08cd5bf556b0f774ce0489b64abd5fbfc96bbda2f9b` |
| Provider | `7b5de4b7c573c9e2ec92f1195a1548bd441c542fb7b77d485011d4314705aa74` |
| Release | `a14ba4aa99fd8efd21d160ef3251c471c241d763307b98271f6237fc8c760206` |
| Before copy 1 | `5ff4fff29653f5c5c8644df4381a408c34dd73ba8d9b33b6955277c565815eb8` |
| Before copy 2 | `67f12fd84afe19f2f1bb711fd8fb30844c972f6a799904c3a82a123b794a1e9f` |
| Lost copy 1 | `8648eee77fad4a29d32f6cb9ae0d80df3ffdce146639883d09407e68e96d82c2` |
| Body-hold control | `bb406c7ac3bcc91353b921a9c562d173a48f2758523b7d3e1dab6157bfdd868e` |

## Member frontier continuation

A private follow-up binds completion to the same append-gate ticket,
raw span epoch, tail offset, next sequence, and exact selector
predecessor. Before owner acceptance, this uses the existing detached
append gate, not a second publisher or a per-mount executor. The gate
excludes a second selector and ordinary appends, but does not prevent
installation of a disjoint reserved body. A lost gate stays closed until
reopen. The [Rocq model](../../../proofs/local-root/SelectorFrontier.v)
checks the gate's state transitions, not physical geometry or transport.

On disposable Linux, the provider was held before the first copy. In
all three member-level runs, a 64 KiB body on the same member completed
its barrier and readback; its bytes were exact, its key stayed
unselected, and the original choice and append frontier did not move.
After the hold, applying the verified result reopened append admission.
Changing its expected sequence or dropping it did not. A fresh read-only
open recovered the exact successor in all three cases: the on-media
pair finished even when its live completion was rejected or lost.

The mounted release, both process cuts, first-copy loss, and buffered
body hold controls passed again. The mounted caller still joins and a
same-mount WRITE still does not reach FUSE during the selector hold. The
next boundary is the actual shared-checkpoint caller: return a pending
publication instead of joining; hold the Pool candidate and exact
filesystem transaction; resume owner acceptance before any retirement,
derivative updates, or sync reply. During the wait, park operations that
need the append frontier, including lease refill; do not broaden the
body exception into general mutation admission. No performance rerun.

| Artifact | Revision or SHA-256 |
| --- | --- |
| Runtime source | `2924767214ffad9bb021597ec7ade088f7fea713` |
| Member witness source | `315cfba7fd3804985e5da9ce9a97e9a722e1ef22` |
| CLI | `880687f216959bb4fcc649c2762e1c2e8b542c9deb9feee02f9a877728536a80` |
| Provider | `6c628f11c30627301995b61a234996b71e7f2aee380aefbfa3062b8c9e05b5bc` |
| Member test binary | `ff17b571012b2d6bd2eadc21d0aa32fd2f05f9a1e6fb330719f8eb8447a59f67` |
| Exact application | `c9fa9f6be5263b985c4b59be4d91ca61449863d6cfdd105999c29a2ef5d1e0bd` |
| Stale completion | `9da8c40877a932153ea49dd70cfd7f248435cf9483a1d6b871aa60cafc05ca4c` |
| Abandoned completion | `2e37fc19f2236ef7446fe23df1383cef8476fa520f9a5ed3146c46b978b0306f` |

## Pool checkpoint continuation

On a qualified raw singleton, the existing bounded shared checkpoint
prepare can return a pending selector after appending and verifying the
immutable dependencies, canonical root and exact receipt. The pending
value retains the typed candidate at the owner; retaining it does not
publish anything. Completion verifies the exact member ticket, receipt
and final barrier before installing that candidate. A second canonical
publication is refused while the ticket is live. A failure after the
prepare started is not eligible for serial fallback. Existing synchronous
callers, protected transactions and externally leased owners retain their
serial behavior. The [Rocq model](../../../proofs/local-root/SharedSelectorCompletion.v)
covers these control states, not the physical barrier or filesystem.

The funded singleton witness uses the real shared write provider and typed
Pool root. While the provider was held, the owner returned Pending,
returned the exact prior filesystem root, and refused another publication.
Clean completion advanced the live root exactly once. Dropping verified
completion or erasing the first selector copy left the live owner fenced
at the prior root. Fresh read-only open recovered the exact successor in
all three cases. The writable-reopen setup needed one ordinary put to
fund its existing receipt-generation lease; an unfunded shared prepare
fell back to the synchronous path and did not qualify for the hold test.

Mounted controls for both process cuts, first-copy loss, release and
buffered body overlap also passed on this build. They did not opt in to
pending metadata publication. The open gate is the FUSE path: park the
exact filesystem transaction and its reply, allow a different reserved
body to finish stable media, then retire only the selected transaction's
state after Pool acceptance. Re-running `fsync` after a parked prepare
would not test this. No performance rerun or release claim.

| Artifact | Revision or SHA-256 |
| --- | --- |
| Runtime source | `f05cc23dea15bda7a897298acef012dbd3292f1e` |
| Typed witness and runner | `0db74598c56a8bf6e270863b366094983e976ab2` |
| CLI | `8e11ad279e0b6ec5d4d159800c9865169454ede05e670aedd56876a7d5e404f6` |
| Provider | `e385b173d775615a59aeec8e4bc1f8b784e1cb48b91ac6b3cc62f6f77e8daea3` |
| Pool test binary | `09e96489cd02a7444462858e9d469454d19b775db4e212b847e2600febc140b6` |
| Apply | `05b5e77127f846c1ad7411b67b7c0e83c2f368ef89d67ceb34d0cf0ecfc9ab52` |
| Drop | `4ed4424249254439e08286bc1c5f68492191015133c24c4fbfe5f2a61df131a3` |
| Lost copy | `9f2361d1b352babd51a22bf69f227525b3016ccc672ae4fb8f89a3fdc889baa2` |

## Mounted fsync continuation

The private Linux singleton now parks the exact FUSE `fsync` reply after
posting the selector. The existing dispatch loop polls the provider's
completion; no per-mount executor or engine lock waits for that I/O. The
owner completes the typed filesystem transaction and its original final
barrier before the adapter retires dirty state or replies. An independent
reserved body may reach stable media; it cannot advance the append frontier
or publish a second root. The [Rocq model](../../../proofs/local-root/MountedSelectorContinuation.v)
covers these control states, not FUSE or system-call semantics.

The first mounted build did not reach the pending boundary and the second
write returned `EIO` without reaching media. Reusing the exact selector
handoff after the ordinary dependency barrier, not just the shared-prefix
prepare, gave the mounted path a pending result. The test stopped the
shared provider before a selector copy and checked `/dev/fuse` ingress,
the second file's exact raw body bytes, and completion of its media barrier
and readback. The second file had no WRITE reply or new receipt during the
hold. Another Pool wrote and synced through the same provider.

| Arm | Observed outcome |
| --- | --- |
| Release | Both files synced and reopened exactly after releasing the held copy. |
| Cut before copy 1 | The second body was stable but unpublished. Import refused during provider custody; fresh open recovered the predecessor. |
| Cut before copy 2 | Import refused during provider custody. Fresh open recovered the exact successor; the second file was still empty. |
| Lose copy 1 while writing copy 2 | The first sync and its retry returned `EIO`. The surviving copy recovered the exact successor. The second writer was idle for this arm. |
| Same build, continuation disabled | The second WRITE stayed in the kernel; there was no member write or reply. The peer still synced. |
| Body-hold control | On the same build, a disjoint file still synced while the first file's body write was held. |

Scope: private opt-in, local full `fsync`, ordinary write-through FUSE,
one healthy file-backed raw member, and a disjoint eligible first chunk.
This does not qualify `fdatasync`, kernel writeback, arbitrary concurrent
namespace or metadata operations, general writable reopen/refill, or
power-cut behavior. A temporary refusal for an incompatible mutation is
not a general scheduling policy. No performance rerun: the matched
OpenZFS gate remains open. Keep the runtime private until those gates and
release integration are addressed.

| Artifact | Revision or SHA-256 |
| --- | --- |
| Runtime and fixture source | `b39cb8c552c391ca4d33d3a60ceb9674e4344b01` |
| CLI | `c3bddbfabea43fed62d1e87c06547f4092f08170c1112a2b363d3b843eb3fe57` |
| Provider | `66d4d8b7bc0367819385a80e8d4b02d3ecd54c5f84d4419746ff4c71e24d2e77` |
| Release | `fb8a1ec353df5dc107f0a825b936f19f080c6df23f5463d5cc5d0b6a4dde771c` |
| Copy 1 cut | `d890076d5b5d71f7729cc89ed08371fb1c9e9d9f6f35780a5b00e5feb3d2ec73` |
| Copy 2 cut | `9219cf5f122d6d18c49f65269b9df5a9052631e4bbbba6bd8c46ec6ba4e456c5` |
| Lost copy | `1cae83e5bd8e617426925d279f3de9ca1fe4ae2df067feef7887d852c61ede9f` |
| Disabled continuation | `a14ba4aa99fd8efd21d160ef3251c471c241d763307b98271f6237fc8c760206` |
| Body-hold control | `bb406c7ac3bcc91353b921a9c562d173a48f2758523b7d3e1dab6157bfdd868e` |

## Queued mounted barriers

A woken full `fsync` now revalidates its handle and takes the ordinary
owner exclusion before starting the same selector continuation as a fresh
request. The existing per-Pool queued-reply credit stays with the reply
through the new continuation. It does not get released when the first wait
ends. The session registers the new readiness descriptor in that dispatch
turn. An interruption can retire an admission waiter, not a submitted root.
The [Rocq model](../../../proofs/local-root/QueuedMountedSelector.v) checks
these state transitions; it does not model kernel ingress, storage, or time.

The discriminating Linux arm buffered a 60-byte file, held a different
file's detached receipt, and queued the dirty file's real FUSE `fsync`.
With the receipt released, the queued `fsync` prepared and posted its
root. With its first selector copy held, a third `fsync` reached the owner,
parked and was interrupted. The dirty file's reply did not complete and
neither selector copy changed until release. Both copies then chose the
same single successor. The earlier runtime ran the same woken `fsync`
synchronously: the third request reached the kernel wait but not FUSE
userspace until release. Both arms killed the owner after acknowledged
synchronization and recovered both files exactly, without an export flush.

A separate two-selector arm checked that a clean disjoint queued `fsync`
resumed after the first selector, a second dirty file selected only after
its own hold was released, and the peer Pool kept syncing. Killing the
provider before the first copy in the loss arm returned `EIO` for the
queued `fsync`, left both copies unchanged, and reopened both unsynced
files empty. The first-copy owner-cut control still refused takeover
while the provider held the import description. Attempting to queue
`fsync` on the inode of the still-outstanding WRITE did not reach FUSE;
Linux serialized that pair before userspace. This is disjoint-inode
progress, not a claim about arbitrary same-inode requests.

| Artifact | Revision or SHA-256 |
| --- | --- |
| Candidate runtime source | `c41d1c1ed46f3f36a1f57f3c9f828e3e0ed13417` |
| Candidate CLI | `e96a2909154e6f3f85de052db69fff3d116b1d5d34c2644c0c0f8ceb1055f765` |
| Candidate provider | `11ea90db734929971edfb3a1820fc073f3692054978da70742905977320b5e9f` |
| Earlier runtime | `b39cb8c552c391ca4d33d3a60ceb9674e4344b01` |
| Dirty resumed-arm fixture | `eccd0fab6cde652090c37b787965adbb8c458889` |
| Two-selector and loss fixture | `aac7ba8602cf033a436a85a889e034745b06e89f` |
| Dirty resumed arm | `67baa2d7b078ca703b6d413cdea297a002b6ab9f11b74b6d477673724642c26a` |
| Dirty synchronous-resume control | `c995a465004809e5ec11a6d73c7b0b4d49101d83e867a62a6a8adf44ae273548` |
| Two-selector arm | `5ce44e04a67222aab023ff2ef117c1b2c2bfbdf9364b7f12475c7cb82c138bda` |
| Queued provider-loss arm | `adf9924df33a56308f0eff842665e358024f1032cf91f736889d51f7204faedc` |

The runtime is still an opt-in cumulative prototype; no matched OpenZFS
rerun or release integration is asserted here. This full `fsync` test did
not cover kernel writeback or general mutation scheduling.


## Queued data-only sync

The opt-in prototype now resumes a queued `fdatasync` through the same
selector continuation as a full `fsync`. It keeps the original data-only
validation, final Store sync, and reply credit. The Pool still publishes
one root at a time. Kernel writeback and block-volume projections use
their existing paths.

Two paired Linux runs compared the continuation with synchronous resume
in the same binary. A buffered file queued its `fdatasync` behind a
held detached WRITE on another inode. After that dependency drained,
the worker held the first selector write for the data sync. A third
request reached FUSE userspace and was interrupted with the continuation
enabled. With synchronous resume it stayed in the kernel until release.
The dirty data sync advanced both selectors by one generation, and a
subsequent clean `fdatasync` did not advance either selector. The runner
killed the owner without export. Read-only reopen recovered both exact
bodies and the guard.

A separate run killed the worker before the first selector write. The
original `fdatasync` and its same-handle retry returned `EIO` even after
provider replacement. The selectors stayed unchanged. Read-only reopen
recovered both empty predecessors and the exact guard. The original full
`fsync` continuation also passed. Rocq checked the existing queue and
final-sync models again. These runs test dispatch and process-loss
recovery. They do not remove a durability barrier.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Private runtime and fixture | `30f89380db6705f6dc02870446863f27bb89978d` |
| Six mounted arms | `ae9d0407fa76368b27319ed22975fd6f700807179b993cc4292aff91296d5db6` |
| Binary and fixture manifest | `a1cb598c198d73a001f59ae398aaa73fb322354dd160b984d2d586f0fad95254` |
| Rocq compile and kernel check | `fccc406eb5e364dd2546ffcdd0da6db598c589c106ac2feeff3e0e8e52299a89` |


### Read exact bytes during selector sync

A preopened `O_DIRECT` read of a disjoint file returned 4 KiB of exact
bytes while the shared WRITE service held the second selector's
`fdatasync`. The runner observed the real FUSE READ and the tagged
payload on a worker of the separate host READ service. The original
dirty `fdatasync` remained pending. With the continuation disabled in
the same binary, the read stayed in the FUSE kernel until release.

The Linux test used the historical opt-in singleton carrier with
`noatime`. It released a held detached append, then stopped the actual
`fdatasync` after the second normal selector write. Both records already
showed the same successor bytes at the hold; that observation is not
proof of durability. The dirty sync advanced the selectors by one
generation and a later clean sync left them unchanged. An owner process
cut without export recovered exact contents and names in both arms.

The historical provider syncs each normal copy separately. The
[current prepared writer](ORDERED-FIRST-SYNC.md#hold-selector-sync-on-the-real-fuse-path)
uses a witness and a single sync after both normal writes. Preserve its
checks and ordering when carrying the handoff forward. This test proves
same-mount progress on the historical carrier; it neither qualifies the
current writer nor reopens the failed performance gate. It did not
measure cross-Pool capacity or power-loss recovery.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Historical runtime | `2478c3f9559fc34fabb45c7a4b3eabb5ac803873` |
| Mounted test and syscall hold | `d1daea410ff3ebd12ec0c2f0c43c99fd47745943` |
| Linux CLI | `14529fbca335148254e187a67e17bea045b244d695e72e30c8c67fe20681844b` |
| Linux host I/O provider | `a1cec510b01b841825d7b4a5317dc15bd6fdc2b8feb6e51ff7fa10a213adb32d` |
| Paired test log | `d17687b38aa3a1594bc811a8b9a3f7f8111e3a887acabbe59b01c15c5d5bc7c1` |

### Delegate the current prepared selector

A private Linux singleton mount delegated the current selector's two
normal writes, one `fdatasync`, and three readbacks to a separate host
WRITE process. The worker received the open member and import claim.
The Pool owner joined the result before installing the verified choice.
The FUSE callback still waited, so this does not demonstrate same-mount
progress on the current writer.

The fixture used four files on a disposable loop-backed member. It held
only the named host worker, either before the first normal write or after
both normal writes and before the barrier. Both loss runs returned `EIO`
on the original `fsync()` and on retry through the same file descriptor.
The retry left the selector bytes unchanged.

| Arm | Read-only reopen |
| --- | --- |
| Release after both normal writes | All four files held the exact new bytes after successful sync and export. |
| Kill the worker before the first normal write | Both normal choices stayed at the predecessor. Cold reopen found all four names with their original empty contents. |
| Kill the worker after both normal writes, before sync | Both new normal copies were visible. Cold reopen after an owner process cut found all four new bodies byte-exact. |

A process cut does not discard the device cache. The last row verifies
selection and replay with the observed records, not device durability
before acknowledgement. The trial does not qualify shared-lane capacity
across Pool processes, the READ path, or matched OpenZFS performance.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Experimental runtime | `732b9846139533fd0819a421fe721597e7360627` |
| Mounted fixture | `1d58bef49c09cf88682ab3965a368af023e34221` |
| Linux CLI | `c41dc1910e1292663981ac06d10c124db85bbadfcb4ea9b5347ef242cd7b14fa` |
| Linux WRITE service | `d972ac443d8a7daf53e6f72763c5fdf96f8b5d49e213ba727c053b353634dbfe` |
| Release log | `b71ae0a8be93c963a3cc70f1d4e8f7ca2da9958890c559958b802d3295e200df` |
| Before normal writes log | `55e3578488bb26cf8926250ff427f0028cda8f231b9ace2696dd356011c27a6d` |
| Before barrier log | `a207939187bb2a29c0f669da3f008709a0c1e29bcd3fad64b5a4e737664f0365` |
| Rocq compile and kernel check | `f0532d0e8a885018e887fe9f2fc1415078fabe8f12825919a931ee3c625a3996` |

#### Pollable selector and owner loss

The next runtime split selector submission from collection. While the
status socket is pending, the Store retains the staged index row and
append frontier and refuses another mutation. A missing result fences
the Pool until reopen. The mounted caller still joins and does not yet
return to FUSE receive while waiting.

The release and both worker-loss cases above passed again. A fourth case
killed the Pool owner while the WRITE worker held both newly written
normal copies before `fdatasync`. The kernel refused the original
`fsync()` after the owner died. A new import failed while the worker held
the exact import claim. Releasing the worker made the claim available
while the service was still alive. The replacement read-only mount found
all four bodies byte-exact. This checks import exclusion and process-cut
recovery; it does not simulate power loss.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Pollable experimental runtime | `e17f174254ab01f485f7962dc6ac5575dc5af5ec` |
| Four-case fixture | `c2a4fca1b8a078507a635b3cb104adaf6b5dc748` |
| Linux CLI | `838017dea39430218fbc2e08e44054e6cb5166ba4c8f1533bf4ede1aab625e1b` |
| Linux WRITE service | `c39f83707bbd44f98ec7d27a952fa8c2dbff415386dd30726cf0f64172377b97` |
| Release log | `fde1ddb1acd3d8d3008bfbb946c9deb952e475cc1111cf8de1bf38b2baddf2f3` |
| Early worker loss log | `c70260a969e47dd5ec095f12a00ac017a0f7f557904ee44c66215f7734f1fd08` |
| Late worker loss log | `dc2040f2ee7ee8ac64a823f93f62293b92303eca67c9e7c54a0693dc02613723` |
| Owner loss log | `5a2f02c10dc8c76e50a631878bea6fa843e7fc4f0995a12737f38a6b3b2bc788` |
| Rocq compile and kernel check | `87696c04fea9fc5d85183a5c6b8c26d7ef7026cd2285f9c336d37ad7c4114cd2` |

#### The Pool owns the final barrier check

The Pool can now return with a quiet singleton checkpoint in flight. It
retains the exact receipt and birth without borrowing the caller's
callback. After the worker completes, the Pool verifies the receipt,
final barrier coverage, and the receipt-generation high-water mark.
Requests that need a broader barrier stay on the inline path.

A file-backed Linux test held the service before it took the selector
request. Collection reported pending, mutation was refused, and the
predecessor receipt remained selected. After release, the owner accepted
the exact successor without a full Store sync. In a separate case, an
injected uncovered Store obligation caused the Pool to refuse a successful
worker result and require reopen. Abandoning a completed result left the
live selection at the predecessor; a cold owner recovered the sealed
successor. Six existing checkpoint tests and all four mounted process-cut
cases passed on the experimental revision. The FUSE caller still joins.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Experimental runtime and Pool test | `54ce5d5835b59a989f6780bdcc861e78fa7114ce` |
| Linux CLI | `a6bb33fe2c5e3ada67e40630c18a28928545909ba38d783a87f11466992b1c30` |
| Linux WRITE service | `7af8a9441963bcbde955373c477efd5a8b791ac2bb6905ee65daf04d995b19bf` |
| Pool tests | `0e94bfb9d870e5293da650830827c7cbf5e01ded5570dcc9277619036ea9bfe8` |
| Mounted release | `6263ba31e2eceab24e15ab06c01c98d5f846b80e900389496b817ceb8ca92526` |
| Mounted early worker loss | `ddd27e0a0585b473fac43637260d250e15672de5d18f0808ca7c30c54fa961e5` |
| Mounted late worker loss | `fdb593ebcb126652c938d42e575346d1211d384be63a51de210276554ab0b2fc` |
| Mounted owner loss | `eb2b90e79b5a8a27c627dd649cfe44b757af2b8bd9b1efa68a32ae49645a70f0` |
| Rocq compile and kernel check | `99a6704258822ca71cbc86001bd22c279bfa19b98dd2513510b2a59528c8e97f` |

#### PoolRuntime retains the selected root

The runtime keeps its predecessor catalog, semantic root, and publication
generation visible while an ordinary singleton checkpoint is pending.
It holds the exact successor until the Pool verifies its receipt and
barrier. It then runs the existing runtime publication tail before it
installs the successor. Competing publication and new payload claims
cannot grow into the pending attempt.

A file-backed Linux test used the real selector socket and worker. Pending
collection kept the predecessor bytes readable. Success advanced the
runtime once. An injected error after Pool completion and abandonment of
a successful worker result both left the live runtime at the predecessor
and required reopen. Reopen found the exact successor and dependency.
All four mounted cases passed again through the synchronous FUSE caller.
The ordinary receiver does not yet dispatch past this wait.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Experimental runtime | `0f787830d86731d8c2f8305d2b41b03cfdb0fd4e` |
| Linux CLI | `65a880a3e869d3eb074217e6960d874551c03fe22f421f1621431a1d954c18d7` |
| Linux WRITE service | `42a503eea3a3c71777538411a90acb2d1370520c6484bcb6ba71932b8684ad71` |
| Runtime suite and opt-in owner test | `d1ca14add3daa0d4519d92930df6a230dde93a6186ae2d236cac8530a52ced6e` |
| Mounted release | `336493a2c1a216c6f2a10576a5b71bfb67911aff32a6198b99e3d1b29f70f46a` |
| Mounted early worker loss | `2801d0092eb0e79227e7ce0df2a8b9ac83bdefe446367127a7f11389b6d7016a` |
| Mounted late worker loss | `64d06629a2443843cdc20a208d29f04d6c0aac6b8cb9b230ae55c148ab121851` |
| Mounted owner loss | `63d9bdc31a5d36a504295b31f65ecf19fbb2a1b60289ccfb21807d2dad3729b4` |
| Rocq compile and kernel check | `68842fc80f589bb583cf4916a7401c359d1e235988e35f686ccf4605c8211ae0` |

#### The mounted owner retains the filesystem commit

The mounted owner now keeps the commit attempt, replay undo, previous
accounting, and bounded reclaim-queue candidate while the selector is
pending. Collection checks that the live queue still matches the
predecessor. Only verified runtime publication lets the owner install
the queue and complete the filesystem commit. The carrier still owes
its final barrier before it replies.

A file-backed Linux test used the real selector socket and worker. While
held, the original root, queue, and durable commit group stayed in place.
The successful case installed the candidate once. Changing the live
queue before collection fenced the owner without overwriting the change.
Abandoning the result also fenced the owner. Cold reopen found the exact
new file and selected queue after each completed worker operation. Two
existing replay and publication-failure checks passed. All four mounted
release and process-loss cases passed through the synchronous caller.
None of these cases establishes independent FUSE read progress.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Experimental runtime | `a41f7f06790756cd69fe9d578e2cc2b144b5dbab` |
| Filesystem custody test | `eeb02e4f34e9174bac077bbf3cb427077edff0e3` |
| Linux CLI | `79656fc899149f60253a415e90c01aa15b448b5a50bbc97d7840891a9df552ea` |
| Linux WRITE service | `d721a513795ec05601178494f25d6fa40bcb66f68d26a78a826fb5e8f7d99881` |
| Filesystem tests | `2e2c2d60c36092b650804d82ba67a3ca03f90d4c9195eaeed79c8d109b1a699c` |
| Mounted release | `d11fb37c876a934e71964baef4019e510f32eb1dd6b7217995d41c47a90a9c39` |
| Mounted early worker loss | `83572c46d1993ff008bae66f6f26f16f1912f0eac2afc17d0826051aa12a5462` |
| Mounted late worker loss | `274379a81319573d23b23217f38f9609b7e080acdee36fe99d24eacaa731c21a` |
| Mounted owner loss | `a2521f80a5b1f94326fe46473f2ee6e1e32a4ac1be27d3e8e3c2fff8958dcc87` |
| Rocq compile and kernel check | `7c97b18da34e49eb514d1cad5901f51c328894ece2ffd401a7bec2d34c3040ac` |

#### The native receiver parks a file-sync reply

On the opt-in raw singleton carrier, the native receiver retains the
original `fsync()` or `fdatasync()` reply while the WRITE worker runs.
Neither the Pool owner nor the engine lock spans the poll. The receiver
collects the original result on socket readiness or at its deadline.
Success still requires the filesystem commit, final file barrier, and
adapter dirty-state settlement. The receiver defers close bookkeeping in
a bounded queue. Unqualified foreground requests return `EBUSY`.

On disposable Linux, a separate `statfs()` received `EBUSY` on the same
mount before the WRITE worker was released. With parking disabled in the
same binary, that request did not return during the hold. Release and
`fdatasync()` completed and recovered exact bytes. Both worker-loss cuts
and owner loss retained the expected root and import-authority behavior.
The deadline returned an error without another kernel request or worker
exit. A real FUSE interrupt returned `EINTR` before release, and retrying
the same descriptor returned `EIO`. The failure cases verified cold
recovery. This tests receiver progress; it does not qualify a data read,
cross-Pool capacity, or matched OpenZFS performance.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Experimental runtime | `5801a096cf72903fa0e97b306d9d23b600f2f199` |
| Mounted fixture | `c00b0d6b3f092e34302403875569ae0025aa5c90` |
| Linux CLI | `5a0ee4f74e4032aa93e599626f4650d9ff21314df09ef4d54695848d0d79a8fa` |
| Linux WRITE service | `92f264ffe891196c6c1fd94b8acb9e187486b39ddd2c0092cd0f33b39640d892` |
| Same-binary synchronous control | `46250d9646f295cda770bb9f115bc4ff7060a7d617360e62c6b6319aaf32139a` |
| Parked `fsync()` | `d1e4eaf482d06e3bb4039845a824df6143d1adc743c6e4cf3050bac0511adb5b` |
| Parked `fdatasync()` | `88c098f85520772caa1bda569af2872d08039c93bb2b54af7e2218bcad39b2c2` |
| Early worker loss | `7db9831022a8396a39125b46080ee08e8d895f1f5ae954364faf2586499a61ae` |
| Late worker loss | `51ddef000cc1829b4150b3ec6405764a960374992af4531cfa8e60b307360012` |
| Owner loss | `0d78358d135b9bfb0b2db9c1e5c02753a0200e834ce6444e390c3bf2eed8466a` |
| Deadline | `beb2b2c75c3d8b0560bc4e02382f9119fbbbee5e4a6d4970359d2507c525c457` |
| Kernel interrupt | `cb7afd9c3beb747215ce83b7129f80088bbba1854e51b8258ab89b7950b5d521` |
| Rocq compile and kernel check | `6695e20479979a73446b2bb74461292f076eb2f242f31e8607cb1851b9a86d98` |

#### A clean direct read completes before selector release

A real `O_DIRECT` read returned the exact 4 KiB page from a disjoint,
committed file while `fsync()` waited on the same mount. The WRITE worker
had written both normal selector copies and had not started the final
barrier. The separate host READ process issued four member `pread64`
calls: one manifest frame and its receipt, then one payload frame and
its receipt. The Pool owner checked both pairs before replying. With
parking disabled in the same binary, the read did not return and the
READ worker recorded no member I/O during the hold.

The READ worker received a read-only member descriptor and the existing
import claim. The owner retained the exact open handle and physical pin.
Corrupting the returned payload frame or killing the READ worker during
that frame produced `EIO` without returning bytes or acknowledging the
original write. Both cases then released the WRITE worker and recovered
the exact files on cold reopen. The two WRITE worker cuts, owner loss,
selector deadline and kernel interrupt also passed on this build. Those
five regression arms did not arm a concurrent data read.

This path admits one aligned 4 KiB direct read from a clean, already open
file on an opt-in writable raw singleton. On this run it transferred
132,682 member bytes for the 4 KiB reply. There is no throughput win or
matched OpenZFS result here. Buffered reads, normal foreground routing,
and production admission remain open. The next section tests cross-Pool
capacity for this same path.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Experimental runtime | `12df982e997a27c3418886c9c40ceef6bc72dab6` |
| Mounted fixture | `e3480aeb58ecbe1dc924366c60db9b89f246d8e2` |
| Linux CLI | `cf8b8c3c8a6fd8e28ccd5d5de6c869657f0a151ebee1486bfc20908ab3626947` |
| Linux READ and WRITE binary | `c3ceaa2efa78c4ea8c3798646d03902f035ea91efc630b7386380d591c9e2317` |
| Paired direct read | `f8bddde6dde30505bfd4fa99cd3ea51c304fedf1128cb07db85e7212affadab1` |
| Same-binary synchronous control | `0abcdd6aa4ebbbb8852f47595c918d0eea4321dbb2253e7d6d7be8df8fa4c3cd` |
| Corrupt READ result | `47cc42a570692bd6405d6dfcf1a2871d346c69e004b17c09980631a7330db903` |
| READ worker loss | `ee8fb808e201d05ee6cdb390a3ebaecf3f39ab6e82d90fda3ae7273ad19ae222` |
| Rocq compile and kernel check | `5d19d4940500af699e1087049f1a2617cd2f884efec0c7871e7860af25389e1b` |

#### Two Pool owners share READ and WRITE capacity

Two independently imported raw singleton Pools used the same WRITE
process and, in the READ arms, the same separate READ process. Each Pool
had its own member, mount, owner process, and expected bytes. The paired
runs changed worker counts without changing either binary. The fixture
observed connected operation sockets in the Pool owners and recorded
actual member calls with the worker process and thread IDs.

| WRITE workers | READ workers | Result before releasing the held worker |
| ---: | ---: | --- |
| 1 | Off | Pool B connected to the WRITE service while A held both copies. B issued no normal selector writes until A was released. One thread then wrote both Pools' copies. |
| 2 | 1 | Both Pools reached the selector hold. While A held the only READ worker, B connected to the READ service but issued no member read. After release, one thread served both Pools and both reads returned exact bytes. |
| 2 | 2 | B returned its exact 4 KiB page through the second READ worker while A still held its READ worker. Both original `fsync()` calls were still pending. |

With two WRITE workers, B acknowledged `fsync()` after releasing only B's
worker. A remained held at its unchanged selector. In all three arms,
read-only remounts recovered each Pool's exact namespace and file bytes.
These are capacity and ordering checks for the opt-in selector and direct
page paths. They do not measure throughput, fair admission under load,
or crash recovery with both Pools active. Ordinary foreground routing and
matched OpenZFS qualification remain open.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Experimental fixture, with the same runtime and binaries as above | `fdaeedecc0c39009dd52df856221ad6d89608799` |
| One WRITE worker | `f3bb2cf310de5aeafe41db10a51745596f3c6427783da5b0473f413f6e9261d1` |
| Two WRITE, one READ | `10dd4b03f4fc09e584f93d64e1396a6816253666b72e744b7223d03f349c26d1` |
| Two WRITE, two READ | `de707901f446eb8501fb1b61aeb9f8a9208f74b71052d238b5e9687c3c30cef4` |

#### A direct read uses the host service without a pending write

On a writable singleton mount, an aligned 4 KiB `O_DIRECT` read from a
clean, already-open file returned the exact page through the host READ
service. No WRITE service was running and no `fsync()` was pending. The
worker issued four member reads for 132,682 bytes. With READ disabled in
the same binary, the page was exact and the host worker issued no member
reads.

| Cut | Observed result |
| --- | --- |
| READ deadline while the worker was held | The original FUSE read returned `EIO`. The mount refused a mutation until the worker finished. The next mutation succeeded without reopening. |
| Kernel interrupt while the worker was held | The original read returned `EINTR`. The mount again refused a mutation until the worker finished, then accepted it. |
| Pool owner killed while the worker was held | Replacement import failed while the worker retained the import claim. It succeeded after the worker released the claim. |

Each arm reopened with the expected namespace and file bytes. The nine
earlier mounted selector arms passed on the same runtime. The Rocq
model checks that ending the reply retains the pin, and that a fenced
owner cannot reuse member space after late worker status.

The opt-in path still gives a single read custody of the mount's
foreground admission until the worker ends. It does not solve general
mutation overlap, buffered reads, or read amplification. No matched
OpenZFS performance claim follows from these trials.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Experimental runtime | `ed171c217555c17efd6098f02650ed5d35c1467c` |
| Mounted fixture | `e19d13f5f14fc2aaaf1c5f0cd6d86b48e57444c4` |
| Linux CLI | `104530e9ff598c8d59da6e849df501e503efd3a4193413bd80128d8219dc1f2c` |
| Linux worker | `6c7958f5d6a5d93dfead48402e00d1ec5846fb19bb5dbf67c25ef7a4efde05c7` |
| Direct read, no WRITE service | `bf8b5da9fd5b35c3a18df7cf1d7138625d4f831f813a6c6ad5bcfd8df71e30fe` |
| READ-disabled control | `b533ce7ca59695e5ffcf33ed15ce18ea17fce61bdaebed86c71b9fe344eab1f5` |
| Deadline | `09ee184c29a14e0c9a6a5feb0cdcbbde2e50d320594c044b6876796b29c97686` |
| Kernel interrupt | `6d39109f682b78d8fcea69c7c55c9bed15527560097bfab52abe1e4694e02555` |
| Owner loss | `52f450859acc978233a03c96870d61d144f1557b856f92bb421bf44e8d9582a2` |
| Rocq compile and kernel check | `53a84fa91c301f9a3d5554ff0d8744a3dff1b23e389b1ca8e22d1559ac84e315` |

#### Separate manifest traffic from chunk verification

A bounded manifest cache cut the next 4 KiB direct read from four member
calls to two. The two saved calls accounted for only 849 bytes at the
default 128 KiB chunk size. The owner reused the manifest only while its
open view, manifest record and receipt still matched. It verified the full
data chunk and its receipt on both reads.

The fixture wrote and synced the same 256 KiB file on fresh disposable
Pools. It read an aligned page at 8 KiB and then a page in a different
chunk at 128 KiB. Both requests went through the host READ service.

| Content chunk | Manifest retention | First read, member bytes | Next read, member bytes |
| ---: | --- | ---: | ---: |
| 128 KiB | Off | 132,682 | 132,682 |
| 128 KiB | On | 132,682 | 131,833 |
| 32 KiB | On | 34,618 | 33,529 |
| 16 KiB | On | 18,554 | 17,145 |
| 4 KiB | On | 8,186 | 4,857 |

These are returned bytes from positioned member calls. They do not measure
physical device traffic, file-write cost or throughput. A miss made four
calls, and the next read made two with retention enabled. Smaller chunks
used the existing content-size setting and existing receipts; no format or
default changed.

After replacing the pathname and reopening it, the first read fetched the
successor manifest and returned the successor bytes. At 128 KiB, damage in
the requested chunk but outside the requested page returned `EIO` with the
manifest retained. At each smaller size, damage in one chunk left a disjoint
chunk readable, and a read of the damaged chunk failed. The fixture restored
the modified byte before checking the cold namespace and contents. READ
interrupt and deadline regression runs also recovered exact files.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Experimental runtime | `19eb77d4af3255d11671167bc0eedaaabe246821` |
| Mounted fixture | `9c5500c936abaee9c8e45781222e3d5f0ac7c135` |
| Linux CLI | `b716a061823e304348d89e6927d1fb26c84acf2249305ff61f20aadcbc96d727` |
| Linux worker | `8ca42474626023ad9b433c36d6f77f6a6e5361c7ec0e746eab69f835a48db7bc` |
| Retention disabled | `fdffe705d562e2188795b47567ed4fb9576af03aa7249041e98a1ba248aebb1f` |
| Retention enabled | `bd3823b7ad9887c13dc6ec58dba4a0748940db23d4c658ec66301edbb1bc7a65` |
| Replacement and damage | `9e7e5d96e1b2707d8eb7ba6c165a9b1798d3fd4399022ce8690673cad71f8500` |
| 32 KiB chunks | `52dc658171bc17fcd884236ffefa3372da5b526279fb0f28d9b39c2f315788f1` |
| 16 KiB chunks | `496e8699b45ac35eadec432cacec6a15e519c2df236209bc69c0914175909c07` |
| 4 KiB chunks | `fae18373bd3a46886559eacbbbecb1938df04a483be658b00ffc80044d09390d` |
| Rocq compile and kernel check | `c04113218e61621e6ae288bbc2211491308d8d99c572c277b4f50e50d1801713` |

#### Price smaller chunks through export

In four rotated rounds, TideFS with 4 KiB chunks halved typical repeat-read
latency relative to its 128 KiB control. It also wrote 47% more loop-member
bytes during replacement and took longer through export in all four pairs.
The 16 KiB arm wrote 15% more bytes than the 128 KiB arm; its replacement
wall time varied across rounds. Keep the existing default. OpenZFS with
128 KiB records had the lowest median initial write and replacement times.

Each arm used a fresh, preallocated 512 MiB loop member backed by the same
disposable ext4 disk. A single client wrote twelve 256 KiB files, called
`fsync()` on each file and the directory, and exported. After reopening
and checking every byte, it overwrote and synced the same files, exported,
and verified the successors on a read-only import. The timed read test used
a fresh writable import and one pre-opened file. It issued 64 shuffled 4 KiB
`O_DIRECT` reads, then repeated the same order four times. Every read was
compared byte for byte. TideFS used the same binary for all arms, with one
host READ worker and manifest retention for the read phase. No WRITE
service or tracing was enabled. The OpenZFS singleton used `ashift=12`,
`recordsize=128K`, `checksum=blake3`, `sync=standard`, and had atime,
compression, deduplication and encryption off.

| Arm | Initial write and export (s) | Replace and export (s) | Replace member writes (MiB) | Replace flushes | First read median / p95 (µs) | Repeat read median / p95 (µs) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| TideFS 128 KiB | 1.113 | 2.035 | 3.60 | 49 | 1,610 / 5,847 | 1,581 / 1,837 |
| TideFS 16 KiB | 1.299 | 1.659 | 4.14 | 56 | 843 / 1,034 | 880 / 2,181 |
| TideFS 4 KiB | 1.312 | 3.142 | 5.31 | 60 | 734 / 1,158 | 777 / 1,319 |
| OpenZFS 128 KiB | 0.442 | 1.022 | 4.83 | 22 | 740 / 4,976 | 735 / 2,604 |

Each cell is the median of four per-run results. All 16 runs passed exact
checks; the OpenZFS controls on this guest used tools `2.2.2-0ubuntu9.5`
and module `2.4.1-1ubuntu5.1`. The loop reported zero read-sector bytes for
TideFS during both read phases but reported reads for OpenZFS. The two paths
did not bypass the same caches. Use the read latencies as observations of
this setup, not as cold-device or throughput rankings. The write phase
includes export; the benchmark does not isolate reclaim, exercise scrub,
fill a Pool, or simulate a crash.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Mounted fixture | `4e5a21930cbaf52d1f69a4d539464c280ac9b80a` |
| Runtime (same as the byte-count trial) | `19eb77d4af3255d11671167bc0eedaaabe246821` |
| Four rotated rounds and exact checks | `f082a90cfdfbc655afe14df99714862907e31f54da59b4cc12051710e9693cb1` |

#### Verify a 4 KiB unit inside one selected 128 KiB body

The shared READ worker fetched one 4 KiB unit and the two ends of its
raw frame from one 128 KiB placement. The three positioned reads returned
4,320 bytes. The Pool read the selected mapping separately. This trial
met the body-byte target, but used one more member range than the
mapped-hit target of two. It did not use a warm mapping or a FUSE mount.

The writer sealed one ordinary dependency and verified its full readback
before preparing the small-unit mapping. The canonical Pool selector then
selected the mapping. The selected root tied the unit digests to their
ordinals and the exact member, record, and receipt locations. Before
selection, the reader still saw the predecessor. Preparation could not be
published after the parent changed or the same key gained a new placement.

The fixture checked exact bytes before and after a read-only reopen. It
verified a good unit while a sibling remained damaged. The damaged unit
and the whole-body reader both refused the corrupted body. Changing the
header, footer, or integrity trailer also caused refusal. Rewriting the
body with identical bytes under a new birth did not satisfy the old root.
The existing whole-body verification path and raw record format were
unchanged.

This is a disposable raw Pool trial. Its mapping is an experimental root
payload, and its fixture uses a private claim file rather than the live
import protocol. The trial does not qualify mounted routing, read cost
including lookup, power-loss recovery, or write, reclaim and scrub cost.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Experimental runtime | `7a1fca8a38acf5832a568650be5a894ae2e819eb` |
| Linux fixture | `e2b091b7be40c46e33d124e97f707c4e28f81cee` |
| Host READ binary | `877fe2f206881d485f90f9343459ac7a3dcec4a2f25ac805c284f5aecab4eaa9` |
| Selected-unit test binary | `b786332f3e969440b7d43a7c1910f8ee31ebfafcd77488210050171bc8438078` |
| Two Linux tests and worker trace checks | `bd194294d0053f65b28ce8ba0f0bd33ed3a4d0051451900a15c625a1594923a9` |
| Rocq compile and kernel check | `c04113218e61621e6ae288bbc2211491308d8d99c572c277b4f50e50d1801713` |

#### Separate cached unit hits from mapping misses

On a verified mapping hit, the shared READ worker fetched the exact
96-byte raw header and the 4 KiB unit. The owner did no other member
reads. This met the two-range, 6 KiB hit budget on the disposable raw
Pool. A miss added six owner reads: the three selector copies, the root
receipt, and two ranges for the mapping frame.

| State | Owner ranges / bytes | Worker ranges / bytes | Total ranges / bytes |
| --- | ---: | ---: | ---: |
| Verified mapping hit | 0 / 0 | 2 / 4,192 | 2 / 4,192 |
| Mapping miss | 6 / 2,565 | 2 / 4,192 | 8 / 6,757 |

The Pool retains one verified mapping in memory. Every read still pins
the live raw placement and compares the exact root, body and receipt
locations and births. A reopened owner starts without a mapping. Linux
checks covered same-key replacement, a new selected root, and relocation
that preserved record births. Moving the root forced revalidation. Moving
the body made the old mapping unusable, and the whole object was still
readable through the strict path. The experiment does not yet update the
mapping when the body moves.

The two-range read checks the requested unit and header. It can return good
bytes after damage to a sibling, the body footer or trailer, or an already
verified mapping on disk. A fresh lookup could not establish a mapping
from the damaged root. The full-envelope control refused footer and
trailer damage, as did the whole-body reader. Publication still verifies
the complete body. These are raw Pool checks, not mounted results or a
change to scrub. The mounted writer, replay, and read path must still
qualify the layout and its allocation and write costs.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Experimental runtime | `a163b0ba0262b1c0c32e8401d622fa75f3c2eb85` |
| Linux fixture | `358e29569fdecf63602683ffff59650842f62828` |
| Three Linux tests and owner/worker trace checks | `73e52c0164c6b820f2e6599dc12e412ca766e773e6b6893010343e52ee327b7e` |
| Rocq compile and kernel check | `6695e20479979a73446b2bb74461292f076eb2f242f31e8607cb1851b9a86d98` |

#### Verify warm pages on the mounted read lane

A 4 KiB direct read from a warm 128 KiB body used two shared READ worker
calls and 4,192 bytes on Linux FUSE. The manifest-only control used two
calls and 131,833 bytes for the same request. The page trial did not
change the allocation grain or the on-disk manifest format.

| Request | Manifest-only control | Manifest and page table |
| --- | ---: | ---: |
| First read, including the manifest | 4 ranges / 132,682 bytes | 4 ranges / 132,682 bytes |
| First read in another body | 2 ranges / 131,833 bytes | 2 ranges / 131,833 bytes |
| Next page in that same body | 2 ranges / 131,833 bytes | 2 ranges / 4,192 bytes |

Only after verifying a full plain chunk, its receipt, and its manifest row
can the reader retain a digest table for that chunk. Each admitted open
view retains at most one such table and charges it to the dataset read
budget. The table contains no file data. A hit matches the exact pinned
payload and receipt locations, the expected receipt generation, and the
requested ordinal. The worker reads the 96-byte header and the 4 KiB unit.
The owner verifies both against the table before returning data.

A hit returned the good page while a sibling remained damaged. Both the
hit and the control rejected damage to the requested bytes or raw header.
An in-place rewrite required a full verification of the new chunk. Both
arms recovered the exact successor on read-only reopen. A separate run
returned an exact two-range hit while a disjoint `fsync()` in the same
mount held the WRITE worker before its selector barrier. That `fsync()`
finished after release, and the cold reopen matched the expected contents.
The whole-object path still passed a separate interrupted READ control.

This path is opt-in. It covers aligned 4 KiB direct reads of full plain
chunks under the existing open-view restrictions. It does not improve the
first read or persist a page map. Buffered reads, crash and relocation
coverage for mounted page tables, and paired throughput remain open.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Experimental runtime | `cfce65070288fbca2d7f156d6daefc51038b5462` |
| Linux fixture | `c2f210105aee56e00a6a8df265165b779f1d2df1` |
| Mounted page-table trial | `21be40db0aeb1a972e88167224d0dd98be311f485e723e61fe0389f4579fab43` |
| Manifest-only control | `a33da47ad8c60d0606b1f81f54953ba5486b83b39a092b3c839c6a11c3a928af` |
| Warm READ during parked WRITE | `8292fbde2b6b6566e484c4b4e4ed643adf772c258f53a8a1b099962f874e77c5` |
| Rocq compile and kernel check | `59c23790f64fd4e8dbbd1c6a8801a48f582933679e259fd935894ed47cdd8a60` |

#### Price mounted page-table locality

The one-slot learned page table lowered the median for same-body bursts
in all six pairs. Alternating between two bodies made this arm slower in
four of six pairs. Keep the path opt-in. The byte savings on a hit do not
pay for hashing and replacing a table on each miss.

Each arm used a fresh singleton on a preallocated 512 MiB loop member.
The two TideFS arms ran the same binary at the default 128 KiB grain with
one shared READ worker. OpenZFS used the 128 KiB, BLAKE3, `ashift=12`,
`sync=standard` settings above. Each run wrote and replaced twelve 256 KiB
files, synced each file and the directory, and exported. Clean reopens
checked every byte. Fresh writable imports ran the timed direct reads.

Each profile used a separate pre-opened file and one priming 4 KiB read.
The subsequent 512 aligned reads touched the same pages in both profiles.
Bursts grouped 32 shuffled pages from each body. Alternation switched
bodies on each read. Six rounds rotated the arm order and alternated the
profile order. All 18 runs checked exact contents, with no I/O tracing.

| Arm | Burst median / p95 (µs) | Alternating median / p95 (µs) | Initial sync and export (s) | Replacement sync and export (s) |
| --- | ---: | ---: | ---: | ---: |
| TideFS manifest only | 1,296 / 2,436 | 1,398 / 3,293 | 1.269 | 1.928 |
| TideFS learned page table | 1,086 / 1,967 | 1,696 / 5,086 | 2.124 | 1.954 |
| OpenZFS | 716 / 4,570 | 726 / 2,747 | 0.564 | 0.932 |

Each cell is the median of six per-run statistics. For manifest-only and
page-table TideFS, median owner CPU time was 0.510 and 0.425 seconds for
bursts and 0.555 and 0.655 seconds for alternation. These process totals
include kernel time; they do not isolate hashing or capture OpenZFS kernel
worker CPU. Replacement member writes and flush counts were similar
between the TideFS arms. The initial write timings varied even though the
read option did not change the write path. The guest also recorded variable
CPU steal. The loop saw zero read-sector bytes for either TideFS arm and
64 MiB per OpenZFS stream. These timings compare mounted paths with the
same API and durability contract, not equal device-cache states.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Runtime shared by both TideFS arms | `cfce65070288fbca2d7f156d6daefc51038b5462` |
| Mounted fixture | `8bbfb20c8f71c9aac19e57142ce4e6c04dba61f7` |
| Six rotated rounds and exact checks | `91e3c42da131a6b6e625d3c2b5983f2c961989a45bf9fd9c7a60110304676b66` |

#### Delay page-table construction until verified reuse

Delay learning until two consecutive full reads verify the same chunk and
receipt under the same open view. A single visit to another chunk leaves
an existing table intact. The policy remembers one verified placement
in addition to one budgeted table. Neither hint changes the hit checks.
With no table, a two- or three-chunk alternating stream continues to use
whole-body verification without creating a page table.

Four rotated rounds repeated the workload in the previous comparison,
with all three TideFS arms on the same binary and a matched OpenZFS arm.
All 16 runs passed exact read and clean-reopen checks. Delayed learning
beat manifest-only on the burst median in each pair, but lost to
immediate learning in each pair. On alternation, it beat immediate
learning in three of four pairs. Against manifest-only its aggregate
alternating median was about 4% higher. Keep both policies opt-in.

| Arm | Burst median / p95 (µs) | Alternating median / p95 (µs) | Initial sync and export (s) | Replacement sync and export (s) |
| --- | ---: | ---: | ---: | ---: |
| TideFS manifest only | 1,322 / 1,845 | 1,225 / 1,821 | 1.004 | 1.560 |
| TideFS immediate learning | 751 / 1,045 | 1,658 / 2,078 | 1.371 | 1.861 |
| TideFS learning after reuse | 963 / 1,736 | 1,274 / 1,656 | 1.582 | 1.723 |
| OpenZFS | 691 / 945 | 668 / 860 | 0.568 | 0.724 |

Each cell is the median of four per-run results. Median TideFS owner
CPU time for the alternating stream was 0.490, 0.565, and 0.375 seconds,
respectively. This includes system time and does not isolate hashing.
All TideFS arms used the same write path; replacement member writes were
within 2 KiB at the median, and each arm had a median of 49 flushes. Treat
write-time differences between those arms as variation, not an effect of
the read policy. As above, the loop did not see equivalent device-cache
traffic for TideFS and OpenZFS reads.

A traced warm read used the 96-byte header and the 4 KiB page. Holding that
operation after the member read kept the physical pin until the worker
finished, even after the caller received `EIO` on timeout or `EINTR` on
interrupt. Mutation was refused until the worker drained. Killing the
owner during the held operation left the delegated import claim in the
worker and blocked takeover until release. Each fault run reopened with
the exact expected namespace and bytes. These tests do not establish
buffered-path coverage, mounted relocation, or power-loss recovery.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Experimental runtime | `a405782f2be76c6b5fa810536d1c16c6d4817fc1` |
| Mounted admission and fault fixture | `d1074b36a4a3823da24898d8c3c21291ced250be` |
| Paired benchmark fixture | `fb6423d57bf06d5af2baf638bec01d8dbf128565` |
| Four rotated rounds and exact checks | `b57ecb253e9b682074a5496b3d05b28d7fc17d4deacefb533b2183348f82ce23` |
| Verified reuse and damage checks | `4da4aa9a5e6cedf584a2ab5f1785a782bf127cce64162ea545422cdd62be7fc9` |
| Warm timeout | `2e6a0f5f61b3c6116d41984aeb917fa476f54e5c6724e011dcb32a1d3bedde2d` |
| Warm interrupt | `bab5dfbc91a41c9df3add5a1c57c27c7452d25f589202258fdd7e8f9ba6886a7` |
| Warm owner loss | `f5cefd63490b3f6d240f4fd97b605729541af66bae7a228125cc684fd9633fb5` |
| Rocq compile and kernel check | `5d19d4940500af699e1087049f1a2617cd2f884efec0c7871e7860af25389e1b` |

#### Separate buffered FUSE misses from kernel cache hits

A real buffered FUSE miss can use the host READ service while the shared
WRITE worker holds a disjoint `fsync()` before its device barrier. The
opt-in trial accepts one aligned, full 4 KiB page through a live read-only
handle on a writable raw singleton, with `noatime` and kernel writeback
cache disabled. While the owner handles `OPEN`, it can verify and retain
up to 32 KiB of manifest bytes for a clean dense file. The receiver posts
only against that current, budgeted manifest and the pinned open view.
It does not acquire the Pool owner lock to build a view during the stall.
Sparse files, short replies, and other ineligible requests stay on the
ordinary path when no native boundary is parked.

The mounted trial read the same kernel-resident page during the hold
with and without buffered routing. Both returned exact bytes without a
READ worker call. A new buffered page in the learned chunk used two
worker ranges (96-byte header and 4 KiB page) and returned exact bytes
before the disjoint `fsync()` finished. Without the opt-in, the same
miss returned `EIO` to `pread()` with no worker call. The direct-I/O
control still used the same two ranges. A hole and a 71-byte tail read
returned exact bytes through the ordinary path. All three arms reopened
with the exact expected namespace and file bytes.

Three rotated timing rounds compared two same-binary TideFS arms and
OpenZFS with the buffered API, using `POSIX_FADV_RANDOM` and requesting
`POSIX_FADV_DONTNEED` for each target page before the timed `preadv()`.
Each case used 12 files of 256 KiB and checked exact reads and reopen.
The timings exclude the discard syscall, which was measured separately.

| Arm | Burst median / p95 (µs) | Alternating median / p95 (µs) | Burst / alternating open (µs) |
| --- | ---: | ---: | ---: |
| TideFS ordinary buffered | 344 / 2,362 | 345 / 1,434 | 734 / 735 |
| TideFS shared READ, immediate learning | 739 / 1,013 | 1,875 / 2,102 | 957 / 814 |
| OpenZFS buffered | 13 / 25 | 13 / 28 | 566 / 157 |

Each cell is the median of three per-run values. The trial lost on
burst median in two of three pairs and on alternating median in two of
three, although the burst p95 improved. The discard request did not
prove eviction from every cache or a FUSE request for every sample.
TideFS reported zero additional loop-sector bytes during timed reads;
OpenZFS reported 128 KiB per stream. The comparison matches the mounted
API and write/reopen contract, not cache state or physical I/O. Use the
held-write trace as proof of the specific route, not the timings. Keep
the runtime off `master`. Future routing must preserve that progress
without forcing the shared hop on faster local fills.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Experimental runtime and admission model | `7c6b27e4b543a04d3068622e7e3b00acbfbb5ccd` |
| Mounted fixture | `71287dad9b9d0e2f856306954060711d9360bc5b` |
| Timing fixture | `ca29d733e18ff09dac2fe9b0918d45bc52f2a10c` |
| Three rotated rounds and exact checks | `9b04097ad6503724e2a284b090b2e7a64b6581808c9f84cdc79c744113d94b2d` |
| Buffered READ during the hold | `98ba20218392387a4615e34dbd9138141dff0f9ad02a0eb4626cddfeae73e63b` |
| Buffered control | `ce06099e1432522cd3cc4dc493efeb4e7fd49b47667b6d00f17fc92fd13bec82` |
| Direct-I/O control | `b4e0af3a7770155bcf44599444a4027bebb75998ee7d852ccc9cb5a0de06db9d` |
| Rocq compile and kernel check | `b36f3ee7b0d653aec94c680bb8ed02afe2ec998c70d1489545bac5473ca1f102` |

#### Test a fixed mapping through raw selection and relocation

The raw singleton fixture copied only the changed 128 KiB body, its leaf,
and its parent before publishing the replacement root. Each mapping page
has 32 fixed slots. The successor reused the unchanged sibling leaf and
its 71-byte tail. After reopen, the fixture checked the changed data, the
unchanged neighbor, absent leaf and row slots, and EOF. It rejected a
valid leaf at the wrong logical base. Flipping a byte in the selected
leaf failed that path without affecting its sibling. Retiring a separate,
unreachable object did not affect the selected tail.

| Path after selecting the root | Objects visited | Positioned ranges, bound | Framed bytes, bound |
| --- | ---: | ---: | ---: |
| Replaced 128 KiB chunk | 3 | 9 | 140,135 |
| Reused 71-byte tail | 3 | 8 | 9,134 |

These counts come from the exact records and the raw single-attempt read
planner. They include object receipts and exclude Pool open, the canonical
root read, and selector recovery. A point lookup touched two mapping pages,
but the data check still consumed a complete chunk. This is a raw test
fixture, not a mounted format, timing result, or OpenZFS comparison.

The fixture killed the writer with the new witness and zero, one, or two
new normal selector copies visible. The read-only reopen chose the exact
predecessor with zero and the exact successor with one or two. The latter
cuts did not wait for the final selector barrier. These were process cuts
with the device cache intact, not power-loss tests.

A raw checkpoint then moved the selected leaf without changing its raw
sequence or the selected file root. Reopen rejected the old offset and
still read the sibling. The current relocation path does not update file
references, so this representation cannot serve as a mounted format.
Before testing a mounted writer, give placement one authority: use a
relocation-stable identity resolved through the Pool's selected inventory,
or update every selectable parent and retained root atomically with the
move. The first alternative must still reject a changed birth, receipt,
or payload and must bound lookup and replay work.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Raw fixture, selector cut shim, and scoped model | `3a43dce4ca05d3c9186ee3bbf866a28da2fe5c9d` |
| Linux reopen, corruption, and relocation log | `85adcfa92fcc592388ae6f575c3dff3dc4b079dd4d80b4dcc3de22c0ff1b15c2` |
| Rocq compile and kernel check | `f0532d0e8a885018e887fe9f2fc1415078fabe8f12825919a931ee3c625a3996` |

#### Resolve stable mapping references through the selected inventory

A file reference can name two immutable record sequences instead of a
physical offset. The raw fixture binds the object key, payload and receipt
sequences, receipt generation, digest, and length. It resolves the pair
through the selected Pool inventory and holds one raw generation pin for
the path. The file map still owns the range and expected bytes. The Pool
inventory alone supplies the current addresses.

The fixture used the real checkpoint path to relocate the leaf and then
its receipt independently. The same file root returned the exact changed
chunk and the unchanged sibling tail after each move. The positioned
read bounds stayed at nine ranges and 140,135 bytes for the full chunk,
and eight ranges and 9,134 bytes for the tail. These are planner bounds
excluding Pool open, the canonical root read, and selector recovery.

A held raw pin refused relocation. After it drained and relocation
completed, the old source could not pin again. Restoring the previous
inventory selector left the staged copy unselected. With one damaged
selector, reopen used the authenticated mate; with both damaged, import
refused. These selector cases used deliberate media edits. The separate
canonical root process cuts again recovered the exact predecessor with
zero new normal copies and the exact successor with one or two.

A same-key rewrite of identical bytes changed both record sequences
and the receipt generation. The old file reference refused it. Separate
checks refused an incorrect digest, a stale receipt generation, and
corruption at the relocated address. The proof models identity matching
against an already selected inventory entry. It does not derive selector
recovery or model kernel cache behavior.

Keep this test-only. It does not price rebuilding the Pool inventory,
prove bounded replay on a large file, or exercise mounted publication,
reservations, or power loss. Next, bind one real filesystem range update
to the same selected root and allocation authority before measuring
mounted performance.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Stable-reference fixture and scoped model | `db08d56a7fcf21f93b5d76cfb08cb8c4d84e8112` |
| Linux relocation, reopen, and process-cut log | `5acbc94b04aee6c91dfdf51de0d1f58ea5e8d924bf8f91bc71845fe1e7977e9f` |
| Rocq compile and kernel check | `99a6704258822ca71cbc86001bd22c279bfa19b98dd2513510b2a59528c8e97f` |

#### Overwrite one mounted range with a retained snapshot

This control exercises the current filesystem format. A Linux FUSE
`pwrite()` replaces 4 KiB inside the second 128 KiB chunk of a committed
256 KiB file. The owner prepares the content and the filesystem checkpoint,
including the dirty inode's extent map and accounting, before the Pool
selector can publish it. The fixture does not install a stable-reference
mapping or add another allocation authority.

| WRITE boundary | Exact live file after cold reopen | Retained snapshot |
| --- | --- | --- |
| Release and complete the original `fsync()` | Successor | Predecessor |
| Worker dies with only the witness written | Predecessor | Predecessor |
| Worker dies after both normal copies are visible, before the barrier | Successor | Predecessor |
| Owner dies while the worker holds both new copies before the barrier | Successor after worker release | Predecessor |

Every arm checked both neighboring pages, file size, and EOF. A disjoint
`O_DIRECT` read on the same mount completed while `fsync()` remained
parked. The READ worker fetched the 96-byte header and the 4 KiB page.
After owner death, a replacement import was refused until the WRITE
worker released its delegated claim. The first inspection after each
cut was read-only. A later writable import and export settled the Pool
label before the offline snapshot mount. These were process cuts with
the device cache intact, not power-loss tests.

In three rotated timing rounds, each arm overwrote one page in each of
12 existing 256 KiB files, called `fsync()` per file, synced the directory,
and exported. Each run checked the exact successor and the unchanged
snapshot. The two TideFS arms used the same binary. One enabled the
experimental shared WRITE selector. The OpenZFS arm used `ashift=12`,
128 KiB records, BLAKE3, and normal sync, with compression, deduplication,
and atime disabled. After timing, a read-only clone exposed the retained
OpenZFS snapshot in the private mount namespace.

| Arm | `pwrite` median (ms) | `fsync` median / p95 (ms) | Through export (s) | Loop writes before / through export (MiB) | Flushes before / through export |
| --- | ---: | ---: | ---: | ---: | ---: |
| TideFS inline | 0.77 | 32.26 / 141.45 | 0.935 | 1.99 / 2.00 | 38 / 42 |
| TideFS shared WRITE enabled | 0.75 | 28.95 / 123.45 | 0.676 | 1.99 / 2.00 | 38 / 42 |
| OpenZFS | 0.05 | 6.93 / 47.39 | 0.519 | 0.55 / 3.45 | 14 / 22 |

Cells use medians of per-run values. Each run has 12 sync samples, so
its p95 is its maximum. The shared arm had a lower sync median than
inline in all three pairs, but median member writes and flushes matched.
Guest scheduling varied, and the timing run did not trace how many
requests used the selector worker. The fault fixture proves the route
for its specific requests. The timing provides a baseline for changing
the file representation: compare foreground sync and through-export
costs separately, and do not infer less total work from faster replies.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Experimental runtime and prior mounted fixture | `71287dad9b9d0e2f856306954060711d9360bc5b` |
| Range recovery and timing fixtures | `c3f70282730103e43eaaef0be17c8f7ad7bf71fb` |
| Nine matched runs | `bc584c8dbc1c888d47f72c63b669de9878d320e1bef914de517d34741103a8f4` |
| Clean release | `418a409c06f82e19eefe858bca07641a70ac431a1d0105608fda09dcbe88731f` |
| Witness-only worker loss | `cf3556cb080875ec0791f9ab8f0fbacbf1eb6be673e8d015e04e4c4538d44834` |
| Worker loss with both normal copies visible | `e8edadc3fcc1bfee1d1bc8ddd5c95e557d097e446390efeb0a5a618ed22599eb` |
| Owner loss with delegated claim | `b45773f532154a65da788288f01bef32ae6c2b71d1f463ecb44eb6f85139914b` |

#### Price the stable mapping before replacing the flat claim

On the mounted overwrite path, the owner observed the live buffered claim
before sealing data. It used the same Pool append estimator to price a
hypothetical fixed path: one full 128 KiB replacement chunk, two padded
32-slot mapping pages, one small file root, and the same canonical root
term. The observer did not reserve space, emit a new layout, or change
admission. The comparison excludes additional filesystem checkpoint
objects, retries, and any conversion of an unwritten reservation.

| Dense file | Rows | Held flat claim | Current layout plus canonical term | Fixed-path quote | Quote minus hold |
| --- | ---: | ---: | ---: | ---: | ---: |
| 256 KiB | 2 | 133,987 | 133,947 | 142,393 | +8,406 |
| 26.5 MiB | 212 | 142,387 | 142,347 | 142,393 | +6 |
| 26.625 MiB | 213 | 142,427 | 142,387 | 142,393 | −34 |
| 32 MiB | 256 | 144,147 | 144,107 | 142,393 | −1,754 |

Numbers are Pool logical append units on one raw singleton, not a
per-member append guarantee or a threshold for choosing a file format.
The current claim included 40 units of row-growth allowance. The trial
path price stayed flat across the four files; the flat claim grew by
40 units per row. An arithmetic model checked the crossover with `coqc`
and `coqchk` for these observed prices.

All four aligned cases reopened with the exact successor and the exact
predecessor snapshot. The observer skipped an unaligned edit. Killing
the WRITE worker with only the witness visible preserved the predecessor
under the existing format. These tests did not select a stable mapping
or verify reservation conversion under low space.

The writer cannot silently substitute the proposed path after accepting
an edit against the cheaper claim. Select the shape before charging its
bound in the existing Pool ledger. At seal, revalidate the predecessor
and charge the full planned graph against the member's real credit.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Observation, fixtures, and arithmetic model | `1bc1b2f2050f7888ca55dd6e147f0a853864cb12` |
| Mounted CLI | `4b7692a36e336cb6b029826476448b93e674f70938f90115678f9a4d5f4a409e` |
| 2 rows | `e014b54ae4106013ba441ca7a6d83bc1b6a51c0dfce640a8b2d990eaf161ea4c` |
| 212 rows | `d712c9f38b887a8af2e6efa1f8db54a907524b4a0983398a244b9c6a84d8b521` |
| 213 rows | `b48e80e6b2022ec850de0b61a32f650682ad5be86a8662994240c23538222a01` |
| 256 rows | `c10656398632e31726b9071194352725a0dcbab99beb5393d25d912cdb89b6e3` |
| Unaligned edit | `0bd17893d00068637a45d74547b9708b2be202891b0883871b5af87e70d870d0` |
| Witness-only cut | `42f56dbcfb581f71c649c47777aa79be421fb80c747e6949a59ac6af6fcc6379` |

#### Debit the selected mapping budget in the mounted Pool ledger

A mounted trial charged the higher fixed-path budget during buffered
write admission. The existing Pool ledger installed the debit before
accepting dirty bytes. The trial added a ceiling after the ordinary Pool
capacity check to make the one-unit boundary reproducible. It did not
fill the member or replace the allocator's capacity or grant checks.
The writer still sealed the flat format, so it held the larger of the
flat claim and the fixed-path quote.

The fixture first held 133,987 units for a dirty write to another file.
The 4 KiB overwrite of a 256 KiB file then requested 142,393 units under
the fixed budget or 133,987 under the flat control.

| Case | Ledger ceiling | Result |
| --- | ---: | --- |
| Fixed, one unit short | 276,379 | Two `pwrite()` attempts returned `ENOSPC`; the target and selector stayed unchanged. The earlier edit still synced. |
| Fixed, retry after peer checkpoint | 276,379 | The same owner accepted and synced the identical overwrite after the earlier edit committed. |
| Fixed, exact headroom | 276,380 | Both edits synced and reopened byte-exact. |
| Flat control | 276,379 | Both edits synced through the same capacity and ceiling checks. |
| Fixed, exact headroom, worker killed before either normal selector write | 276,380 | Cold reopen returned both predecessors. |
| Fixed, exact headroom, worker killed after both normal copies became visible | 276,380 | Cold reopen returned both successors, before a successful barrier reply. |

Every arm reopened the retained snapshot with the exact original bytes.
The qualified disjoint direct read also completed while the WRITE worker
held the selector. `coqc` and `coqchk` checked refusal, equality, and
credit reuse for the arithmetic model. The Linux runs exercised the live
ledger, buffered write rollback, and current checkpoint, not a new disk
format. Worker loss here is a process cut, not power loss.

The next gate is to seal an actual fixed mapping under the funded claim
and prove it fits the member plan. This trial does not qualify stable
layout publication, low-space conversion of an unwritten reservation,
performance, or replay at scale.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Trial, fixtures, and arithmetic model | `a53bdf39892cb536fe63b1d043369983b13da480` |
| Mounted CLI | `a9702cbc0bcc5e28c13ba034a1f1489e5eb62f218788b0cc87c9b50326b378bb` |
| One unit short | `ba2ceea92a95dcf9bf6c87d2870b2673678bf36f0e27291a0b099009b76ccc1c` |
| Reuse | `bc194c079875e67362603597727a9f0be04430ed2e86b83eb760ee5ba7c9b977` |
| Exact headroom | `43da050f9754b2d7375eab40f72c9c722f5872e38007d21fa1927edd9b45b645` |
| Flat control | `04e86fce4cdbc61ce59aea7cbd3dc3067d77ad80e94eb6712683cd9066f8bb7d` |
| Witness-only cut | `409feb72b8029f705b9830d6a4bd1ca6c3a18ed867d70b0c209cac608268937b` |
| Cut with both normal copies visible | `8aa00c2093b84df46aee689791640367b73b87adb88d205a587aa22f63d35aad` |

#### Seal stable mapping tiers under the selected raw Pool owner

A disposable Linux raw singleton sealed three real immutable
records and their placement receipts: the replacement data chunk,
the changed leaf page, and the changed parent page. The Pool returned
each stable reference after its strict seal and readback. The reference
holds both record sequences, the receipt generation and digest, and the
payload checksum and length. It carries no physical offset. Each parent
uses the birth returned by the preceding seal. The fixture changed 4 KiB
within a 128 KiB chunk and retained the sibling mappings and old file root.

The fixture reserved receipt generations and quoted the append demand
for all three tiers and the final root. Each tier refused a physical
write budget one byte short without advancing the raw frontier, receipt
generation, or selection. At equality, each consumed one positioned
write and one data barrier. An identical retry used no new record
sequence or write credit, but still needed a barrier. A retry with
different bytes at the same key was refused. After publication, the
old predecessor could not stage another dependency or spend its credit.

| Item | Bytes | Kind |
| --- | ---: | --- |
| Replacement chunk | 131,885 | Funded positioned write, including tail guard |
| Changed leaf page | 4,269 | Funded positioned write, including tail guard |
| Changed parent page | 4,269 | Funded positioned write, including tail guard |
| Final file root | 949 | Quoted record and receipt append; excludes selector writes and barriers |

Only the ordinary canonical selector made the successor reachable.
After all three seals, a cold reopen before selection still read the
old file. Process cuts with zero, one, and two normal copies visible
recovered the exact predecessor, successor, and successor respectively.
The retained root still read the original bytes. The arithmetic model
checks when a seal can expose a birth; it does not prove device behavior.

These are raw, per-stage physical credits, not the mounted logical
claim from the preceding trial. The trial does not join that claim to
these seals or qualify the three serial barriers for foreground use.
The next candidate must connect an actual mounted `fsync()` to a funded
plan and select one filesystem layout. Measure through export against
both the mounted TideFS control and OpenZFS before considering promotion.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Funded birth API, fixture, and scoped model | `96bc5434113c8f05e042725b9d765af344a4976b` |
| Linux test executable | `08e0e82a76c34fac2c717858c66563bc0cfc861fda1eefa8d8b96606cba0203c` |
| Bound, retry, stale predecessor, and process-cut log | `bbeea3e3160fcad29c9395a8a531c0d5a4a168c36d94ddd5f31751aa0dbd032c` |

#### Keep the serial mounted stable root as a correctness control

The mounted trial replaced the flat content object for a 256 KiB file
with a single two-row root. Each row named an exact stable birth. The
owner reserved 134,123 Pool append units before accepting the 4 KiB edit,
then sealed the changed chunk and its root under that claim. The ordinary
filesystem checkpoint made the new root reachable; the trial wrote no
second layout for that file version. A separate experimental format
version made the previous binary refuse the Pool without changing selectors.

The first benchmark smoke refused the first stable seal after a fresh
import despite the accepted claim. Reserving three receipt generations
through the existing Pool path before the leaf seal resolved that refusal
in the reruns. This experiment performs serial seals and may also need
the receipt reservation barrier. It is not a suitable foreground design.

All four mounted fault and release cases verified the exact live file,
its neighbors and EOF, and the original snapshot. A witness-only cut kept
the predecessor. With both normal copies visible, worker loss or owner
loss recovered the successor. A replacement import still waited for the
worker's delegated claim. The disjoint direct read completed while the
selector was parked; this does not qualify detached reads of the new layout.

Four rotated rounds compared one edit and `fsync()` on each of 12
preseeded files, with exact current and snapshot bytes after reopen. Both
TideFS controls used the experimental binary with the stable writer off;
OpenZFS used the matched 128 KiB profile above. Cells are medians of
per-run values. Each run has 12 sync samples, so its p95 is its maximum.

| Arm | `fsync` median / p95 (ms) | Through export (s) | Loop writes through export (MiB) | Flushes before / through export |
| --- | ---: | ---: | ---: | ---: |
| TideFS inline | 107.33 / 474.05 | 2.444 | 2.00 | 38.5 / 43 |
| TideFS shared WRITE enabled | 109.87 / 269.56 | 2.091 | 1.99 | 38 / 42 |
| TideFS serial stable root | 83.00 / 350.99 | 2.047 | 2.05 | 53 / 57 |
| OpenZFS | 12.33 / 236.07 | 1.079 | 3.42 | 14 / 22 |

Guest scheduling varied substantially. The stable arm beat shared WRITE
on the median sync in two of four pairs and lost in the other two. It
issued 57 flushes through export in every run, versus 42–43 for shared
WRITE. The added flushes and worse sync tail do not justify promotion.
Next try one funded dependency seal with exact births derived by the
Pool's append plan, before its one ordered root selection. The mounted
trial does not qualify larger mappings, grant conversion, other readers,
reclaim under pressure, or power loss.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Runtime and fixture branch | `e4f7cfa221737d510c0940e5b065f39d5c85be30` |
| Mounted CLI | `b13120dcf86b06f098aeed7a15b6c9ec231151a82df0d92c849654307fb5965f` |
| Sixteen matched arms | `5e58f2a468ad5d972ab178a7e397baf6a95bb96418eabdcfa78f7e28dbc93617` |
| Clean release and old reader refusal | `9a8615af7f98a1e557a18468602d3320cf9bfa2ab19f3c8e4dff9aee4bf4dd1d` |
| Witness-only cut | `e942200839e355164bbd807149be54a7e2e76f7e50c28aac06999f1794498a9b` |
| Worker loss with both normal copies visible | `429404a1de3726f1b77ff8267711be1d9db2deb56b2f89a9d1dfa8fa0fa187f0` |
| Owner loss with delegated claim | `d2377d9dec85edc27f1ab76cacee3b1d3293f51211ff358a9e6cc3e373c3fa17` |

#### Seal the stable leaf and mapping in one append

The Pool plans the new leaf's raw payload and receipt sequences from its
append frontier. The mapping encoder uses those sequences along with the
placement generation and digest. The Pool checks the plan before append
and checks the actual pair after strict readback. The leaf and its sole
mapping share one positioned append and data barrier. Receipt renewal and
canonical selection remain separate.

A Linux raw Pool test refused a write budget one byte short and an
incorrectly sized mapping without moving either frontier. At equality,
the seal used one positioned write and one data barrier. An exact retry
reused the same birth without appending. Injected readback failure fenced
mutation until reopen; the old root remained selected. The scoped Coq
model checks identity agreement, not the underlying device behavior.

All four mounted fault and release cases again recovered exact live and
snapshot bytes. A witness-only cut kept the predecessor. Worker or owner
loss after both normal copies became visible recovered the successor.
The previous binary refused the trial format. The disjoint direct read
completed while the selector was held. These were process cuts.

Four rotated rounds used the same mounted overwrite workload as the
serial trial. The controls used the same binary with the stable writer
off. Medians are across per-run statistics; each run has 12 sync samples,
so its p95 is its maximum.

| Arm | `fsync` median / p95 (ms) | Through export (s) | Loop writes through export (MiB) | Flushes before / through export |
| --- | ---: | ---: | ---: | ---: |
| TideFS inline | 38.86 / 154.81 | 1.088 | 1.99 | 38 / 42 |
| TideFS shared WRITE enabled | 50.45 / 160.27 | 1.292 | 2.00 | 38 / 42 |
| TideFS one-seal stable root | 37.89 / 226.00 | 1.179 | 2.00 | 41 / 45 |
| OpenZFS | 5.60 / 121.13 | 0.637 | 3.43 | 14 / 22 |

The combined seal removes a dependency barrier. The stable arm recorded
45–46 flushes through export, compared with 57 in the earlier serial
trial and 42–43 in the matched shared-WRITE control. Guest scheduling
varied, and the two stable runs were not paired against each other.
The remaining flushes and worse sync tail keep this prototype off master.
Next isolate receipt renewal and test whether the same funded append can
cover the filesystem checkpoint before the existing selector barrier.
Do not infer larger-layout, migration, or power-loss readiness.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Runtime, fixtures, and scoped model | `83b11990882b07a830162ec25e856a570b28d4fc` |
| Mounted CLI | `8fec315169cb2d7c88a9cec70aa0a9aec57d55c19814fc74d8686acfd6e40a18` |
| Sixteen matched arms | `6c79ad46958c4a3f6081fb9547456751b6c2e03b956f38e13b6828f9ef7e60b5` |
| Exact budget, readback failure, and retry test | `6b29b0c436dcbce47b45c5f52f375f828527b458211994da7c1b2a2d8ffbcd68` |
| Clean release and old reader refusal | `a62c0fe8aaf762eccc80e1ce9f24a215ba060bb1c50d30f319ba5f96571d0172` |
| Witness-only cut | `550ec3fa0841f40cd7b9b5ee625c4ec41d0ab92415140766ea9346aa9509afbc` |
| Worker loss with both normal copies visible | `6905f8531f1e55e86a09195d683b66c0723fec28f49693e8e62758417c16b735` |
| Owner loss with delegated claim | `dd537d13910bee79bb3f803b481e35efee823042e0ef0d1215029bd973097473` |

#### Fund receipt renewal once for the mounted mapping burst

The Pool owner prices a 288-byte receipt high-water marker separately from
its leaf, mapping and checkpoint claim. The claim is 134,411 append units
for this file shape. If the current receipt range fits the operation, the
owner leaves the marker alone. Otherwise it seals the marker before any
new receipt can use that range. The wider arm uses the ordinary 4,096-value
reservation policy after the required last generation, with the funded
marker path and the same selector protocol as the narrow arm.

The raw tests refused a one-byte-short write budget and protected capacity
one byte short. A successful marker seal cost one positioned write and one
data barrier. Reopen started above the widened ceiling without changing
the selected root. An injected readback error fenced mutation. The scoped
Coq model checks the ceiling arithmetic, not device persistence.

All four mounted fault and release cases recovered exact live and
snapshot bytes. The old reader refused the trial format. The disjoint
direct read completed while the selector was held. These were process cuts.

Five rotated rounds compared one aligned 4 KiB edit and `fsync()` on each
of 12 files. Each arm checked exact live and snapshot bytes after reopen.
The two stable arms used the same binary and one dependency seal per file;
the setting changed only the funded receipt-renewal policy. Statistics
are medians across the five runs; the per-run p95 is its maximum.

| Arm | Funded marker barriers / ordinary renewals per run | `fsync` median / p95 (ms) | Through export (s) | Flushes before / through export |
| --- | ---: | ---: | ---: | ---: |
| TideFS inline | 0 / 1 | 54.81 / 237.30 | 1.478 | 38 / 42 |
| TideFS shared WRITE enabled | 0 / 1 | 49.08 / 210.38 | 1.253 | 38 / 42 |
| TideFS stable, exact renewal | 1 / 1 | 55.65 / 210.29 | 1.383 | 41 / 45 |
| TideFS stable, reservation window | 1 / 0 | 35.49 / 206.02 | 1.091 | 37 / 41 |
| OpenZFS | n/a | 5.75 / 26.65 | 0.280 | 14 / 22 |

Both stable arms paid one funded renewal on the first edit. The narrow
arm then also used the ordinary renewal path; the wider arm avoided it.
Loop flushes through export fell from 45 to 41–42 in all five pairs. These
counts include downstream effects; they do not assign each flush to a
specific write. The wider arm reached the shared-WRITE flush count, but
its measured sync tail ranged from 36 to 535 ms under varying guest
scheduling. Keep the prototype off master. Test whether one funded append
can also cover the filesystem checkpoint before the ordered selection,
and measure which work is still on the synchronous path.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Runtime, fixtures and scoped model | `f0b51eee95fe62433b49084d90a38f2fc4ec6cb5` |
| Mounted CLI | `32709ac4758ca6c90b0fa31d4103be0a5d58b075478e2fcd34e2cda9d31de124` |
| Twenty-five matched arms | `3c4923184af01b88013ecf7b6da9db3b4013f982d2f7d96cee04c1ae726c2391` |
| Raw budget, fault and recovery tests | `e0551e163daa1eea6f9c730e848e998ff605e4fda0d02949f13022f8ad3c1c73` |
| Clean release and old reader refusal | `05c571f36597621e5006de7c327e3d8e2678ff5245a84568c813a5d311b79746` |
| Witness-only cut | `49045d362da125159f611bb9b94b536caa5c220745cf16bb95ca6203cd02cb02` |
| Worker loss with both normal copies visible | `65e7b81679674a51a460a003edcc7c3328193d4cdeb753b0e6added309c213e3` |
| Owner loss with delegated claim | `0d3aad4963388e550b52e579a2a1c10ac140cb97718b1161ef200dfe53951447` |

#### Seal the mapping with the signed filesystem checkpoint

A disposable Linux filesystem fixture used one funded append for a fresh
leaf, its stable mapping, the signed transaction objects, and the typed
filesystem root. The read-only signer checked the planned leaf against the
submitted bytes and read the unchanged row through its current receipt.
The Pool refused aliases and reserved keys before appending. The canonical
Pool root was outside the batch; its existing selector still controlled
visibility.

The fixture used exactly 137,711 positioned write bytes, including the
trailing guard, and one data barrier for that prefix. One byte less, no
barrier credit, and a wrong leaf birth each left the append frontier
unchanged. An injected readback error fenced further writes. Without
selection, cold reopen returned the old file; after selection it returned
the edited file. The retained snapshot returned the old file in both
cases. The scoped Coq model checks that a successful seal alone does not
select the successor. It does not model device behavior.

This path uses the filesystem transaction signer but is not wired into
mounted `fsync()`. The fixture supplies the candidate state and uses the
serial Pool selector. Next connect the mounted transaction, including its
allocation and reclaim updates, to the funded prefix and retain the
existing host-WRITE selection path. No mounted latency, process-cut, or
power-loss result is claimed for this prefix.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Code, Linux fixtures and scoped model | `a94e194afcfba96d2ed25b0189ef0d05056fc693` |
| Linux filesystem tests | `14b0860c41a6cdb32471ff8bc285103ab529643c7745440679844a4b25075050` |
| Linux Pool tests | `e624f0048d5fdcd93b5184c1e2269b263dda99904a28b62bc478d890a012893a` |

#### Use one shared checkpoint for the mounted mapping

The mounted trial puts one buffered 4 KiB overwrite of a two-chunk file
into the existing shared checkpoint. Its selecting append includes the
changed chunk, the sole mapping, signed transaction, typed filesystem
root, reclaim changes, and canonical checkpoint. The Pool places the
planned leaf first and checks its exact birth against the sealed records
before handing selection to the existing host WRITE worker. The trial
holds 183,563 append units and checks the actual charge before the leaf
append. It has no fallback that can publish an unsealed mapping. A refusal
after tentative live state changes fences the mount until reopen; this is
not a production admission or retry contract.

All four release and process-loss cases recovered exact live and snapshot
bytes. A witness alone kept the predecessor. Worker or owner loss with
both normal copies visible recovered the successor. Delegated import
custody survived owner loss until the worker finished. The disjoint
direct read completed while selection was parked, and the previous
binary refused the experimental format. These tests do not cover power
loss or broader mapping, grant, and reader compatibility.

Five rotated matched rounds used 12 aligned edits per arm. The two stable
arms used the same receipt-window policy; the separate-seal arm kept the
independent leaf-and-mapping seal. Values are medians across the five
runs. Each run's p95 is its maximum of 12 sync samples.

| Arm | `fsync` median / p95 (ms) | Through export (s) | Flushes before / through export |
| --- | ---: | ---: | ---: |
| TideFS inline | 135.27 / 309.19 | 2.124 | 38 / 42 |
| TideFS shared WRITE enabled | 141.24 / 364.31 | 3.063 | 38 / 42 |
| TideFS stable, separate seal | 128.90 / 332.86 | 2.385 | 37 / 41 |
| TideFS stable, combined checkpoint | 116.31 / 389.93 | 2.815 | 25 / 29 |
| OpenZFS | 10.24 / 78.29 | 0.723 | 14 / 22 |

The combined checkpoint removed 12 flushes from every matched 12-file
run. Guest scheduling varied, and fewer flushes did not improve the sync
tail or elapsed time through export against the separate-seal control.
Keep this runtime off master. Next measure where the remaining owner time
goes, then move or remove the evidenced synchronous work without giving
another worker authority to publish.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Runtime and fixture branch | `05cc55a138ddfc0fc2759dec52e87ea2d51a0136` |
| Mounted CLI | `43aed506d4f713fe70d094ff390147d18cc7c2e3300f22dbeb64785841aaa194` |
| Twenty-five matched arms | `50367cbc4f4ca75e4fd929215db39a1822a0fae48c6b6d27b1c6c9b660baa84c` |
| Linux filesystem regressions | `725592bc7762d81bbd5f835dd8f9f45ee388877aa26ee79685a87939cf6856a2` |
| Release and previous reader refusal | `dbfc219cf330987a2c96018ffad2b3bea12cd5ca132839352ce53789f279371e` |
| Witness-only cut | `10089cf1658082c152e83292332b0c3f67a7cfa18afcfbacda6de54871967646` |
| Worker loss with both normal copies visible | `9a2500d71d150616333cdd60f773796fd85b9a2802ea5ae0e9b2333e839b9b19` |
| Owner loss with delegated claim | `ded813461de472f15dd477c2fb2712124a7f3ba0be9654a7f3e4d9cc872c6ba5` |

#### Separate retained reads from checkpoint and selector time

The owner read the same retained 128 KiB chunk twice while constructing
its birth. The first read supplied the placement receipt; the second
checked the chunk. The trial uses the receipt, checksum, and decoded
identity from one checked read. The signer still independently verifies
the retained row. Neither the mapping format nor the selector changed.

A mounted delay fixture charged 50 ms for each full-frame owner read.
The retained chunk went from three physical reads to two, including the
signer's read. The edited chunk still took one read. The measured birth
phase fell from 102.54 ms to 51.57 ms. A separate fixture corrupted the
retained read before selection. `fsync()` returned `EIO` without a
selector handoff, and cold read-only import returned the exact old file.
The successful arms also checked the retained snapshot and disjoint
READ progress while the existing host WRITE worker was parked.

Six rotated rounds compared the same binary and receipt-window policy
on fresh disposable media. Each arm performed 12 aligned 4 KiB edits;
all 18 cold-reopen checks passed. Values are medians across the rounds.
Each run's p95 is its largest of 12 sync samples.

| Arm | `fsync` median / p95 (ms) | Through export (s) | Flushes through export |
| --- | ---: | ---: | ---: |
| Combined checkpoint | 53.64 / 213.12 | 1.554 | 29–30 |
| Combined checkpoint, one checked read | 48.32 / 216.62 | 1.317 | 29 |
| OpenZFS | 11.51 / 97.49 | 0.973 | 22 |

| Mounted interval, median (ms) | Control | One checked read |
| --- | ---: | ---: |
| Retained chunk for birth | 1.78 | 0.85 |
| Materialize and prepare inode sync | 5.80 | 3.96 |
| Sign and stage filesystem | 1.28 | 1.31 |
| Plan reclaim queue | 4.23 | 4.32 |
| Raw batch preparation and readback | 14.84 | 16.16 |
| Append and prepare barrier, inside raw batch | 10.22 | 10.91 |
| Exact raw-prefix readback, inside raw batch | 0.79 | 0.78 |
| Verify birth and post selector | 0.15 | 0.14 |
| Selector post to owner collection | 8.18 | 7.05 |
| Install selected root and mounted commit tail | 0.16 | 0.15 |

These wall intervals include guest scheduling and may overlap or nest.
They do not sum to `fsync()` latency. The retained-read median fell in
all six pairs. Guest steal ranged from 160 to 729 ticks on the control
and 240 to 667 on the candidate during each active phase. The sync tail
did not improve, and the measurements do not separate worker queueing,
member barrier time, and owner wakeup inside selector completion. Keep
the trial off master. Test whether a bounded handoff can release the
owner during the prepared append and barrier; use separate hold points
for append, barrier, and selector completion, and measure ordinary
same-Pool and cross-Pool progress. Keep selection dependent on exact
prefix readback and the original predecessor.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Runtime and fixture branch | `d18bf34a1f27130eb706f566316f7f8b47e13ccc` |
| Mounted CLI | `cc36e267613144a4d257a412a7b34df195e6add6ccfbc1009e8a46628b004c39` |
| Eighteen matched arms | `fe50b2065ed151b7caecc3a4e78eafaa9ae13551ebe3096bbae0498aeef8193c` |
| Delayed owner reads, control | `2c8752ee99390e73fc6951941f0d067f5a2da043ab5d3a5cfe98425c70d513ac` |
| Delayed owner reads, one checked read | `44195c003c13af67e1f75a17456662e64a4bdb3cc7fdb710672b1e4b98235490` |
| Corrupt retained read and cold reopen | `dc1241150a44d599c784deb1ccdff0b9f00163b3623061775d76554ca0c65580` |
| Linux filesystem regressions | `dce5cf2b021fad6d16bc1722c0958845b5a89b3abc43c838d172ccd415eb9552` |

#### The same-Pool read stalls before selector handoff

The host WRITE worker currently receives only the normal selector writes.
The Pool owner stages the raw prefix, writes its disjoint witness and the
coalesced append, checks the tail, issues the prepare barrier, and reads
back the witness and prefix before posting the selector. The native FUSE
receiver cannot park the sync reply until that call returns.

Two mounted tests held the same experimental `fsync()` at different
boundaries. One held the positioned 148,128-byte append before the write.
The other held the owner after the append and tail check, just before
`fdatasync`. In both tests the normal selector copies still named the
predecessor. A disjoint 4 KiB direct read on the same mount returned no
reply and issued no observed host READ transfer during the hold. After
release, the queued read returned exact bytes through host READ while
selection and the original sync reply were still parked. A direct read
on a second Pool returned exact bytes during each prepare hold, but the
fixture observed no shared READ transfer for that second Pool. This shows
independent Pool progress, not shared capacity for that read shape.

Both release tests recovered the exact successor and the retained
snapshot. A third test killed the Pool owner at the pre-barrier hold.
There was no selector handoff, the normal copies stayed unchanged, and
cold read-only import returned the exact predecessor. These tests hold
calls at the described boundaries; they do not model power loss or
measure throughput.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Runtime, fixtures, and proposed state model | `d352eab1f9d9ca0d5891985c18f21694c6fd178d` |
| Mounted CLI | `ce194e7a1f392fe0968cda8c4b02f85cda6e9da64855da260d23ed115b67eeaa` |
| Hold before positioned append | `0dcbe4ddbdbea1d658ce1bfd94d91d5f01befbd0658e867e06bb8631b1c9c1ff` |
| Hold before prepare `fdatasync` | `87f5890e21fa8770e04490f71b870a92969fcd8f8a406b75b21c856e439bfd68` |
| Owner loss before prepare `fdatasync` | `9703a051511c51107852b040a4ead2f5aa94928d82fb4d45b53bfec9def88349` |
| Rocq 9.3.0 compile and check log | `7d54591589cdab3d9b81c0844ce9f81eea1f918451fb34f76a2665d89ad7e1e3` |

#### Park the mounted prepare on host WRITE

A disjoint direct read on the same Pool completed while the shared WRITE
worker held the mapping append. It also completed when the worker held
just before `fdatasync`, after the append and first tail check. In both
cases the old normal selectors stayed unchanged and the original
`fsync()` was pending. The separate host READ worker transferred the
exact 96-byte header and 4 KiB page. The owner-side hold control still
blocked the read until release.

This opt-in experiment covers the existing aligned small mapping
update on a raw singleton in its initial append span. The owner passes
sealed prepare bytes, the exact member, and import custody to the existing
host WRITE service. The prepare worker writes the witness and bounded
prefix, checks the tail, and syncs. After exact owner readback, the
original mounted reply waits on the existing normal-selector request.
The release cases checked current bytes, neighbors, size, EOF, the
retained snapshot, and refusal by the previous format reader.

Replacing a byte in the owner's readback, or killing the WRITE service
before its append, returned `EIO` and fenced the retry. Killing the Pool
owner left the import claim with the worker until its prepare finished.
In all three cases no selector was posted, the normal copies stayed
unchanged, and cold read-only import returned the exact predecessor.
These are process and readback fault tests, not power-loss tests. The
separate Pool replied, but the fixture saw no second Pool transfer on
host READ. The [two-Pool follow-up](#share-prepare-and-read-capacity-across-pools)
tests that routing directly.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Runtime and fixtures | `4959ad438163683680433328f84f4ff9c8beb639` |
| Mounted CLI | `3932389f3acb31ecc7f9912562912062b3cf2f23560aef9f4c3461d3a28f985b` |
| Owner-side append hold (control) | `e20d930ecc6aabe3faf46e6e977244d6ab7c59b95c25b6616f76ceb52bb817bb` |
| Shared WRITE append hold | `cef8973ce79b60c13e46141d87062c0732f51381a1254a6ddf1b6cf404861f19` |
| Shared WRITE barrier hold | `0d3dfd2fe17a089afe145e4daa7336a5e958282851b7f003740c878cb9db3f90` |
| Corrupt owner readback | `9bee01b3c16092eb641b4676eb034c6f0ec66e0b0a27574dd11c1d46c11bbab6` |
| Pool owner loss during append hold | `ea2aaaef8784735634ce785ebbf19e63b4f48e4fd46c3e28d0cf7966c8a97a5e` |
| WRITE service loss during append hold | `8f5320012053d87e19bcd09a64cf43c7737c46f3857d39ea5d0e19f7979385e0` |
| Rocq 9.3.0 compile and check log | `4e3c1bfa8a993aa4bf81f3da5c79d925211838411c3e33e2817b21d5cf9ec3ac` |

#### Share prepare and read capacity across Pools

Two independent mounted Pool owners used one host WRITE service and a
separate host READ service. Each owner staged an aligned 4 KiB overwrite
and opened and warmed a disjoint direct read before either `fsync()`.
The fixture held the actual prepared append on a WRITE worker and the
actual 4 KiB page transfer on a READ worker. It tracked connected owner
sockets, member transfers, worker process and thread identities, and
normal selectors.

| WRITE workers | READ workers | Result while Pool A held a worker |
| --- | --- | --- |
| 1 | 2 | Pool B posted prepare but wrote neither prefix nor witness. Pool B's disjoint page returned through the other READ worker. |
| 2 | 1 | Pool B reached prepare, but its posted read made no member transfer until the sole READ worker was released. |
| 2 | 2 | Pool B reached prepare and completed its own exact read while A held both lanes. |

With two WRITE workers, B completed its `fsync()` while A's prepare
remained held and A's normal selectors still named its predecessor.
The sole workers served both Pools in the one-worker arms. Cold
read-only imports and snapshot exports returned each Pool's distinct,
exact contents. This verifies shared capacity for the qualified mapping
and warmed direct-read paths, not arbitrary reads or queue saturation.
Opening the probe before staging the edit did not qualify in exploratory
runs: its read returned `EBUSY` during prepare without a host transfer.

#### Fill the shared WRITE queue with mounted requests

On the pinned Linux guest, hold the sole host WRITE worker after it writes a
prepared prefix for Pool A. Each other mount has a distinct Pool owner, member,
and snapshot. Nine more file syncs wait on the common socket with unchanged
selectors. The eleventh sync returns `EIO` without posting a request or
changing its selectors. The advertised listen backlog is eight; nine queued
requests is a Linux observation, not a byte limit or a portable queue size.

While WRITE is full, the separate host READ service returns the exact 4 KiB
page from a disjoint file in a queued Pool. After release, the ten admitted
syncs succeed. Retrying the refused sync on the same live owner still returns
`EIO`: the current path has fenced that owner. Cold imports recover the ten
successors and the refused Pool's predecessor. All eleven snapshots match.

In a separate two-Pool cut, kill the first queued owner before the worker
accepts its request. The queued descriptors hold the exact import record
locked. Replacement import refuses while that claim remains held. After
release, the worker finishes the dead owner's prepared prefix but writes no
normal selector for it. The claim becomes available and cold import returns
the exact predecessor and snapshot. This cut also reached the original held
sync's deadline. A timeout does not drain delegated I/O.

This is evidence for the private singleton path on process exit. It does not
qualify power-loss recovery, bounded aggregate bytes, or retry on a live owner.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Runtime | `5c474029d763ef0d3c1037c4c95c93e02e0d73bb` |
| Mounted fixture | `86a97114445b541435c89db9d346724cb9e1fdec` |
| Eleven-Pool saturation | `df1cab08a4ada89838a7ac21b3f3c52faaeaacca28628930c53b3f2496c37e96` |
| Queued owner exit | `a11f6edc491189e2c2ea4b72e4d8227cb1f6423ad3ee39677e7aa9b15f50b9e9` |

#### Reserve host WRITE capacity before mounted staging

The opt-in singleton carrier can refuse a qualified file sync before it
materializes the accepted dirty write. A full roster returns `EAGAIN`
without recording a writeback error. A retry on the same descriptor needs
no new `pwrite()`. Errors after staging or uncertain transfer still fence
the owner. Neither the worker nor the credit chooses a filesystem root.

The Linux experiment uses one private, fixed roster of host credits. Each
credit charges four maximum paired-prefix payload lengths: the owner
prefix, its readback, the sealed transfer and the worker scratch. The
service exposes the smaller of the configured slot limit and the number
of credits funded by the byte limit. This prices the named payloads, not
process memory, allocator capacity, dirty cache or the media page cache.
Each admitted owner holds an exclusive open-file-description lock and
passes a reference with the sealed prefix and import claim. The worker
checks the registered inode and lock. Closing the owner copy does not
unlock the queued or running copy. No timeout or explicit unlock refunds
the charge. READ keeps its own service. Normal selector traffic has a
separate socket and takes no prefix credit, but it shares the WRITE
workers. It cannot run if all of those workers are blocked.

On the pinned Linux guest, two different Pool owners held both credits
and both WRITE workers. A third mounted Pool got `EAGAIN` twice, with no
changed-chunk preparation, post or selector change. One qualifying direct
read returned the exact 4 KiB via the separate READ process while both
credits were held. After Pool B completed, the third owner retried the
same descriptor successfully while Pool A was still held. Cold imports
and the three snapshots matched byte for byte. The same test limited
admission first by slots and then by bytes.

With one worker, kill and join the queued owner before the worker accepts
its prefix. Both credits remained held. The replacement import refused
while the exact import claim was held. The worker finished the queued
prefix without writing a normal selector for it. Terminal cleanup
returned all credits and cold import recovered the exact predecessors and
snapshots. The original held client reached its deadline in this run. The
unreserved control still reproduced the eleven-Pool `EIO` fence. These are
process cuts, not power-loss tests.

Rocq checked the existing lane budget and prepaid-offer models. They
cover the accounting and lifetime rules, not correspondence to Linux
file descriptions or this trusted-root transport. The fixed shared roster
has no per-Pool reservation, protected worker service or coordinated
restart across endpoint directories. Run the private
`validation/host-prepared-selector/cross-pool.py` with two WRITE and two
READ workers, `reserved-retry` and `TIDEFS_TEST_COHORT_RESERVE=2:8388608`
or `8:4194304`. Use one WRITE and two READ workers, `queued-custody` and
`2:4194304` for the process cut.

Six rotated rounds compared the same TideFS build with reservation off
and on, plus OpenZFS. Each run used 12 ordinary 4 KiB overwrites into
256 KiB files and retained the original snapshot. Each TideFS run made
six paired appends. The runs used no hold hooks or phase tracing. All 18
runs recovered exact current and snapshot bytes. The table shows medians
of run results. The p95 includes both sync positions.

| Arm | First sync (ms) | Second sync (ms) | p95 sync (ms) | Active edits/s | Active member flushes |
| --- | ---: | ---: | ---: | ---: | ---: |
| TideFS paired, no reservation | 206.11 | 2.00 | 402.60 | 6.53 | 13 |
| TideFS paired, reservation | 167.63 | 1.48 | 373.84 | 7.76 | 13–14 |
| OpenZFS | 19.92 | 10.28 | 269.26 | 14.83 | 13–14 |

Reservation improved the first-sync median in only two of six paired
rounds. It improved active runtime in three. Guest CPU steal varied, so
the timings do not isolate admission overhead. OpenZFS led on first sync
and active runtime in five rounds. Keep the runtime off `master`.
Release work still needs backed Pool and control service, restart
coordination, and failure coverage beyond the qualified singleton.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Experiment branch, runtime and runnable fixtures | `1a3cf497aa578a50b0271b250b1d198a344fa980` |
| Runtime source | `6c6fa3bd15717cff344620338307a40d83423d1c` |
| Linux release CLI | `3d79949f9d79331aa3c5d3a4875a06aa0c4b72a9e8417f693c323216d6193514` |
| Linux release host service | `0a8477db35ff35808d2ec6dd6f74dde279b31cd0b1048f0b77677b053471b018` |
| Mounted slot limit and live retry | `c3da36fe500c7f53aefc8a3256b4afa218f70fd40946365e7413bc72de26c0c2` |
| Mounted byte limit and live retry | `f7a1c96b96b5d8b5b25c8625f21c6ebcaf2571e54064e9b26aa8a4ea02d2b2e9` |
| Queued owner exit and credit custody | `16347fea99d4548a9fb323e4dc172f9cfed2697df313dad24cca34164c9901c1` |
| Unreserved saturation control | `504dd67b0d0e75c40d8d1c558fd6fabb3d17217a81fe431a899b02bec6612c20` |
| Rocq 9.3 compile and kernel check | `1a5a2e71b82afc34def80016fc11e92941940a84f56fd990c07506ac5b6cf24f` |
| Six rotated benchmark rounds | `7863226e764adc9ac94f56a03d4c1b98fa54e9c3a83571500c5cb7450e72a7dd` |
| Guest software | Linux `7.0.0-44-generic`; OpenZFS userspace `2.2.2-0ubuntu9.5`, module `2.4.1-1ubuntu5.1` |

#### Protect service for prepared selectors

A prioritized socket cannot preempt a worker blocked on a prefix. In the
opt-in trial, one worker from the existing host WRITE budget listens only
for prepared selectors. The remaining workers take prefixes. The separate
host READ service is unchanged. The selector worker still checks the exact
predecessor and prepared witness, writes and seals the two normal copies,
and returns the result to the same Pool owner. There is no new media
format, wire message, or publication authority.

The mounted trial used three independent Pool owners and the same two
WRITE threads in both arms. The fixture stopped C's owner before its
prefix provider could reply, let that provider finish, and filled the
prefix workers before resuming C. With shared workers, A and B were both
held in prefix I/O. C posted its prepared selector with the normal copies
unchanged. C did not acknowledge until A released a worker. With protected
service, A held the only prefix worker and B was queued. C acknowledged
on the protected thread while A and B stayed pending. In both arms the
separate READ process returned the exact disjoint 4 KiB page during the
hold. Import after killing C without export recovered its acknowledged
successor. A and B drained and all three snapshots matched.

A separate run failed C's first normal-copy write before it could change
media. C's sync and its live retry returned `EIO`. The normal copies stayed
at the predecessor, with the prepared witness present. After C's owner
was killed, cold import recovered the predecessor and the snapshot. A and
B still finished. These process cuts do not simulate power loss. The
experiment does not promise progress if the selector worker itself or its
backing device stalls. It does not cover live-owner admin commands or
reserve service for an individual Pool.

Rocq checked `ProtectedHostSelector.v` on the experiment branch. The model
shows that prefix work cannot dispatch on the protected worker and that
dispatch eligibility does not relax exact owner acceptance. It assumes
the protected worker is available; it does not prove a Linux scheduling
bound or that the Rust carrier satisfies the model.

Six rotated rounds compared two shared workers, one prefix and one
selector worker, and OpenZFS. Each run synced 12 ordinary 4 KiB overwrites
and retained the original snapshot. Both TideFS arms used the same binary,
credit budget and six paired appends per run, with no hooks or tracing.
All 18 runs checked exact current and snapshot bytes. The table shows
medians of run results. The p95 includes both sync positions.

| Arm | First sync (ms) | Second sync (ms) | p95 sync (ms) | Active edits/s | Active member flushes |
| --- | ---: | ---: | ---: | ---: | ---: |
| TideFS, two shared workers | 159.48 | 0.76 | 286.26 | 9.30 | 13 |
| TideFS, protected selector worker | 121.36 | 0.97 | 308.81 | 8.25 | 13 |
| OpenZFS | 19.10 | 9.81 | 216.74 | 17.62 | 13 |

Protecting the selector improved first sync in five of six rounds and
active runtime in two. OpenZFS led on first sync in all six. Guest CPU
steal varied. The single-Pool timing workload has no competing Pool stalled
on a prefix, so it measures the cost without that stall, not the throughput
of the partition under saturated cross-Pool load. Keep the runtime off
`master`; it proves a progress property but does not close the performance
gap. Both TideFS arms wrote about 1.85 MB on the active member during the
run, compared with about 0.70–0.73 MB on OpenZFS. All three arms made 13
active flushes. Investigate the stored bytes and exact replay dependencies
before tuning the lane again.

To reproduce the mounted trial, run `cross-pool.py` from
`validation/host-prepared-selector` with two WRITE and two READ workers
and `TIDEFS_TEST_COHORT_RESERVE=3:8388608`. Use `selector-shared`,
`selector-protected`, or `selector-fault`. For timing, use `pair-pooled`,
`pair-protected`, and `zfs` in `matched-range-sync.py` with `two-ready`.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Experiment branch, proof and fixtures | `2f30cc43f94ef79bec43d6f99a8938d191f5f61c` |
| Runtime source | `419bfbc4b5e6f5f46bb56189d506336d8a5b0dd8` |
| Linux release CLI | `b534d8db88659aa10ab14da6c46544b8e869d6e5def89d7b8a1722840ab63e31` |
| Linux release host service | `f448297f45f70c6e71dba120e39c65bb25699beb65e06651ba707f5f62cf11b1` |
| Mounted shared-worker control | `1692bcc38110a7ae9404e5cefe193ee3e0984a4545b1e30b4bb7e21f5f191914` |
| Mounted protected selector and acknowledged owner cut | `5e1f1d13a99af505b9ffe9ec538ae6ba0f7a31b12a7ac9cfe022a296df7a5d0a` |
| First normal-copy failure and owner cut | `6a62b2073455335f4912d6d847c250b0ad6a26f5897df0777e4531017a26e999` |
| Rocq 9.3 compile and kernel check | `d16c0901882dfef149904ca68cd0ecd9589c1ccc6c70ba2c7d9cb88886b9e8e2` |
| Six rotated benchmark rounds | `b9638d436cf303672cf5baa2de3c498655a937666674f967b0f53265d16a4c02` |
| Guest software | Linux `7.0.0-44-generic`; OpenZFS userspace `2.2.2-0ubuntu9.5`, module `2.4.1-1ubuntu5.1` |

#### Attribute paired overwrite bytes to raw member records

Each 4 KiB edit replaces one full 128 KiB chunk on this carrier. Twelve
edits supplied 49,152 bytes to FUSE and appended 1,572,864 bytes of chunk
bodies. The replacement records, including framing, account for about
90% of append growth. The two-edit commit shares barriers, not chunk
replacement.

Six mounted runs reused the protected-selector build and the same workload:
12 edits, six paired appends, three rounds per worker configuration, and a
retained snapshot. A read-only census walked the pinned genesis span from
the zero guard before the workload to the zero guard after its last sync.
It checked contiguous record sequences and matched each append group to the
owner's quote and to its prepared canonical receipt. Both normal choices
and the witness agreed at each sampled boundary. The fixture then exported
and checked exact file and snapshot bytes on cold reopen in all six runs.
The census uses frame boundaries and payload tags; it does not authenticate
record contents or replace the cold reader. Census reads are outside the
active sample. Do not use this run's timings to price the change.

| Active byte source | Minimum | Maximum |
| --- | ---: | ---: |
| Twelve replacement chunk records | 1,576,080 | 1,576,080 |
| Ordinary placement receipts (148–149 records) | 72,964 | 73,457 |
| Reclaim records identified by tag | 22,880 | 23,832 |
| Transaction manifests | 18,456 | 18,456 |
| File extent maps and content mappings | 13,752 | 13,752 |
| Filesystem roots, inode/directory records, Pool roots, canonical receipts and generation marker | 17,094 | 17,094 |
| Other appended records | 23,024 | 23,584 |
| **Total append growth** | **1,744,250** | **1,746,119** |
| Witness and normal selector writes outside the append | 3,888 | 3,888 |
| Zero guards written by prefixes and generation renewal | 672 | 672 |
| Remaining loop-device bytes, not attributed | 96,691 | 100,905 |
| **Loop-device writes** | **1,847,296** | **1,851,392** |

Minima and maxima are per row and need not occur in the same run. The
remaining loop-device bytes are not a measurement of padding, allocator
traffic or physical media writes. The earlier uninstrumented matched
OpenZFS runs wrote 696,320–733,184 loop-device bytes with the same 13
active flushes. We did not classify OpenZFS's writes.

The result points to the file data representation, not another worker
split. Subtracting only the 124 KiB of unchanged payload in each
replacement leaves about 221 KB of append growth. That is a byte budget
for a trial, not an observed result: the new map, authentication paths,
rereads, snapshot pins and allocator turnover can change the total.
Use the [bounded direct file-range design](../../../docs/design/foreground-storage-redesign.md#select-file-ranges-not-a-serialized-allocator),
not a chain of preceding file versions or a global 4 KiB grain.

Run `matched-range-sync.py` from `experiment/paired-byte-ledger` with its
sibling `paired_byte_ledger.py`, `pair-pooled` or `pair-protected`, and
`two-ready-ledger` on the disposable raw singleton fixture.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Unchanged mounted runtime source | `419bfbc4b5e6f5f46bb56189d506336d8a5b0dd8` |
| Census and matched-workload fixture | `47bc760d78160afcd91e0f9cce215179bbd2cb15` |
| Six mounted census runs | `9a5c4a025950c41f910eeec4cb4e6ad04236e5deb0cf8d749d3e543dfae37dac` |
| Earlier untraced TideFS and OpenZFS comparison | `b9638d436cf303672cf5baa2de3c498655a937666674f967b0f53265d16a4c02` |

#### Compare parked prepare with OpenZFS

Parked prepare passed the progress tests but missed the performance gate.
Across six rotated rounds of 12 durable 4 KiB overwrites, OpenZFS beat
both TideFS arms on active runtime and on run median and p95 `fsync()`
in all six rounds. Posted prepare beat the owner-side control on run p95
in one round. The guest reported variable CPU steal. This comparison
shows no reliable TideFS speedup and does not isolate a handoff cost.

| Arm | Median run median `fsync()` (ms) | Median run p95 `fsync()` (ms) | Median active edits/s | Active member flushes per run |
| --- | ---: | ---: | ---: | --- |
| TideFS owner-side prepare, one retained read | 118.06 | 322.48 | 7.77 | 25 |
| TideFS posted prepare, one retained read | 123.39 | 332.99 | 5.59 | 25–26 |
| OpenZFS | 9.00 | 131.70 | 26.19 | 14 |

Both TideFS arms used the same binary and host WRITE service. Each arm
used singleton loop media on the same disposable scratch disk and
retained the original snapshot. The timed runs had no hold hooks or
per-phase tracing. All 18 runs verified exact current and snapshot bytes.
Keep the runtime off `master`. Measure member barriers and handoff costs
separately before choosing another optimization. Overload recovery and
power-loss qualification remain open.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Cross-Pool capacity fixtures | `e365e7a17466b4368a94cdb640791f398e1cf539` |
| Matched benchmark runner | `1522119b4089ba35af32b0c2367e78ae2c590fd6` |
| 1 WRITE, 2 READ | `4c266e5704a3c05d4887ecc3de56080a36a1f19a4350ef0b1719345cbffe9dd2` |
| 2 WRITE, 1 READ | `bfc35c14db3956cf6c4e986baec6989c9103976d1d2963436f8c168978840f52` |
| 2 WRITE, 2 READ | `c761ddbcf78618f93d06566f3e69552f261fd4260a1c65c0450d1a61e4001ebd` |
| Six matched rounds | `8fadd316640a6a1ca7cf0abea8f66e8154d4b7555358552ae4af57edcaf431c6` |

#### Seal two ready mapping edits under one selector

Two already-buffered mapping edits shared one prepare barrier and one
selector barrier. The first file's `fsync()` took both funded edits into
the existing whole-root commit. The owner did not wait for a second sync
caller. It reserved exact births for both leaves under one predecessor,
then passed the bounded append to host WRITE. The owner checked both
leaves, their placement receipts, and the checkpoint before posting the
normal selectors. The experiment keeps the ordinary 256 KiB prepare cap;
the exact two-edit request has a separate 384 KiB cap plus the tail guard.

A mounted hold stopped the WRITE worker before its 286,592-byte append.
The disjoint page returned through host READ while `fsync()` stayed
pending. Release recovered both edited files and the original snapshot.
Killing the owner at the same hold kept the import claim with the worker
until its I/O ended. Cold reopen returned both predecessors, with no
selector handoff. In the raw Pool fixture, stale or oversized inputs left
both frontiers unchanged. Corrupt owner readback fenced publication and
kept the predecessor selected. The Rocq model checks pair selection and
fencing given exact observations; neither it nor the process cuts qualify
power-loss recovery.

Six matched rounds staged two edits at a time and then synced both open
files, in order. Each run made 12 aligned 4 KiB overwrites and verified
the current files and original snapshot. The TideFS control used the same
binary with pair mode disabled. It sealed each mapping separately before
its whole-root commit. No arm used hold hooks or per-phase traces.

| Arm | Median run median `fsync()` (ms) | Median run p95 `fsync()` (ms) | Median active edits/s | Active member flushes |
| --- | ---: | ---: | ---: | ---: |
| TideFS, pair disabled | 29.85 | 312.06 | 8.38 | 25–26 |
| TideFS, two ready edits | 20.45 | 404.80 | 9.69 | 13 |
| OpenZFS | 10.52 | 136.31 | 14.12 | 13 |

The pair matched OpenZFS's active flush count in all six rounds. It beat
the TideFS control on p95 in two rounds and OpenZFS in none. The median
and p95 mix the first sync with the following clean sync, and guest CPU
steal varied. Keep the prototype off `master`. Attribute the first sync
separately before widening the cohort. Concurrent sync callers, clean
fallback after tentative layout preparation, and power loss remain open.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Runtime and raw regression | `842b296282` |
| Mounted fixture, benchmark runner, and model | `00c5376bfa8f7b96eb40c52695f943441305cb3c` |
| Mounted CLI | `7fdb0c0d70908d28f5e4ca9228c7a01cbc9e3959655399e09661cc6855c0457b` |
| Mounted pair release | `4343b5de484f4bbb2f64e979bc287ecf14a54ad3fd4050bc17064b1a3d96aa13` |
| Mounted owner loss | `9505ba7580015312ed0bae1aba8e75f2655383af2f36ef6423ef3ab0e8a9478c` |
| Linux raw Pool tests | `bf2964ebcfe8afee501b4a967d1950e39778f482ae7a4cd5a66718ab2c31c28f` |
| Rocq 9.3.0 compile and check | `e2d1fd043a09378bc03467ebd7fb0045072a8bb52c587633cfac1f21bcfb2e8c` |
| Six matched rounds | `01c7c90dfff3d60e8a67240f8990ea698d5d6a69d9597b24b3462e8655b5444e` |

#### Measure the first sync separately

In six more matched rounds, the first sync committed the ready pair in
TideFS. The second sync found a clean inode. Report each position
separately instead of mixing the two in one distribution. Each round had
six samples per position, so its nearest-rank p95 is its maximum. The
following table reports medians across the six rounds, in milliseconds.
Every run verified the recovered files and original snapshot.

| Arm | First median | First p95 | Second median | Second p95 |
| --- | ---: | ---: | ---: | ---: |
| TideFS, pair disabled | 320.03 | 474.95 | 2.05 | 4.51 |
| TideFS, two ready edits | 297.14 | 459.30 | 2.72 | 4.17 |
| OpenZFS | 19.22 | 331.78 | 12.00 | 49.27 |

TideFS's paired first sync beat its control on the median in five of six
rounds but on p95 in only two. OpenZFS led both first-sync measures in
all six rounds. Guest CPU steal varied across the arms. The paired arm
wrote a median 1.85 MB to the member during the active window versus
0.72 MB for OpenZFS; both used 13 member flushes per run.

A separate three-round TideFS trace measured monotonic elapsed time and
thread CPU time. The table shows medians for the paired arm. Some phases
include others; do not add their medians or subtract one clock from the
other to infer I/O or scheduler time.

| Paired phase | Elapsed (ms) | Thread CPU (ms) |
| --- | ---: | ---: |
| Materialize first edit and prepare sync | 37.19 | 34.50 |
| Materialize peer edit | 31.94 | 31.94 |
| Close commit group through prepare submission | 94.23 | 94.22 |
| ↳ Sign and stage filesystem checkpoint | 20.36 | 20.36 |
| ↳ Plan reclaim queue | 25.88 | 25.89 |
| ↳ Stage raw prefix through submission | 19.45 | 19.45 |
| ↳ Submit sealed prefix | 0.45 | 0.45 |
| WRITE worker validates and then writes prefix (separate phases) | 0.32 / 0.21 | 0.32 / 0.21 |
| WRITE worker prepare barrier | 21.45 | 0.29 |
| Owner verifies prefix readback | 1.44 | 1.45 |
| WRITE worker selector barrier and readback | 10.59 | 0.12 |

Reduce owner work before submission. The reclaim planner reads every
selected page before walking and encoding the next queue. The mapping
signer reads the retained leaf after materialization has checked it.
Measure those repeated operations under the exact predecessor before
changing either check. Keep both barriers and the owner readback.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Trace and per-position runner | `5c474029d763ef0d3c1037c4c95c93e02e0d73bb` |
| Untraced six-round comparison | `4ab2a4c85ec8fbb2eb68903901966ddff62ab613376806602beb0a0732fb93fd` |
| Three-round TideFS phase trace | `813505609f9502fabcc15ae9d761b13f9dfe44572c919e3929ba57419812820c` |

#### Separate selected-page checks from queue encoding

Checking the selected reclaim pages took most of the queue planning time.
In three rotated rounds, both arms grouped the same two ready edits and
used the same build. The candidate quoted a bounded roster of current
singleton raw page and receipt locations. It read each admitted page
between two receipt observations and checked its digest against the
selected index. The ordinary strict path handled quotes that declined
before any page I/O. Both arms used the same queue encoder, append, and
selector. All six runs reopened with the exact files and snapshot, and
both arms used 13 active member flushes per run.

| Phase | Ordinary read CPU (ms) | Exact-read trial CPU (ms) |
| --- | ---: | ---: |
| Read selected index | 0.09 | 0.09 |
| Check selected pages, including quote and fallback if needed | 13.51 | 48.75 |
| Encode successor queue | 0.14 | 0.17 |

Each cell is the median thread CPU time across 18 commits. The exact
reader admitted 11 of 18 quotes within the 128-page and 128 KiB framed
read limits. The other seven used the ordinary path. The smaller
admitted checks still took a median 49.81 ms of thread CPU time. First
`fsync()` medians moved in both directions across rounds. Keep the
prototype off `master`; the narrower reader did not reduce the work.

On disposable Linux media the candidate produced the same successor
index and page bytes as the ordinary encoder. Flipping a byte in an
untouched selected page made the admitted exact check fail without
advancing the member frontier or changing selection. Restoring the byte
made the original queue readable again. This checks preparation, not
power-loss recovery.

Focus on how many selected pages a foreground edit has to read. A
changed-path layout needs authenticated inherited references, an exact
publication cut, and a cold read that still refuses damaged inherited
pages. Do not remove the all-page verification from the current format.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Runtime and test runner | `7886749990871c63ab236a46d9379c74e16450b3` |
| Mounted CLI | `da047e84533a5e86f4e939c691d34498927f4da237be2d4a0757534eeb089339` |
| Six mounted phase runs | `5436ae79d2f9790ba8833c5f6275d8274fd180c244fae1b2d6f6b5d263386ddc` |
| Linux focused tests | `e7271fd59e01645e0664b8dcf4a138535ccc552e12c5f5ce96c3a7ddc50e9f85` |

#### Pack reclaim pages without weakening the sync check

The paired writer grouped reclaim rows by the first five key bits and
split each group after 128 rows. The control used all eight bits and a
1,024-row split. Both used the same `VLFSRQI1` reader. The owner still
verified each selected page and its receipt before the paired checkpoint.
The [earlier 16-range trial](../../mounted-successor-ingress/README.md#pack-reclaim-rows-into-fewer-pages)
reduced reads but rewrote more bytes in the separate overwrite workload.
This trial tests the tradeoff within the two-edit hosted commit.

Three traced rounds matched the reclaim counts to each paired checkpoint.
The medians across the 18 checkpoints in each arm were:

| Measure | Ordinary pages | Packed pages |
| --- | ---: | ---: |
| Selected pages checked | 101.5 | 31 |
| New page bodies (bytes, before framing) | 840 | 2,289 |
| New index plus page bodies (bytes, before framing) | 4,507 | 3,351 |
| Selected-page check (owner thread CPU, ms) | 6.39 | 7.06 |

The lower page count did not reduce median owner CPU time for the check.
These rounds also did not establish a steady-state bound on queue bytes.

Six untraced rounds compared both TideFS layouts and OpenZFS with the
same two-edit workload. All 18 runs checked exact file and snapshot
bytes after reopen. The following are medians across runs, in milliseconds:

| Arm | First `fsync()` median | First `fsync()` p95 |
| --- | ---: | ---: |
| TideFS, ordinary pages | 295.99 | 505.34 |
| TideFS, packed pages | 272.47 | 428.70 |
| OpenZFS | 51.49 | 234.40 |

Packing beat the TideFS control on the first-sync median in two of six
rounds and on p95 in four. OpenZFS led both first-sync measures in every
round. Guest CPU steal varied. Keep the packed writer off `master`.

A separate Linux mount accepted two edits before the fixture damaged a
selected packed page. The first `fsync()` returned `EIO` and left all
three selector copies unchanged. After the owner stopped and the fixture
restored the byte, cold checks found the exact predecessor queue and
files. This is a process-cut check, not a power-loss qualification.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Runtime and fixture | `23da627df6db158a00a5f8d6f79f34afc62f63cf` |
| Mounted CLI | `1baf3ee7d1a1a3d05ab44b13a6011b9d80a81ae0f59241f327b5982472170d70` |
| Untraced six-round comparison | `7d2a9ab8789ef59bdbab97e2813506f239bdcdd2949324562cf95c4908117049` |
| Three-round trace with per-checkpoint counts | `3d1e26ebee81b67ca3c14411292c7860fbd011f227060828b8192a3dad9d6dc9` |
| Mounted damage refusal | `80320bede67bfff592b4d97c72efd354ec999bed4a76a08dc1069fea4edf11ab` |

#### Check whether smaller records improve first sync

Four rotated rounds compared fresh TideFS files created with 128, 32, or
4 KiB records against OpenZFS with 128 KiB records. Each run seeded 12
256 KiB files and an original snapshot. Each group issued two aligned
4 KiB overwrites, then synced both files. TideFS used the same mounted
binary and ordinary content writer with shared selector handoff at all
three widths. This control did not use the two-row mapping fast path.
The cold reader did not set a grain override. All 16 runs verified exact
file and snapshot bytes.

| Arm | Active member writes (KiB) | Active flushes | First `fsync()` median / p95 (ms) |
| --- | ---: | ---: | ---: |
| TideFS, 128 KiB | 1,852 | 26 | 282.01 / 545.78 |
| TideFS, 32 KiB | 722 | 26 | 301.06 / 548.06 |
| TideFS, 4 KiB | 586 | 26 | 359.58 / 598.82 |
| OpenZFS | 704 | 13 | 14.60 / 173.86 |

Byte counts and first-sync statistics are medians across the four runs
per arm. OpenZFS led the first-sync median in each round. The 4 KiB
layout wrote less than OpenZFS but left the publication count unchanged
and did not beat the 128 KiB TideFS median in any round. This tests newly
created layouts, not conversion or space reuse on existing files. Guest
CPU steal varied.

#### Verify paired plain leaves without copying them

The owner still checks the retained leaf when it binds its placement and
again when it signs the candidate. A trial verifies the plain frame's
checksum, identity and length from its existing buffer. It also checks
the planned new leaf without copying the decoded payload. Other encodings
keep the original decoder. Neither observation nor barrier changed.

In four untraced rounds the variant beat the original first-sync median
and p95 in three rounds. The medians across runs fell from 315.27 to
208.08 ms and from 523.67 to 422.44 ms, respectively. In three traced
rounds the variant lost each first-sync median comparison. Median thread
CPU for the birth check and signer verification did not fall in the
traced rounds. Keep the variant off `master`; the two sets do not establish
a repeatable speedup. All 14 runs verified exact file and snapshot bytes.

In a mounted fault run, corrupting the bytes returned by the retained-leaf
read made the original `fsync()` return `EIO` before selector handoff.
The selector was unchanged, and cold reopen returned the exact predecessor.
A focused raw-member test also checked the selected and unselected cases
with both verification paths. These checks do not qualify power-loss recovery.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Prototype and fixture | `9bd83b11b4c457c14bd6d96e9d8bc14653277270` |
| Four matched record-size rounds | `abd57bd30dbe9413212eb4c9d111a9c088b12b814e4c6ee5bff4a584fd613e0d` |
| Four untraced leaf-verification rounds | `359f0adad6e31a79803416c26a59c14fb8f2c7e9a1797791150f7d54ed3b80ba` |
| Three traced leaf-verification rounds | `5c0bafb4955e7ab00b711b7324b2fe5fbbcfa20b4f8e2027b79477116f168a1f` |
| Mounted retained-leaf refusal | `55b13eb14bebc9ca94c104ff80a40a09878c360f7fa55ca9418d077fb6fa551d` |
| Focused Linux tests | `22712647fec00509b48828098ff1202430a1ee67b24b6ffb4116764f40bcb948` |

### Data-only sync cost

The continuation improved dispatch but did not meet the performance gate.
In six rotated rounds it lost five one-client pairs and won five
four-client pairs against synchronous resume. The guest reported
19.4–34.2% CPU steal across the timed write windows. These runs do not
establish a stable speedup. OpenZFS led both variants at both client
counts. Leave the TideFS continuation opt-in.

Each arm wrote 16 different 64 KiB payloads to precreated empty files.
The timed window covered open, buffered write, `fdatasync`, close, and a
final directory `fsync`. Both TideFS arms ran the same mounted binary and
shared provider. Both filesystems used singleton file-backed media on the
same disposable ext4 scratch disk. All 36 timing rows and four separate
routing rows verified each file after read-only reopen. The timed runs
used no routing diagnostics or hold hooks.

| Clients | Arm | Median MiB/s | Median run p95 per file (ms) | Median run p95 `fdatasync` (ms) |
| ---: | --- | ---: | ---: | ---: |
| 1 | TideFS synchronous | 0.515 | 215.2 | 201.3 |
| 1 | TideFS continuation | 0.458 | 324.2 | 294.1 |
| 1 | OpenZFS | 9.371 | 7.9 | 7.8 |
| 4 | TideFS synchronous | 0.571 | 633.5 | 249.4 |
| 4 | TideFS continuation | 0.746 | 441.1 | 276.6 |
| 4 | OpenZFS | 27.792 | 11.9 | 10.9 |

The routing runs saw 16 mounted WRITE requests per arm. The continuation
parked 16 selector submissions at one client and 10 at four clients. At
four clients it also logged 14 body completions while a selector was
pending. The synchronous arm logged neither type of overlap. These are
software events, not physical flush counts. The continuation leaves
synchronous preparation and the final Store barrier in the path. Measure
those phases before investing in another handoff.

To reproduce, use the experiment's `validation/performance/hosted-singleton/compare.py`
with `CLI PROVIDER ZFS_ROOT selector|zfs 1|4 --datasync --scratch SCRATCH`.
Use `--defer-datasync` only for the TideFS continuation and `--routing`
only for the separate route checks. Use a disposable guest with a private
`/run/tidefs` tmpfs. The scratch path must also be visible outside the
private mount namespace for the OpenZFS file vdev.

| Input | Revision or SHA-256 |
| --- | --- |
| Timing fixture | `58638411020c624c42f844babe31c65f0a75f12e` |
| Rotated timing and routing rows | `d45667b47d0b98bf546d0a7f72dd4bb1c935d2111c26d4416e4a016222abf609` |
| Binary and fixture manifest | `88c1be4c6e8f5fc502ba5bf4b095d5b14fd2d0cee8557d633173976ac6fa6106` |
| Linux | `7.0.0-44-generic` |
| OpenZFS CLI and kernel module | `2.2.2-0ubuntu9.5`, `2.4.1-1ubuntu5.1` |


### Where data sync still spends time

The owner spent more time inside the commit before selector submission
than in any other measured phase of a dirty continued `fdatasync`.
The final Store sync still costs time, but handing off that phase alone
would leave the larger owner cost in place.

Three pairs at each client count used the same mounted workload and
binary. A diagnostic hook recorded durations at the existing phase
boundaries. The analyzer joined each file's application stages to the
matching FUSE request and successful reply, then checked that the sum of
its phases fit inside that interval. All 12 rows reopened byte-exact.

| Clients | Outcome | Calls | Mean app `fdatasync` (ms) | Validate (ms) | Commit call (ms) | Selector continuation (ms) | Root acceptance and tail (ms) | Final Store sync (ms) |
| ---: | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | Inline | 48 | 120.91 | 1.38 | 99.64 | — | — | 19.41 |
| 1 | Continued | 48 | 130.68 | 1.54 | 73.26 | 8.78 | 26.47 | 19.27 |
| 4 | Inline | 34 | 142.85 | 1.80 | 113.00 | — | — | 24.55 |
| 4 | Continued | 28 | 153.58 | 1.25 | 83.24 | 15.72 | 27.62 | 22.28 |
| 4 | Already clean, both arms | 34 | 157.83 | <0.01 | — | — | — | — |

For an inline sync the commit call includes selection and the filesystem
tail. For a continued sync it stops when the exact publication is
handed off. The selector continuation column also includes owner
rescheduling and acceptance of the Pool's result. The next column
covers filesystem root acceptance and the commit tail. The table shows
wall time per call, not CPU time or summed mount occupancy. The guest
reported 22–34% CPU steal across these instrumented write windows.

At four clients, 34 calls took the clean path in the filesystem by the
time the owner ran them. They still averaged 79.24 ms before FUSE ingress
and 78.38 ms between ingress and reply. A clean filesystem check does
not imply a fast application reply, and packing several files into one
commit does not make their queueing cost disappear.

The follow-up below splits the pre-selector commit by operation. The
final Store sync and exact recovery contract stay in place.

Run the phase branch's `compare.py` with the same `--datasync` selectors
as above, adding `--routing --phase-trace TRACE_DIR`. Pass that directory
to the same branch's `summarize_trace.py`. Do not use the traced timing
as an OpenZFS comparison.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Phase experiment and join | `1b2515b45375e3828d43ea35bd319d41efbda9d4` |
| Twelve mounted rows and phase summaries | `9b0a12abc54df428d951881b8fa55ed8b499b76419ac60f50486039873e28218` |
| Raw trace archive | `20a27af02d5809abd50b0be542c7dd10c3e12df2c9c4fbfd816c14f2c22aa6fa` |
| Binary and fixture manifest | `0a370f9e247f0824e8cd99e7c91e61c258731c6917c38eb3b8a71da0091aaca6` |


### Inside the pre-selector commit

Pool checkpoint preparation took 22–33 ms per dirty continued call.
Root and reclaim input preparation was the next largest window at
16–29 ms. Moving the selector or final Store barrier alone leaves both
costs in place.

Three new diagnostic pairs at each client count used the same mounted
workload. The analyzer checked that the disjoint subphases fit inside the
commit and joined each call to the application, FUSE request and reply.
All 12 rows reopened byte-exact. The table covers dirty calls that used
the continuation. It does not include clean calls or compare throughput.

| Clients | Dirty continued calls | Mean pre-selector commit (ms) | Body and intent drain (ms) | Allocator and legacy reclaim (ms) | Stage transaction (ms) | Persist transaction metadata (ms) | Root and reclaim inputs (ms) | Pool checkpoint prepare (ms) |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | 48 | 50.75 | <0.01 | 0.04 | 3.38 | 6.22 | 16.38 | 22.42 |
| 4 | 30 | 78.32 | <0.01 | 0.04 | 6.91 | 8.06 | 28.66 | 33.48 |

These wall windows include scheduling and storage waits. Guest CPU
steal ranged from 22.5% to 33.0%. The body phase starts after the mounted
data-sync path has flushed the selected file. Its low cost here does
not imply that foreground WRITE or other layouts have cheap body drain.

The root-input code prepares reclaim state and can persist a small legacy
queue separately before the checkpoint. The existing checkpoint-only
reclaim path can instead publish pages and their index with the typed
root. The follow-up below compares both routes on the historical hosted
carrier. Keep the existing dependency and selector ordering.

To reproduce, use the pre-selector experiment and the same
`compare.py --datasync --routing --phase-trace TRACE_DIR` procedure.
The analyzer reports the nested windows under `commit_detail`.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Pre-selector experiment and join | `051a0b8114fa68c4a37779798faba98d4ffef187` |
| Twelve mounted rows and phase summaries | `64fcaaf562fe1c97b912005396122af1da88f2a73181dd0c9ff03419833e93cc` |
| Raw trace archive | `31367552f95d9d4b11aa37fc5b4f1ddd1b799cce9cd3d9bb74799ac2abf1c422` |
| Binary and fixture manifest | `55a7da6e98f959d1c578157bd77f21924e4f6a845189f596d983697bb9177f6a` |


### Joint reclaim on the historical hosted carrier

The historical hosted carrier used a separate inline reclaim write on
every measured dirty continued call in the control. Enabling the
checkpoint-only route sent paged reclaim state with the typed root on
every dirty continued call instead. This is a comparison on the same
historical carrier, not a proposal to change `master`. Current `master`
already uses checkpoint-only reclaim when its canonical reclaim guard
passes. See [current combined preparation](CURRENT-PREPUBLICATION.md)
for the ordinary carrier and its separate qualification.

Three diagnostic pairs at one and four clients reused the mounted
`fdatasync` workload. All 12 rows reopened byte-exact. At one client,
every control call made three owner `fsync` and eight owner `fdatasync`
member calls between FUSE ingress and the first worker selector. On the
joint route, 45 of 48 calls made two and four respectively. The other
three made no `fsync` and two `fdatasync` calls. These counts describe
syscalls, not physical flushes. Traces recorded 464–3,614 encoded queue
bytes per control call and 558–2,818 per joint call. These are queue
payload sizes, not total append or readback bytes.

| Clients | Route | Dirty calls | Mean pre-selector commit (ms) | Root and reclaim inputs (ms) | Pool checkpoint prepare (ms) |
| ---: | --- | ---: | ---: | ---: | ---: |
| 1 | Separate inline | 48 | 109.22 | 34.76 | 42.68 |
| 1 | Paged with root | 48 | 231.21 | 145.69 | 57.36 |
| 4 | Separate inline | 28 | 110.73 | 33.95 | 45.88 |
| 4 | Paged with root | 30 | 269.27 | 167.75 | 67.74 |

The joint route did not lower the measured wall time. These instrumented
windows include scheduling and storage waits. Guest CPU steal was
30.6–37.5%. The evidence locates the increase in the root-input window;
it does not assign that increase to a specific read, encoder, or scheduler
wait. Do not extrapolate it to current `master` or repeat the historical
split comparison as a performance gate.

For each route, killing the worker before the first selector returned
`EIO` on the original data sync and on retry after provider replacement.
Read-only reopen recovered both empty predecessors and the exact guard.
After acknowledgement and an owner kill without export, read-only
reopen recovered both exact bodies and the guard. On each reopen the
CLI reported matching logical and accounted physical usage: 262,144
bytes before selection, 327,740 bytes after acknowledgement, and zero
reservation in both cases. These cuts did not enumerate queue entries,
measure compaction debt, or simulate physical power loss. Rocq checked
the existing model of queue selection and exact page admission. No
runtime change was promoted.

Run the experiment's existing trace procedure with `--defer-datasync`
on both arms and `TIDEFS_TEST_HOSTED_JOINT_RECLAIM=1` only on the joint
arm. In the existing mounted selector runner, use the data and data-loss
rows with `TIDEFS_TEST_HOSTED_RECLAIM_ACCOUNTING=1` for the counter checks.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Historical comparison and accounting fixture | `b4e4e46e1ad69fe2a08fad8a97de855cbdaf9c76` |
| Existing canonical reclaim guard | `83f6647cb91ade90bcd8f55301b63000254c6ec7` |
| Twelve diagnostic rows | `bfe38a7e63a9109f30ee237047e765542f3667d360b44c38dfc7580fa66f7801` |
| Raw trace archive | `6768af06e4f08b4aa94812a052c09d4348a4896165d31999c9a6a6f89624bc41` |
| Four process-loss and acknowledgement arms | `502de7bb8a929a3c4ba48f934bde5c07525a93dbd3f4b5ded7e3506fe922975e` |
| Cut binary and fixture manifest | `98bf4c6f2fa964f0bd648161a030b61a0ac50ac71f6f7cf5ea4493a47c2e5882` |
| Rocq compile and kernel check | `ea52d35b58f6a714c42aadcd64fd4e266673576c50309e644a6c6cccb1a78b53` |

## Compare the singleton checkpoint inside its readback buffer

The shared singleton prepare already authenticates the append prefix
before selection. The trial compares the root in that buffer instead of
copying it into a new vector. It requires the current indexed root at the
birth immediately before the prepared receipt and an untransformed frame.
It retains the configured read checksum, exact byte comparison, and
independent receipt and selector observations. If the buffer does not
contain that frame, the publisher uses the existing device read. This
saves an allocation and copy where the check is admitted; it removes no
barrier and adds no worker.

Six focused Linux tests passed, including wrong birth, wrong bytes,
missing buffer and injected prefix-read failure. On a failed prefix read,
the previous root was still selected after read-only reopen. Rocq checked
that the modeled borrowed comparison agrees with the copy when admitted
and that a successful comparison requires the exact verified bytes. The
proof does not establish Rust correspondence or media durability.

Both TideFS builds passed 24 file syncs in the traced four-client workload
and recovered every file and guard after killing the owner without export.
That trace counts selector writes; it does not count how many mounted
calls used the borrowed comparison. The separate mounted inventory fault
fixture stopped before injection: the kernel refused the loop device lock
on the unchanged control. Treat that gate as unrun, not passed.

The timing workload used 16 ordinary 64 KiB writes into precreated files,
with per-file `fsync()` and close, a directory sync, and two byte-exact
1 MiB read passes after read-only reopen. All 18 untraced rows passed on
the same disposable ext4 backing. Each cell below is the median of three
interleaved runs. Guest CPU steal ranged from 24.2% to 37.9%. At four
clients the candidate was both faster and slower than the parent across
rounds. Its one-client p95 worsened. Keep the candidate off `master`:
these runs do not establish a repeatable benefit or close the OpenZFS gap.

| Clients | TideFS parent MiB/s / p95 ms | TideFS trial MiB/s / p95 ms | OpenZFS MiB/s / p95 ms |
| ---: | ---: | ---: | ---: |
| 1 | 0.888 / 226.404 | 1.208 / 233.740 | 4.679 / 80.412 |
| 4 | 1.421 / 292.792 | 3.282 / 125.342 | 23.054 / 12.241 |

| Evidence | Revision or SHA-256 |
| --- | --- |
| Unchanged control | `74af2ffab7c83972d448564fa4e6abdf2d272969` |
| Trial and model | `b904edd824037ff64fb216ed0c3c986c0502a87e` |
| Matched timing | `187f4472ac1a10791cc00f7027bdd13d87bfa5aa428301a3aa946ab99a9594df` |
| Timing runner using stock `pool import` and the scratch mount | `1438129cb5ad75a5df62b0e6c7812edc174566d653db4154fae0512a5281aaa1` |
| Mounted selector and process-cut log, with subsequent setup refusal | `383f5f4d8d9911458f67be98de19730981e6145e04603f5d90acb92093a59e81` |
| Binary and mounted fixture manifest | `83eaf8743d04908e5484b6cc357e405562b8a68078838700e41f4764115b74ea` |
| Focused Linux tests | `b98b82ed0baf3538af2cb55c7584d824f07d88180980053de4550e5b8a873d2a` |
| Rocq compile and kernel check | `f2dca3400756c62a6715283abc29a7cbc9706ee5c2997af1d03b17b15ef9a584` |
| Guest software | Linux `7.0.0-44-generic`; OpenZFS userspace `2.2.2-0ubuntu9.5`, module `2.4.1-1ubuntu5.1` |

## Serve direct ranges while an ordinary file sync waits

The disposable singleton trial parks the original FUSE `fsync()` reply
while a shared WRITE worker transfers its prepared prefix. A separate
shared READ worker serves a clean `O_DIRECT` handle on the same mount.
The test holds WRITE after the prepared witness changes. Both normal
selectors remain at the predecessor until release.

| Direct reply | Chunks | Member preads | Member bytes |
| ---: | ---: | ---: | ---: |
| 4 KiB | 1 | 4 | 132,682 |
| 64 KiB | 1 | 4 | 132,682 |
| 128 KiB | 1 | 4 | 132,682 |
| 128 KiB crossing a boundary | 2 | 6 | 264,515 |

The reader checks the manifest, exact placement receipts and full chunks
before returning any bytes. Corrupting or stalling the second chunk
returned `EIO` without a partial reply. During the stalled READ, releasing
WRITE alone did not publish the prefix. The original WRITE completed after
the reader released its pin. Cold read-only reopens matched the live and
snapshot bytes. The table counts member bytes, not storage-device traffic
or end-to-end performance. Small requests still fetch a full chunk.

### Share READ capacity after a retained view is withdrawn

The test uses two owner processes, separate members, and distinct guard
contents. It opens Pool B's handle and renames the guard before reading.
The idle receiver can capture the current clean inode under a nonblocking
owner turn after withdrawal. It cannot do so from a pending or fenced
publication. With one READ worker held on Pool A, B kept a pending result
file and did no worker member I/O until release. The same worker served
both Pools. With two workers in the same service, B returned its exact
128 KiB on a different worker before A was released. Two trials per
width passed, including cold reopens and the pre-rename snapshot. The
predecessor returned the correct B bytes through the owner but failed the
shared-route assertion.

Keep this runtime experimental. The test covers pre-opened, aligned,
plain direct reads and scoped ordinary sync on raw singletons. It does
not qualify general buffered reads, write ingress, deployment policy, or
matched OpenZFS performance.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Experimental runtime | `2608cc504c136605c6c3786a254c7946224f4bc8` |
| Trial and READ/WRITE worker binaries | `f8a1ea37181c95ecf792a63e203005605c64aa52a27cbab05813ff7a166523a1` / `02412fa0bfd34aa9cc1417db7ebcdc8767bd332f5065c92be8c9b818e961056d` |
| Mounted range and byte counts | `399f8beac6d1dfb6210ba2d14e3b6ac8d22f1145f499495e9203449847552508` |
| Release build, second-chunk faults and WRITE control | `59c1702ae27ae8311278c1da7c2080481608ccc2791e2369c09e581c7a598581` |
| Four withdrawal trials | `32c3ca2d5ad2e9423239260ba31d4b1c4eb6883e083b32ad30a731c1b9077d4f` |
| Predecessor route failure | `29e8caf6dc36e4b34a87c0fe3046b70b8d5079f8045f2b9d61de612fefdbcb92` |
| Checked model of the crossing reply | `5e853e361e373d204ec57eb576d182f8bf436c25107a9200ccf43d7bfc416f26` |

### Compare unheld mixed operations with OpenZFS

The hosted carrier missed the performance gate. It completed fewer edits
per second than the same TideFS binary with hosting disabled in all four
serial rounds. In the four-client run it returned `EBUSY` to a concurrent
`fsync()`; both TideFS controls and OpenZFS completed. Keep the hosted
runtime off `master`.

Each arm used a fresh 768 MiB disposable regular-file member on the same
Linux VM. Clients overwrote 128 KiB in each of twelve precreated files,
synced that file, and read a disjoint guard. The direct read was 4 KiB,
128 KiB aligned to a record, or 128 KiB crossing a record boundary. Each
finished arm verified all files and the retained snapshot after export
and reopen. The timed arms ran without holds and with no tracing. They
did not overlap reads with the group's syncs; the hold tests above cover
that behavior separately. Guest CPU steal ranged from 30.79% to 38.20%
in the serial runs. The timings do not isolate transport or barrier cost.

| Arm | Serial edits/s | Serial fsync median / p95 (ms) | Four-client edits/s |
| --- | ---: | ---: | ---: |
| Stock TideFS | 4.00 | 162.84 / 396.07 | 6.54 |
| Trial binary, hosting disabled | 6.55 | 103.79 / 273.60 | 8.60 |
| Trial binary, hosted READ and WRITE | 5.81 | 105.74 / 369.06 | `EBUSY` |
| OpenZFS | 33.26 | 13.33 / 124.22 | 52.52 |

Serial columns report the median across four rotated rounds, including
for each run's p95. The four-client column is a single screening run, not
a scaling estimate. Separate route checks observed shared TideFS WRITE
transfer and 28 READ-worker preads for six requests. OpenZFS used 128 KiB
records, `primarycache=metadata`, compression off, and `sync=standard`.
Its kernel per-Pool direct-read counters advanced on all three ranges
even though the older userspace program did not know the `direct`
property. The 4 KiB request also advanced the ARC-read counter. This
compares the same mounted operations on file backing, not identical
internal cache paths or native block-device performance. The stock CLI
refused the preliminary loop-backed setup before any timed operation.

The next [writeback milestone](../../../docs/design/transaction-writeback.md#seal-the-ready-prefix-without-waiting-for-a-peer)
must hold an admitted sync behind the active publisher without changing
its durability contract or returning `EBUSY`. Test acknowledgements and
recovery before retrying performance; do not make the benchmark retry a
rejected request or count work that has not synced.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Stock TideFS | `aa03baef3b0a64b410aae5b08292f17775c958ce` |
| Trial with hosting on and off | `2608cc504c136605c6c3786a254c7946224f4bc8` |
| Route checks | `f5b67fe17a5206641ebb48973f0c77051273b56d68ea26b7cd224ba8c3b5f638` |
| Sixteen serial rows | `c8d88d805807b14a6244562c4a6cccd9fc23182335088f825effc816669052ba` |
| Four-client screening | `8f51397596d1f3e784017fde9d8973240d7da6cf5c98ed3c4cf2e470c1587586` |
| Guest software | Linux `7.0.0-44-generic`; OpenZFS userland `2.2.2-0ubuntu9.5`, module `2.4.1-1ubuntu5.1` |

### Queue original sync requests behind the active publisher

The predecessor returned `EBUSY` to a second `fsync()` while the first
worker transfer was held. The trial retained the original sync replies in
a bounded receiver queue. It takes the dirty boundary only when the
request reaches the head. Deferred close and sync requests use the same
order. The Pool still has one publisher.

Four callers wrote before the first sync began. The three successor
syncs did not answer during the hold, and a disjoint 4 KiB read returned
on the READ worker while both normal selectors remained unchanged.
After release, all four syncs succeeded and a cold reopen matched the
live files and snapshots. The first publication can cover already
accepted writes on other files; the test does not require one selector
advance per sync.

Killing the held WRITE worker returned `EIO` to the active and queued
callers. Killing the owner before reopening preserved the old files.
Interrupting just the waiting sync returned `EINTR` without aborting the
publisher or submitting another transfer. The interrupted caller's
already accepted write recovered from the first publication. Interrupting
a sync reply does not roll back an earlier write.

The unchanged four-client benchmark got through the first group of
syncs but returned `EBUSY` in `pread()`. The prototype has one parked
READ per receiver. Keep it off `master`. Qualify concurrent direct READ
admission and its pin limits before treating the mixed workload as a
performance result.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Trial runtime | `e4ea4f5bd0e3b1f612d761a9c9bcde369b72db37` |
| Predecessor held-transfer refusal | `04440945ad66cf7aad314bfcca2d9ddd2de8de0302928aafa5575334aaa0731f` |
| Four callers, interruption and worker loss | `d7e96521d5356c3621e7f379d6d039cd827be459eda2b3c073e36249db5980d0` |
| Mixed benchmark | `f14227bb8d587ae322869a061c416a78d5787156e764cb80058227e6ca1d916c` |
| Checked model of bounded FIFO admission | `5f405406e89e9f0c5e1b807dc136e294cce778fd6342ed6bf31f7673ff129611` |

### Retain direct READ replies behind one active member pin

With the publisher idle, the trial keeps qualifying direct READ replies
in the receiver's bounded queue. Waiting requests own no raw member pins.
The receiver rechecks the exact open handle before posting each request.
A queued READ retains its deadline when it starts; cancellation and
expiry do not start member I/O for that request.

On one disposable Linux mount, holding an actual worker transfer kept
three more 4 KiB requests pending. The predecessor returned `EBUSY`.
The trial served all four requests after release. Interrupting one
queued request returned `EINTR` and skipped its transfer. Expiring all
four returned `EIO` and left only the initial request's worker reads
in the trace. Cold reopens matched the live and snapshot bytes. The
four-sync hold test also passed. This still runs one READ at a time
per receiver; it does not qualify same-mount READ parallelism.

Keep the runtime experimental. Three of four rotated hosted runs
completed the four-client mixed workload; all twelve control runs
completed. One hosted run stopped at a client barrier without exposing
the original error. An earlier uninstrumented run returned `EIO` from
`pread()`; its cause remains unknown. More hosted runs completed, but
they do not clear those failures. OpenZFS completed more edits per second
in each paired round with a successful hosted result.

A separate held-READ test reproduced `EBUSY` from an ordinary writable
`open()` on a known file. The same open succeeded after the READ drained.
The experiment's broad request guard remains a barrier between a read
and the next write cycle. The test does not attribute the earlier
barrier failure or read error to that guard.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Trial runtime | `29d8d739fe253840ecfdc5faaaddd0ff37960c62` |
| Held READ predecessor | `8db5ed5ff7c181e4174d2e427f5ded680bcd29a361da667669c4e53d244e60aa` |
| Mounted queued READ, interruption, expiry and sync regression | `1af518cc85fcf18982baf23f8262e928e35d28ddbd45366bbf382843acbd57e5` |
| Checked model of waiting without a pin | `196d68a348279fcc051ddfda4970adf42ab4d78aaad613e52a854af02df64250` |
| Uninstrumented mixed run with read error | `dce70211b6cd05a1b705b39c46f939770e16ff993ff6f093830202bd9aa3e30e` |
| Rotated mixed runs | `0bebcf558f29ad336e81ed04d83f3f7d9307e95fbc539f6c1115f950f7a96e59` |
| Ordinary open during and after held READ | `61de55c80ba8e8b96d9272fe9dd78ed912648f535dd719981767a68bc4865f80` |

### Open existing files during a READ pin

On the local noatime trial, the receiver admits lookup, getattr, and
non-truncating opens of existing files during a held READ. It uses the
normal permission and handle registration paths. This exception does
not apply while a WRITE publication is pending.

The preceding trial refused the first stat with `EBUSY`. With the new
guard, stat of an unwarmed path, writable open, and fstat completed while
the worker held a payload read. A write through that handle, a truncate on
open, and a create all returned `EBUSY`. Neither selector nor the witness
changed during the hold. After the read drained, the same handle accepted
and synced the write. A cold reopen found the edit, and the snapshot
retained the original bytes. The prepared-WRITE hold still refused
ordinary namespace and handle admission. The queued READ interruption
and expiry tests also passed.

This removes a refusal at open, not at write. The ordinary write path
can commit previously admitted data to obtain credit or conversion
capacity. Do not let that path run against a held pin on the assumption
that it only changes memory. A successor needs either an explicit
nonpublishing admission step or a bounded wait that retains the original
payload and reply. Any retained request must recheck the handle and
respect cancellation, and no success may precede authoritative acceptance.

Four hosted-only screens and all sixteen arms of a four-round rotated
mixed run completed byte-exact. The hosted arm varied from 5.1 to 15.5
edits/s. OpenZFS ranged from 28.3 to 97.5 edits/s and led each paired
round. The same-binary local path led the hosted path in three rounds.
Guest steal varied from 33% to 43%. These results do not explain the
earlier `pread()` error or establish a speedup. Keep the runtime private.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Trial runtime | `dc40df15f483aca71356030a4c60a300dfbffbc0` |
| Checked admission model | `85b38d40d20b0a25d9c53e289130c2cd8268593d98baf27d231fdc2a88f8b479` |
| Predecessor stat refusal | `5664d8989a9e616b225d6cd8e5477f39c76759a438d41488daf609870beabf32` |
| Mounted transition and regressions | `d3a440d1a64d3174379c384d22f29a9ac8d2911ef85bde3fd7a894718211a8ea` |
| Hosted-only mixed runs | `995b054fd938d11dccc47ddb65a9820fe9ea14f39aa1eb3d482f7e447a1308e4` |
| Rotated mixed runs | `b9b847524a931d45d7697c65f61f77fdf6fe3788fdd178ec80417a2da76d0733` |

### Ingest a first buffered overwrite during a READ pin

The trial admits a first bounded overwrite to another clean inode on
the same mount while the READ worker holds a raw member pin. The Pool
owner reserves the same dirty bytes, operations, and physical claim as
for an ordinary buffered write. It refuses to ingest if that turn
needs a selecting credit retry, an unwritten-grant conversion, or a
threshold flush. The scope excludes append, extension, synchronous
writes, and kernel page writeback. It does not run WRITE preparation
on a new executor.

The predecessor returned `EBUSY` to a mounted 4 KiB `pwrite()`. The
trial returned the full byte count before release, with both normal
selectors and the witness unchanged. A write to the pinned inode and a
second write to the now-dirty inode did not enter this path. After release,
the original handle synced the new bytes; a cold reopen found those
bytes and the snapshot retained the predecessor. In a separate run,
killing the owner after `pwrite()` and before `fsync()` recovered the
exact predecessor. READ interruption, expiry, and the four-sync hold
also passed.

This path still admits bytes under the Pool owner. A cold write can
read the committed layout there to price its claim. The mounted test
shows that acceptance need not move the durable selector; it does not
remove the synchronous layout read or prove that normal WRITE runs
through the host pool. Measure that read and move preparation away from
the receiver before promoting the runtime.

All sixteen runs in the rotated four-client comparison verified exact
contents. Hosted TideFS completed 6.1–15.6 edits/s. OpenZFS completed
26.2–108.8 edits/s and led each paired round. The stock and same-binary
local controls each won two rounds against the hosted path. The earlier
intermittent read error remains unexplained. Keep this runtime private.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Trial runtime | `626a014b3b2e407e26c9b0b632f0ffc1c2d43fe0` |
| Checked model | `1632f8fa7fdd4ecd584ff32542d5e3d15e3e0039b7c702d6ac72d091066cc021` |
| Predecessor mounted refusal | `5938eae25ba23c6e681d7f9824e7fd71716d26e764701bd25994fde298690868` |
| Mounted transition, kill before fsync, and regressions | `f5a227fd57e4968944bdf0d6153f2e188e852c855c0dfae8ad93eab5ad2df327` |
| Rotated mixed runs | `f86cbe25edae6dae08f78b64a016e47d0b73148e6888776680975b0ef77058d3` |

### Move cold write layout reads off the receiver

A 4 KiB overwrite of a cold file in the preceding trial read its
committed manifest on the FUSE receiver. Holding that member read
stalled a `stat()` of another file on the same mount. Both calls
completed after release, and the edited file and snapshot were exact
on cold reopen.

The follow-up posted the bounded manifest and receipt to the existing
host READ service. The mounted trace put the held manifest read on a
`tidefs-read-*` thread. The `stat()` finished before release.
The original `pwrite()` completed after the Pool checked the returned
layout against the live identity. Neither selector nor the witness
changed before `fsync()`. The edit survived a cold reopen, and the
snapshot kept the original bytes. Interrupted, expired, corrupt, and
lost-worker variants returned errors and kept the old contents.

Keep this runtime private. Each of four hosted rounds returned
`EBUSY` to at least one `pwrite()` in the mixed comparison. All twelve
control runs completed byte-exact. The prototype treats a pending
layout read as a mount-wide guard and refuses another ordinary write.
It improves progress for `stat()` under a held worker but does not
establish ordinary write concurrency or matched performance. Give
pending preparation its own bounded admission instead of making it a
publication boundary. Preserve the earlier unexplained `pread()` error
as a separate finding.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Trial runtime | `891ace4c3cd8561a6441b6e52db09b0ecae36be7` |
| Checked rejoin model | `4f3dc9274e832976cdb0d64e096f23bf8896a4b27c6fc97c8762d31033dc01ae` |
| Held receiver read | `c7b7b7566d3d31f69ed315e36d74338ea6082fb7e47d10af494b0daaca3161cf` |
| Held worker read | `acf5b98f5e597a6d481286d313ca0557b991051c6463ff861a498684f72d00ec` |
| Interrupted, expired, and corrupted dependency rows | `0b5f94769f89eb31f1d91175844aa8954170cc58b4a960ae980e13fd2fe65174` |
| Lost-worker row | `75df7c28d1192b6f2f11699cb3614b0f9d0abe9f9f6e81c288aa5138aed805fb` |
| Ordered sync and READ lifetime regressions | `349405e193f7ee03532432f62a822a8ff601d0ab3c7b60c2060a2a0cce80bd4d` |
| Rotated mixed runs | `94faf08b15fc4380b5acb42d7b9752fcf9b621ffbc6e0466e39aee4fa31e2e98` |

### Retain writes behind an active layout read

The trial retains eligible original writes in the receiver's bounded
queue while one layout read is active. Each waiting request keeps its
payload, handle identity, reply, and deadline. It takes no member pin
until dispatch. The queue shares its eight waiting slots with direct
reads and syncs. One active layout read and one Pool publisher remain.

With the first layout transfer held, the predecessor returned `EBUSY`
to another `pwrite()`. The trial kept all four requests pending, then
completed them after release. Both selectors and the witness stayed
unchanged until sync. Interrupting one queued request returned `EINTR`;
it started no member read. When all four expired, only the first
request's two reads reached the worker. Cold reopens verified the
expected edits and snapshots in all three cases. The four-sync
publication test also passed.

All sixteen runs in the rotated four-client comparison verified exact
contents. Hosted TideFS completed 11.6–44.8 edits/s. The same-binary
local path and OpenZFS beat hosted TideFS in each paired round.
OpenZFS completed 37.4–214.1 edits/s. Keep the runtime private. This
queue removes the observed refusals in this workload but still serves
one layout dependency at a time. It does not route ordinary write
preparation through the shared WRITE pool or establish a speedup.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Trial runtime | `55d7c96b21dfdb7bcc1d99099cdae3b3dca29c1d` |
| Checked queue model | `62671aac3951f6ea974c37a435ca6a09b452b7cd69f084c864c3d09100a36558` |
| Predecessor mounted refusal | `3f642787ae983af3d0b932b383aaf0713c87d5c4a127ed643439f848ccaf65db` |
| Mounted queue, interruption, expiry, and sync regression | `f1af50e24edba1c04130c709fcd39490eaeeab0bf746e4094a0a098de20af2ec` |
| Rotated mixed runs | `06dd1baaa35f8d14baefbccae3ff493aac8c2b0bd45158cc12af91455de5fb76` |

### Share one WRITE lane between body preparation and append

The disposable service accepts one complete 128 KiB body on the same
workers that perform funded append transfers. The preparation handler
receives two memory descriptors and no member or import descriptor.
It runs the filesystem content codec. For an uncompressed body, the
result refers to the original input instead of returning another copy.
The caller checks the output against the original bytes before use.

On Linux, two workers let an LZ4 preparation finish while the other
worker held a Zstd request. Both results matched the local encoder.
The client rejected an altered compressed result. A mounted test then
held the codec request while an ordinary `fsync()` needed a funded
append. With one worker, the sync and both normal selectors waited.
With two, the sync completed and the normal selectors advanced before
the test released the codec request. Both runs recovered the exact
synced edit and the original snapshot on cold reopen.

The codec request came from a disposable client. The mounted
`pwrite()` still used the preceding admission path. This tests that
codec work and mounted append draw from the same WRITE capacity; it
does not show ordinary mounted body preparation, cross-Pool fairness,
or an end-to-end speedup. Keep the transport experimental until it
carries the original write through verified owner rejoin.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Trial transport | `2158c947f6c69a6197fc7fa9e3a22ed826c9459f` |
| Disposable consumer | `74cae3ef636867bf4b8c845e6e773a9059992012` |
| Checked authority model | `7387aa790bc932be90027bbf43f82b13682a921a289f6f8eaa9bb16366609f96` |
| Linux mounted width control | `951f69d027b3cc5167b0d97faf961307745ed3368c1c8641e638d28c261e2e33` |

### Prepare a mounted overwrite on the shared WRITE lane

The trial posts a nonzero, aligned 128 KiB buffered overwrite on an
existing file with compression enabled. The worker has no member access.
The receiver verifies its result against the original bytes. The Pool
checks the live file version and layout before normal buffered admission.
The buffer keeps the prepared frame for that version. Ordinary sync
still controls placement and publication.

A held worker received a real mounted `pwrite()`. A disjoint `pwrite()`
and its `fsync()` finished before release. Both normal selectors moved
on the peer sync, and a read still returned the held file's old bytes.
The lone writer also completed after release without a peer. An
interrupt returned `EINTR`; a hold past the deadline returned `EIO`.
Cold reopens verified the expected file contents and original snapshots.
The conflicting same-inode syscall in the expiry test finished after
the held write expired. That case did not exercise stale-version rejoin.

All 16 runs of the rotated single-client test verified exact contents.
The test used 128 KiB records, Zstd level 3, identical compressible edits,
and a sync after each edit. The trial reached 6.8–16.7 edits/s, versus
14.7–54.9 for OpenZFS. OpenZFS led each paired round. The trial beat the
same-binary hosted control with body preparation disabled only in the
first round. The guest reported 19.8–38.9% CPU steal. The tested OpenZFS
build has no `direct` property, so this is not a native direct-read
comparison. Keep the runtime private. This test does not qualify
production admission, cross-Pool fairness, or a performance improvement.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Trial runtime | `4e16d12cf5036fd6a1f99e0397d0f1ab4578947d` |
| Checked rejoin model | `a1fb98cdca478aee777a0456eac4da1ec114b844a49b691c5f71ce1529936547` |
| Mounted write, peer sync, interrupt, expiry, and sync regression | `181ba0c08d2bb601dbf965688c08f9c646d1b92574eb3ed7811ea6c5dcc176c0` |
| Rotated compressed workload | `30e1826e6c3839d38a0e660e9ed7085858d771e543bb2593bb4bc4ecb20fdd64` |

### Retire WRITE custody independently of the caller reply

A mounted negative control refused local re-encoding of the exact test
payload. With shared preparation disabled, `fsync()` returned `EIO`
before the selectors or witness changed. With shared preparation
enabled, sync passed under the same restriction. A cold reopen verified
the edited file and the original snapshot. This establishes that this
sync consumed the prepared frame. The owner still verifies compressed
output and reads the layout.

The trial separates the caller's reply socket from a pipe whose writer
stays with the worker until it drops both images. On interrupt, timeout,
or reply loss, the owner can answer the caller while retaining the
transport slot and its byte charge. Socket EOF alone cannot release
that charge.

The mounted test held both workers. The worker trace showed that a
third write used the existing local path while both slots were occupied.
After retirement, the trace showed a new post. The test exercised
interrupt, reply loss while the worker was still alive, and worker
death followed by restart. Cold reopens verified the expected edits
and original snapshots. This evidence covers a live receiver and one
Pool. It does not cover owner restart, host-wide fairness, or a new
performance result.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Trial custody runtime | `44a44f4c9ff5ae36ade3cd6a9f89c56098c60f38` |
| Disposable worker with post trace | `10c20195fe1450c27c17016ffa2603661cb75f58` |
| Checked slot model | `b2e82e8125d8d43acb937204aab3dae704d222c75827b8dc6eb0b61be7e162c4` |
| Mounted custody and encoding controls | `cd5040d7719b6f46f6f5c52364d220ef6831845ede9457d20c35d2b97ebe0353` |

### Reuse the selected layout at sync

The Pool owner retains the authenticated chunk table from write
admission when it fits the cache budget. On sync, the owner checks the
file version, size, and exact raw payload and receipt locations before
using the table. A miss takes the existing checked read path. The
retained table holds no member pin.

The mounted test refused a second layout read for the edited inode.
With reuse disabled, `fsync()` returned `EIO` and left the selectors
and witness unchanged. With reuse enabled, sync passed under the
same restriction. Cold reopen verified the edited file and the
original snapshot. The admission read still runs on the receiver.

All 16 runs of the rotated two-client test verified exact contents.
With reuse, TideFS reached 8.2–15.8 edits/s and beat the same-binary
hosted control in one of four rounds. OpenZFS reached 20.9–67.4 edits/s
and beat the reuse trial in all four paired rounds. Guest CPU steal
ranged from 28.4% to 41.5%. The test establishes one avoided layout
read for the mounted case; it does not establish a speedup. Keep the
runtime private.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Trial layout reuse | `736b57a6636043f5888bf109b5efbaa7993a2f6c` |
| Mounted read-refusal control | `34187ac5cd39231316bb700d59e6045cf8ac14c0` |
| Checked layout identity model | `79834fe086224b29f7ff6d5dd220e1f2b0387dbac5640a01b30382494ff08b5b` |
| Mounted control and cold reopen | `4196a64e2650a5f985e6471fc63e13b18e5b5ff2a00597cc7ac9d31fb25e9067` |
| Rotated two-client runs | `6b2a526389cf787429c6be96faa5d9425e82abbdcf05f070c1304ec071d0214d` |

### Attribute the mounted write and sync phases

Publication took longer than preparing or transferring the payload in
this compressed 128 KiB overwrite workload. Three rotated pairs at
each client count compared the same hosted binary with layout reuse on
and off. All 12 instrumented runs verified exact file and snapshot
contents. The timed interval excludes seeding, export, and verification.

| Phase with layout reuse | One client, ms | Two clients, ms |
| --- | ---: | ---: |
| Worker codec | 0.12–0.19 | 0.13–0.15 |
| Receiver wait after posting the body | 0.50–1.25 | 0.85–0.90 |
| Owner output verification | 0.21–0.24 | 0.20–0.24 |
| Owner layout quote | 0.05–0.09 | 0.05–0.06 |
| Worker append | 0.09–0.14 | 0.10–0.11 |
| Start the selecting commit | 7.09–8.79 | 14.85–17.25 |
| Wait for and finish the posted commit | 7.79–31.70 | 8.15–8.42 |

The table shows ranges of per-run medians in elapsed wall time. Some
phases overlap or contain others. The two-client runs already shared
one root selection per pair: six selections for 12 edits with reuse
on or off. The selector count does not explain the remaining startup
cost. Break down the work before the append and measure ordered
barriers and readback after it before changing publication.

All 16 runs in a separate two-client rotation with timing disabled
verified exact contents. OpenZFS beat the reuse trial in all four
paired rounds. The trace is diagnostic; it does not establish a
throughput gain or a CPU-cost breakdown.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Private timing source | `b2a74406ca856bacb6445738f85cbd04bb9a96da` |
| Instrumented one- and two-client runs | `5f95e211049a96a073cc93a2ff8cdb8a8b5b14941be2d5f8e2ea107763ca1e29` |
| Timing-disabled two-client rotation | `0916cb7a9608fe2e23b14fa2a020e33740bc789df05be87647bfb59be4b60ae5` |

### Separate checkpoint startup and reclaim verification

A finer trace split commit startup on the same compressed overwrite
workload. Each batch used three rotated pairs per client count, with
layout reuse on or off. All 24 instrumented runs verified the exact
files and original snapshots. The trace did not change admission,
barrier order, or recovery.

| Startup phase, layout reuse on | One client, ms | Two clients, ms |
| --- | ---: | ---: |
| Flush remaining dirty buffers | <0.003 | 7.07–15.64 |
| Build and validate filesystem successor metadata | 1.92–2.25 | 3.94–27.89 |
| Verify the selected reclaim pages | 3.33–4.53 | 3.78–27.49 |
| Encode the replacement reclaim queue | 0.05–0.07 | 0.05–0.07 |

These are ranges of per-run wall-time medians from the finer trace.
CPU steal ranged from 20.3% to 37.3%; the high endpoints are not stable
cost estimates. Each two-client run entered the final dirty-buffer
flush with one peer buffer for each of its six selections. Across
those selections the owner checked 661–686 selected reclaim pages per
run, including unchanged pages. In that run family, it also made 12
calls through the traced raw `fdatasync` helper. That count excludes
other sync paths and does not show that either barrier is redundant.

Target the peer materialization and selected-page verification before
changing reclaim encoding or waiting for more writers. Any successor
must detect damage in an unchanged reclaim page before it can move
publication. No timing-disabled performance result is claimed here.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Private checkpoint timing source | `4cdafc7ad980858ec15e663cea376794ae9c66dd` |
| Private reclaim timing source | `1b46ebccd083af4af0a05772a08935653dbc1b17` |
| Checkpoint phase rotation | `6acc1b4944092854b95967abae407736b812554d06d011daaaf21f16ab182c97` |
| Rotation with selected-page counts | `4715677cfdd5401b9fd1e40d3d55b8c5f20cc3ef379f819a190f1b136e371ea7` |

### Reject the synchronous hosted reclaim read

The shared READ workers read selected reclaim pages in bounded
batches. For each page, a worker returned the receipt, the page, and
the receipt again. The owner checked the raw frames, placement digest,
and current record locations against the selected index. It still
waited for the worker while holding the publication path.

All 12 instrumented runs verified the exact files and snapshots.
With two clients, each run sent 17 batches for six selections. The
median per-commit verification time was 5.7–7.4 ms with the worker and
3.5–4.2 ms with local verification. Both arms retained the write
layout. With tracing disabled, all 16 runs verified exact contents.
The worker trial beat the same-binary control in one of four rounds
and lost all four paired OpenZFS rounds.

In a mounted fault test, the worker damaged one returned page frame
without changing the member. `fsync()` returned `EIO` and left the
selectors and witness unchanged. After the owner was killed, a
read-only import returned the old file contents and original snapshot.
This tests returned bytes, not on-media damage or worker loss.

Keep the synchronous trial private. A further worker trial must let
the owner do independent work while the read is pending, then recheck
the exact selected predecessor before publication. Keep the existing
damage checks and measure ordinary read latency under that load.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Private synchronous READ trial | `d5dd90f647708dee60b4eddb891bf3f8dbe82640` |
| Matched instrumented rotation | `ecc9cc7416957c558b5976833600132eea11aaf016b827d0c3090d277f14f527` |
| Timing-disabled rotation | `a15b637cf4a1d3f2c097fd0fb09ca845abe6a67547ef40e86aa747fca1c5fec6` |
| Mounted returned-page fault and reopen | `006126bfb92679b131a4c93d638a49caab9c34e080a8961a31cba2e33f684883` |

### Seal two ready overwrites in one content batch

When two complete overwrites are already dirty, the first `fsync()`
can seal both compressed chunks and their manifests in one Pool
batch. Each manifest uses only its own chunk's checksum and receipt.
The Pool owner still verifies the batch, updates allocation and
reclaim state, and selects one root. A lone `fsync()` never waits for
a peer to arrive.

All 12 instrumented runs verified exact file and snapshot contents.
The two-client trial made six content batches for 12 edits; the
control made 12. Both selected six roots. With tracing disabled, all
16 runs verified exact contents. Trial median `fsync()` ranged from
27.1 to 28.6 ms, versus 30.4 to 31.9 ms for the same-binary control.
The trial beat that control in two of four throughput rounds and lost
to OpenZFS in all four. Keep the runtime private.

A mounted process-kill test stopped the owner after strict content
readback and before root selection. The original `fsync()` had not
replied, the selectors and witness were unchanged, and a read-only
import recovered both previous files and their snapshot. This cut
checks that content durability alone cannot publish either file. It
does not model a power-loss cut or test near-full admission.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Private paired overwrite trial | `b4cdf7fb6e63135bde9a367e23862de0b475d9c3` |
| Mounted instrumented runs | `236ad49957a091ce030549d124c76d30e65af6ff4fb896beb787dbc6198a425e` |
| Timing-disabled rotation | `593b3ea0108925a6f13419c4d56b6f8322396debfb03e14df8f4e5d72d3ef3c5` |
| Mounted cut after content readback | `ef291019504f50dad5c7d660ea2660347ebd36a7ef108dbb7273402b5b3b15ad` |
| Checked model of content and root boundaries | `a410e1292bbf53547320abdf53d63c65fa847ec0d25c45d36a3bc0308278740f` |

### Count the paired member syncs and fail the content barrier

The paired overwrite trial removed content sync calls, not just Pool
batch calls. Three rotated trial/control pairs at each client count
verified exact files and snapshots. Each two-client run made the
following calls during 12 edits and six root selections:

| Member sync call | Same-binary control | Paired content batch |
| --- | ---: | ---: |
| Content and placement dependencies | 12 | 6 |
| Checkpoint prefix and witness | 6 | 6 |
| Normal selector copies | 6 | 6 |
| Other Store member sync | 1 | 1 |
| Total observed | 25 | 19 |

Each one-client run observed 37 calls in either arm. The diagnostic
count combines the Store's ordinary sync wrapper and its direct raw
`fdatasync` wrapper. It is not a count of physical device flushes and
cannot establish a throughput gain.

The mounted fault test injected `EIO` at the paired content sync, after
staging and before calling `fdatasync`. Trace markers identified one
paired batch and no checkpoint prepare or selection. The original
`fsync()` and retries on both handles returned `EIO`, even after the
fixture disarmed the fault. The selectors and witness did not change.
A read-only import after owner death recovered the exact previous files
and snapshot. The test did not simulate a device that reports success
without persisting data.

A [shared prepare](../../../docs/design/foreground-storage-redesign.md#share-a-prepare-barrier-only-when-the-whole-file-commit-fits)
would need to price and verify the whole overwrite and checkpoint
before the selector can advance. Test that the Pool rejects a stale
receipt quote after an unrelated append, keeps both dirty claims on a
clean decline, and fences on failure after the first possible write.
Do not remove the selector sync or simply skip the content sync in the
current path.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Private member sync probe | `1b7b736cad2cee748bd9e7dcdb59cf6838b13aeb` |
| Matched instrumented rotation | `719237bf35eeb4afcc78bd0948b55ee63502f15cbec9f9de9de9c2d04c3010aa` |
| Mounted failed content sync and reopen | `a6662caabffc993f2f32c686161506f0ccf236da5194bf53dbd33dc3ae8dd49a` |

### Reject a stale ordered overwrite quote before append

A receipt quote gives the two leaf/manifest pairs an exact order for
building a private draft. It does not allocate a generation or certify
that any bytes are durable. The Pool checks the live owner, selected root,
append frontier, and receipt ceiling before accepting the draft. It also
requires vacant keys and checks the framed price of the complete batch,
including the root, without spending protected Data credit.

Three Linux Pool tests on disposable file-backed singletons checked the
boundary. An unrelated append spent a receipt while leaving the selected
root unchanged. The old quote could not start an append or call the root
encoder. Reopening the same root under a new owner also invalidated its
quote. Reordered, duplicate, occupied, oversized, and unfunded inputs
left the frontier unchanged. A valid batch reopened with the exact
receipt order and unchanged guard data. An injected readback failure
after prepare fenced retry and kept the previous root selected. The
existing unquoted shared-prefix test passed as well.

These tests used placeholder content and Pool root bytes. They did not
exercise filesystem claims, a mounted reply, or throughput. Before a
mounted trial, build and verify the actual authenticated successor from
both dirty files and keep their claims until selection and view install.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Private Pool receipt quote | `768d49f18b8c9fa2e18480345bafa14f2b237d41` |
| Linux test source | `96544e957b5926606d56520d104a10a66c2ae9ef` |
| Linux test log | `e358ac06fceb321e3b7005b32c44d82e87ab9cd9ddc1788f4ad621628cc4abbe` |
| Checked model of receipt order and stale quotes | `c4504b1d14bd4bea2c4684cdcf6abe22ff3993ecd3a498e8b1bf15565d1a96d8` |

### Recover a signed checkpoint for two admitted overwrites

A private filesystem fixture combined two buffered 128 KiB overwrites
into one signed checkpoint on a disposable Linux file-backed singleton.
It encoded both replacement chunks with LZ4 and bound each manifest to
its quoted leaf receipt. The ordinary signer checked the inherited
chunks through current Pool receipts. The draft projected two edited
extent maps, the space counters, and the reclaim queue without
installing those changes in the live filesystem.

A stale receipt quote and a batch over the framed byte cap both left
the selected root, append frontier, and dirty buffers unchanged. Both
write reservations remained live at selection. The fixture then
installed the selected view and ran the existing final sync. A cold
read-only reopen verified the exact signed root, both files and their
previous snapshot, extent maps, space counters, and reclaim index.
The existing refusal test for an unplaced content change also passed.

The fixture calls the filesystem and PoolRuntime directly. It does not
route a mounted `fsync()` or use the shared WRITE workers. Next, connect
the draft to the existing mounted sync path and test declined drafts,
owner loss before and after selection, and matched throughput before
promoting the runtime.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Private typed-root integration | `c48a597188b25fff57af2b21ce0a3c007179b708` |
| Private filesystem fixture | `007532bf3eaaf7a82ce93fc5d6876cfef1ce1a4f` |
| Linux test log | `0942494ddc0af6a8d64a2fdf2c4906e8d0e56a5d44b3a79657ab808c152ad031` |

### Combine content and checkpoint prepare on mounted fsync

A private native Linux FUSE trial put two ready compressed overwrites
through one signed checkpoint prepare on host WRITE. The Pool owner
verified the prepared prefix, selected the root, and installed both
files before the original `fsync()` could reply. A lone dirty file did
not enter the paired path.

All 12 traced runs verified exact files and snapshots. Each two-client
candidate run combined five of six pairs; the first pair used the
existing separate content seal. Each arm still recorded six host WRITE
append completions and six root selections per 12 edits. The trace did
not isolate why the first pair used the existing path.

| Untraced round | Same-binary separate seal (edits/s) | Combined prepare (edits/s) | OpenZFS (edits/s) |
| --- | ---: | ---: | ---: |
| 1 | 33.139 | 63.034 | 170.100 |
| 2 | 50.131 | 59.051 | 120.472 |
| 3 | 37.409 | 67.069 | 176.228 |
| 4 | 51.841 | 60.853 | 176.067 |

All 16 untraced runs verified exact files and snapshots. Candidate
median `fsync()` was 18.3–19.0 ms, versus 27.0–32.0 ms for the
same-binary control. OpenZFS won all four throughput rounds. Guest CPU
steal ranged from 13% to 35%, and the OpenZFS userspace utility did not
recognize the `direct` property. Keep the runtime private.

Two mounted `SIGKILL` tests used an already warm pair. After prefix
verification and before selection, only the witness had changed.
A read-only import recovered both prior files. After selection and
before live installation, both normal selectors and the witness had
changed. A read-only import recovered both new files. Neither cut
acknowledged `fsync()`. The old snapshot and earlier acknowledged pair
were exact after both cuts. These are owner-loss tests, not power-loss
tests. They do not qualify near-full admission or contested host WRITE
capacity across Pools.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Private mounted integration | `c13f1180e6c481a3f994da48344d2abd6b7a9e19` |
| Traced one- and two-client runs | `1349d32281300a712feb9fb188c7366bb83887f91241919f69d1863554e83b42` |
| Untraced rotation | `f15eef88c283bb3854f916c68675850000db60274ea8d866675d23248440696b` |
| Mounted cut before selection | `397ef3f2fc566abdf69d9997203d63978e8406466c40d4ad4c855e72d6eb5709` |
| Mounted cut after selection | `34dc9167f5db9e6edc21c0e2e00f834f18f64ce70964f3f37054ccede5699005` |

### Refuse a damaged inherited chunk before selection

A mounted fault test flipped one byte in chunk 2 of the first file in
an already admitted overwrite pair. The pair overwrote chunk 1, so the
new checkpoint would have inherited the damaged chunk. The owner
rejected it during the signer’s retained-content check. `fsync()`
returned `EIO` without staging a new checkpoint or changing the
witness or either normal selector.

One run killed the owner after the refusal. After the fixture restored
the test byte, a read-only import recovered the previous selection and
snapshot exactly. In a separate run, the same owner committed both
accepted overwrites on retry after byte restoration, without another
write. It selected one root, and a read-only import verified both new
files and the previous snapshot. Restoring a byte in the fixture does
not test repair of a damaged member.

Across three instrumented two-client candidate runs, each combined
prepare checked four inherited chunks. The per-chunk median was
0.78–0.84 ms, including the Pool read, verification, and decode. The
checkpoint signer and reclaim verification still ran on the owner.
Do not replace fresh reads with cached receipt identities: this fixture
would miss corruption introduced after write admission.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Private diagnostic build source | `ebde89558dd38688000f751e181750514ee07d33` |
| Mounted refusal and recovery | `a2d03824125acd8263ce7803617cabc062c8992052e77284fc06434869e0b120` |
| Mounted retry after byte restoration | `a1ff23b0d6a53ba5e4c596edaaffbf6ceb722cb7b4e475cc2353c412b2d64996` |
| Retained-content timing | `060ba70faa723976fe27da3432b2261b4e2745cb4469f14bcc7c19580c5a2f95` |

### Trace queued direct READ errors to owner contention

A diagnostic repeat of the four-client mixed workload returned `EIO`
for three direct `pread()` calls in two of 16 runs. Each request
reached the head of the native queue after its preopened view was no
longer usable. The attempt to borrow the Pool owner to refresh that
view returned `EBUSY`. The filesystem helper folded the busy borrow
into “no view,” and the adapter mapped that result to `EIO`. The
failed requests had not reached the host READ worker. No trace for
these requests showed a deadline, transport, or member-integrity
failure. The trace did not identify who held the owner lock.

The other 14 instrumented runs verified exact live and snapshot data.
Eight repeats with the original binary also finished with exact data
and no error. The earlier untraced `EIO` has no request-level record;
these reproductions establish one cause of the same visible symptom,
not the cause of every historical failure.

Preserve owner contention as a distinct outcome. A candidate should
keep the original queued request until an owner-availability wake, an
interrupt, or its existing deadline. Do not retry on a timer loop,
block the FUSE receiver, submit member I/O under an obsolete view, or
fall back to another executor. Prove the busy transition on a mounted
fixture that blocks the owner without blocking the READ worker.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Private queued-READ baseline | `29d8d739fe253840ecfdc5faaaddd0ff37960c62` |
| Private diagnostic source | `a787427a573d47a9ed74af0c2f344afc59d4d967` |
| Four-client diagnostic repeat | `60533edb08d4c7018ff9db734d877586ac24b2b680f1998e535a4b581ecc7474` |
| Original binary repeat | `0446c5af7e07d0d765147db68285aefe0ecf2b6c6321b6e8970c7ddb2e7df089` |

### Retain a queued direct read across a busy owner turn

A private trial keeps the original FUSE read at the head of the queue
when the Pool owner is busy. The receiver arms an unlock notification
and rechecks the borrow before waiting. The notification shares the
existing completion poll and grants no read authority. To post to host
READ, the receiver still needs an exact open handle and a usable member
view. The original request deadline stays in force.

A mounted fixture withdrew a preopened view with a rename, then held
the actual Pool owner while leaving the READ workers idle. The receiver
posted no member I/O while the owner was held. On unlock, the original
4 KiB read returned exact bytes in four worker preads. Holding the
owner past the deadline returned `EIO` without posting any worker read.
Interrupting the request returned `EINTR`, also without posting a read.
The selected checkpoint stayed unchanged. A read-only reopen verified
the live files and the prior snapshot for all three cases.

All 16 mixed four-client repeats verified exact live and snapshot data.
Those repeats did not establish how often contention occurred. Separate
mounted regressions preserved the existing queued-read and cross-chunk
corruption behavior. A Rocq model checks the arm/recheck order and the
interrupt, deadline, and authority rules. It does not model Linux
scheduling or test the runtime.

This trial uses the earlier, restricted queued-READ carrier. See the
[one-worker cross-Pool test and OpenZFS comparison](#share-one-read-worker-while-a-pool-owner-is-busy)
for the follow-up.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Private runtime | `eec3e5a74427bc5708fe0153107fda5814704160` |
| Private mounted owner-hold fixture | `b67b23e4626fc9d7f9bf3ad7fb70a8b76172170e` |
| Forced unlock, deadline, and interrupt | `2663e53fc86de4fd4e3b65a77a5c08252f8274db165a3e5a8d8f5dea215916c3` |
| Four-client repeat | `43ac8172915bab7ad6318d50bdbc836f262b96eedc69fe7d140561094994c220` |
| Queue and corruption regressions | `61b6c12155e45e1ee70f84e8ab8af5627d5b783c969bde49157cb8dd520a4908` |
| Private Rocq model | `d709fbb750ef02db47fed8d0fbff8179ce8dca4e` |
| Model compile and check | `cebd6b18c51c25ac4ef7117b7e2f705c7d0a79a2dc7d52e560a5a69836a85140` |

### Share one READ worker while a Pool owner is busy

Two mounted Pools used the same host READ service with one worker. In
both runs, the test held Pool A's owner after withdrawing its open read
view. A's read waited without posting member I/O. Pool B's read used
four worker preads and returned exact bytes before the test unlocked A.
A then returned exact bytes through the same worker. Neither read
changed a selector or witness. Read-only reopens verified both live
filesystems and their earlier snapshots.

A separate same-mount test queued a file `fsync()` behind the waiting
read. After owner unlock, the test held the READ worker during its
payload transfer. The sync did not reply or advance selection until
that read finished. In the interrupt control, the read returned
`EINTR` without posting worker I/O. The sync waited for owner unlock,
then completed. Both runs recovered exact live files and snapshots.

All 16 untraced four-client runs verified exact live and snapshot data.
The hosted candidate lost all four throughput comparisons to both the
same binary without hosting and OpenZFS. The guest recorded 24–40%
CPU steal. The OpenZFS utility did not recognize the `direct` property.
Keep this runtime private. These tests cover two distinct Pool owners
and one sync successor; they do not establish fairness under sustained
load or cover every cleanup and queue-overflow case.

| Round | Stock TideFS (edits/s) | Same binary without hosting | Hosted candidate | OpenZFS |
| --- | ---: | ---: | ---: | ---: |
| 1 | 8.436 | 23.633 | 21.088 | 59.600 |
| 2 | 21.859 | 34.245 | 18.785 | 118.204 |
| 3 | 21.779 | 36.742 | 20.859 | 194.743 |
| 4 | 38.492 | 27.121 | 12.087 | 159.629 |

| Evidence | SHA-256 |
| --- | --- |
| Cross-Pool mounted repeats | `2a66c925c0f5e67d92edf78326208b6ccf562c09ee7708ee15a9fc2c61b215ca` |
| Mounted read then sync, completion and interrupt | `e5912d0c1a12bfb62bc335bc95362ed306e4290255dd2fd87ff2d1df1409e767` |
| Untraced four-client rotation | `908c29e50b581fe76888406e0eec4e4c10a55044ff2be45df7ec8abf42e1deff` |
