# Prepare a later FUSE write before the first checkpoint selects

A private Linux FUSE fixture prepared one 64 KiB write to a preopened,
disjoint file while an earlier `fsync` on the same mount was parked.
The external worker finished a checksum over the complete write request.
The owner verified the checksum against the retained bytes. Neither
`fsync` nor the later `write` had returned, and the Pool's member-write
count and selected root had not changed during that preparation. The
later file still had no dirty buffer or new size inside the Pool.

The fixture used the real FUSE `WRITE` request and the mounted checkpoint
code. It held the selected reclaim-page read immediately before `pread`.
The fixture kept one request outside the Pool: bytes, reply, abort handle,
and the preopened file's identity. Only after the first checkpoint
selected did the fixture recheck the handle and inode record and pass the
later bytes to ordinary owner admission. The worker received neither a
member descriptor nor an allocation or publication capability.

While the first mount stayed held, a distinct Pool owner used the same
one-slot external worker, then completed both of its own syncs. A cold
reopen of that Pool found both exact files. This shows shared capacity
across two owner processes, but it does not measure fairness or scaling.

## Process cuts

The supervisor killed the owner without closing its FUSE handles or
exporting the Pool. All three cuts recovered an unchanged guard file.

| Cut | Earlier file | Later file |
| --- | --- | --- |
| Worker done, first checkpoint still held | Exact predecessor | Empty |
| Earlier `fsync` and later `write` returned | Exact new bytes | Empty |
| Both `fsync` calls returned | Exact new bytes | Exact 64 KiB |

Cold read-only import checks the selected image without running writable
replay. These results do not test power loss or writable import recovery.
The existing parked reclaim tests also passed: a damaged page returned
`EIO`, a kernel interrupt returned `EINTR`, and deferred cleanup and
retained import custody survived the hold. Those tests interrupt the
first `fsync`, not the parked successor write.

The fixture deliberately limits each Pool to one qualifying request.
It hashes the whole request in the shared service, then repeats the hash
in the owner to check the reply. It does not stage a content frame early
or remove production work. It also rejects collection if the first
checkpoint failed or the worker reply is not yet ready. This is a private
ordering test, not a production queue or performance result. For the
production trial, retain the input across completion and settlement in
either order; then measure the work the owner no longer performs.

## Reproduction pins

Build the fixture with `cargo test --release --locked --offline -p
 tidefs-local-filesystem --lib --no-run` from the validation branch. Build
`validation/performance/hosted-singleton/hold-reclaim-page.c` as a Linux
shared object. Run `validation/mounted-successor-ingress/run.py` from
that branch with the test binary, shared object, and disposable scratch
mount. Use a private mount namespace and a private `/run/tidefs` tmpfs.

| Input | Revision or SHA-256 |
| --- | --- |
| Base | `4a505fca0804bbbae4288d7c32c635e8edb5b321` |
| Branch `validate/mounted-successor-ingress` | `3582e8a9e2466a0ce76e341a78315c5f66d68f43` |
| Test executable | `a36b55ae799de5dea89083f5cd253f9c6b21055e8d1df3ec70e70993bc60e427` |
| Fault shim | `368147907b68b1ac940363760dfbb39f2876a030c9f3bd347b6ce7bdbcccb084` |
| Cut and peer log | `927b79a68b098da17e9de4dadeb1aad14ec73ce1db6c94774edce85443ed1adc` |
| Parked reclaim regression log | `3b57a3479dcc239e20d42f7d96e94e5dfc9d00281698c9153b32ba89f60366fe` |
| Linux | `7.0.0-44-generic` |

`MountedSuccessorIngress.v` on the same branch models the separation of
preparation, first selection, successor admission and successor selection.
Both stated properties closed under the global context. The mounted test
checks the actual request path and bytes.

## Hold the later write worker instead

The second fixture holds the worker after it receives all 64 KiB, before
it computes or returns the checksum. Release of the earlier reclaim-page
read lets the first `fsync` return while the later `write` is still blocked.
At that point, the later inode still has no dirty buffer or size change in
the Pool. Once the worker completes, the owner can admit the write without
another selection. Only the later `fsync` selects its new bytes.

The fixture checks the same images with a read-only import and then a
writable import on each killed owner's member. The writable import uses
normal recovery policy. Both imports preserve the guard and read these
exact bytes:

| Worker held: process cut | Earlier file | Later file |
| --- | --- | --- |
| Before releasing either hold | Exact predecessor | Empty |
| First `fsync` returned; worker still held | Exact new bytes | Empty |
| First `fsync` and later `write` returned | Exact new bytes | Empty |
| Both `fsync` calls returned | Exact new bytes | Exact 64 KiB |

The same binary passed the original worker-first cuts, including the peer
Pool, and the existing parked reclaim regressions. The extended Rocq
model checks that the two event orders reach the same ready state, both
are needed for admission, and only the later selection changes recovery
visibility. The cuts cover process loss; they do not simulate power loss
or inject a journal record that recovery must replay. No production path
or performance change is claimed.

Use the same build and runner commands with the revision below. Pass
`--reverse` to hold the worker; omit it to hold only the first checkpoint.

| Input | Revision or SHA-256 |
| --- | --- |
| Branch `validate/mounted-successor-reverse` | `7c3b66feebcb8433e0ff9f7ea23cc6abb80c83f0` |
| Test executable | `a3c1aeca4579c8fdfc36649c5d5b9fc8a1799e0a1f9ded600e8c5bf3283e2fe2` |
| Runner | `0dbe4370d195e0767d8b06605dafc4bc44358f19df4ce7de84a92573db94629c` |
| Checkpoint-first cut log | `af822515dc7a39130419f73547d53bdbe5cfc7c3a4221eb689cc555355988cc6` |
| Worker-first cut and peer log | `290fbcdfc491b43277a1942706f91beb9d5f8759a6d7881276bff961382ba6ae` |
| Parked reclaim regression log | `b919699b3ac5982175146e2e2ae6a7cb086f9c129f3c94dafa7ad3857c0e4a01` |

## Same candidate for the synchronous publisher and the private carrier

The normal combined checkpoint path returns the owned root, metadata and
tentative reclaim queue to its caller before strict reclaim verification.
The caller still holds the live queue guard through verification and
selection, with the same fallback and error handling. The private
carrier takes the same candidate and drops the guard. No ordinary
request parks, and no new worker or selecting authority exists.

On disposable Linux, the control and candidate each synchronized 24 files
through ordinary FUSE with four clients. A process kill and read-only
reopen preserved every file and a guard. Using the raw checkpoint fault
runner adapted to match a regular-file member by device and inode, both
builds retried a short descriptor write in the same owner. Both fenced on
failed readback after staging, kept the earlier selection, and recovered
exact bytes. The unmodified loop-device run stopped at device admission
before reaching the fault. The private parked tests also passed their
checksum, interrupt, receive saturation and shutdown cases. This is a
compatibility check, not a throughput or power-loss result.

| Input | Revision or SHA-256 |
| --- | --- |
| Control source | `b176fa6e13dc8fc8c7f1f8dd080d04e1890327ef` |
| Candidate runtime source before rebase | `6f54636013ec74e596b5a246ae743bd1f101abc4` |
| Control CLI | `81f597f3d040933a3a8baa46d0212022fc53a58e558cbd8a40b10b03e9372e11` |
| Candidate CLI | `0a9332f257416b2a4b76410de0e7be7fe6e2cee5237d5f52cecbdaa054295d0a` |
| Ordinary FUSE log | `6b6bd920d41f34cd5d1b99f9bd24a98da08b3a5578b23b704baa84a7964a5fe8` |
| Raw checkpoint fault log | `8fac77d31809c093f216e0e9ca6b292252226cde64c9b560569155887b12726e` |
| Parked reclaim log | `19359ae6aa856e229d63f34a3fd4da0177da1c4e8bad8db2caad8d82eeeb623b` |

## Measure the reclaim read ticket on ordinary FUSE

The Pool owner retains the selected root and index. The read job carries
only page quotes and their read and byte credit. The owner checks that the
result belongs to this attempt and that the root and record identities
still match before using it. The private parked tests reject foreign and
stale results and preserve refusal on page damage. They also cover
interruption, receive saturation and shutdown.

The first release trial allowed two pages, 16 reads and 32 KiB. No combined
checkpoint used the ticket in either mounted workload. The diagnostic
build confirmed that the combined path had a suitable read source and
usually a selected index. A second trial allowed 32 pages, 99 reads and
256 KiB. The ordinary four-client, 24-file `fsync` run saw selected
indexes with 5–32 pages and used seven tickets. After killing the owner,
a read-only import recovered every file and the guard. The overwrite
fault runs saw selected indexes as wide as 254 pages. The trial used
8 tickets in the short-descriptor run and 5 in the staged-readback run.
The first run still retried under the same owner. The second still fenced
and recovered the earlier selection. These counts describe the runs, not
whether the injected failure struck a ticket-backed call.

The instrumented release runs executed the quotes on the owner thread.
They do not measure throughput or qualify host-wide routing. Keep the
prototype off `master`. A two-page fixture does not size the normal
path, and a larger cap alone leaves the common path paying for predecessor
history. Test the [bounded base and new debt](../performance/hosted-singleton/MIXED-FSYNC-EXPORT.md#next-design-check)
with damage refusal and admission under sustained overwrite pressure.

| Input | Revision or SHA-256 |
| --- | --- |
| Control source | `97dee0acb1b4d5a3e7a99db2ac2bcacd42cc0e44` |
| Two-page trial | `49feb6eb1f11003b2a3b2066ef1717c32f2f582d` |
| 32-page trial | `d5aeaf8aa2f0e6b201c52e0ff497e149be85a28e` |
| Formal model on the experiment branch | `70879edf66f7adc5fe814e910498948338fcb4ef` |
| Two-page ordinary FUSE log | `7a9a34c96424e5eed1d2e285285c7de275d863d8633f8c2ade9d123433ce20e1` |
| 32-page ordinary FUSE log | `51c88f775a3d76b260e2b6091993242bd555aa015aaadccb2f91b46dd3637840` |
| 32-page regular-file fault log | `54e3a754d118b1acf0bee9e52586733ff13908937fa599a3b5aa73ba918dcbe6` |
| Private reclaim tests | `2659c1609133a21eec91bd6dec63248a940ae60673896af6ab8a12d3961b1c78` |

## Price the checkpoint and successor together

On a disposable regular-file member, the Pool used the ordinary combined
checkpoint plan to test a successor's payload claim. The quote covered
checkpoint records, receipts, publication workspace and existing claims.

A held peer claim left the pair one byte short. The successor passed
ordinary file admission on its own, but the joint check dropped its claim
without changing the append frontier, selected generation or peer claim.
With one byte less in the successor claim, the normal publisher selected
the checkpoint without dropping either held claim. Reopen verified the
exact selected root and its transaction dependency. A separate Store
fixture checked the same one-byte boundary on a singleton and an unequal
mirror. Refused quotes left both member images unchanged.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Private Pool candidate (`experiment/pool-close-cohort`) | `5bd077c2fc4ae2e76a05518eb11ff1f649aa64c0` |
| Linux PoolRuntime library suite | `f9f9d4d8347d9d07124cedd990df77f77bf0ae52b77108b2ea7ed29c1b4a9332` |
| Store suite with legacy fixture compile corrections | `04bb09c4062209c9055c9f040c7204af20a6959d561f6d32f0e612d125631681` |
| Store comparison with the same fixture corrections and no credit change | `175e635282f2cdfd6f3aa7f9b1cb1cafc46cd1b942953442ea98873ba0ecaf8e` |

The PoolRuntime suite passed 163 tests, with two ignored. The Store
headroom test passed; the broader Store runs shared four failures. These
checks ran on Linux `7.0.0-44-generic`. They cover physical credit and
synchronous settlement only.

## Retain both claims until the member barrier settles

A singleton Pool held the combined checkpoint's append debit and one file
slot. The test stopped the publisher after it wrote the prepared records,
just before the single-attempt member sync. While the publisher waited, a
second thread took the precharged slot without accessing the Pool. The
ledger showed no change in either debit. The slot could become a normal
payload claim only after this checkpoint installed; it did not need a new
admission check or a refund and reacquire.

Three runs per row used fresh disposable file members:

| Prepare outcome | Live owner | Read-only and writable reopen |
| --- | --- | --- |
| Release to the real member sync | Installed the new root and transferred the original claim | Exact successor root and transaction dependency |
| Inject `EIO` before sync submission | Kept the checkpoint debit fenced and refused the slot handoff | Exact predecessor root |

A separate test injected failure after the Store had verified selection
but before the owner installed it. The live owner fenced the debit, and
reopen selected the successor. Another test canceled before submission;
that path released the checkpoint debit and invalidated the slot without
changing the member frontier.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Experiment (`experiment/pool-close-cohort`) | `a5d53c8b956e09926372c05388ae76bc97480c11` |
| Linux test executable | `ebe82ac1e3bf2adf651239b04f6b81bed36234423f5f20348ec8b5f188955759` |
| Gated runs and PoolRuntime library suite | `60b013c9ef2a866ae1498b04db7d833162cae361aaf52ae7fcd61ec8a23fd747` |

The library suite passed 169 tests, with three ignored. The test uses
Linux `7.0.0-44-generic` and the `root-sync-fault` build. The gate holds
submission; it does not simulate a device completing an issued request or
losing power. No mounted write, performance change, or new reply contract
follows from this fixture. The mounted check must take both the ordinary
file's dirty-write permit and its append credit while the earlier seal
waits, then exercise both completion orders, cancellation, and recovery.

## Keep the later write out of the closing group

On a disposable singleton, the filesystem engine prepared a checkpoint for
one 4 KiB overwrite. It exchanged the staged file's placeholder reservation
for the priced checkpoint under the Pool ledger lock. While the member sync
waited before submission, another thread took the reserved file slot and
charged 4 KiB and one operation to the filesystem's admission issuer. The
later file's permit and bytes remained outside the closing inode map.

In three success runs, the first barrier released only the closing group's
permits. The second file still returned its previous bytes. The buffer
then took the original permit and Pool claim without releasing and
reacquiring them. The buffered write did not select another root; the
later file's own `fsync` did. Read-only reopen verified both new files.

In three `EIO` runs, the prepare barrier failed before submission. The
owner fenced the checkpoint debit, refused the handoff, and released the
later write's dirty permit. Read-only reopen verified both predecessor
files. The test did not mount FUSE or acknowledge a kernel write.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Experiment (`experiment/pool-close-cohort`) | `8f4ea0e0534df64aee06031d991dd3a8290f934c` |
| Linux test executable | `7bc81900c3b38da75eddaa830f4aa0acef46f21f045905e6468fc221498d5f87` |
| Six gated runs and filesystem library suite | `fcc42133c295f08800107981f9d355fcb01b6b5317a8355a6bec44b8c5a4a987` |
| Exact failure rerun before the change | `04837e206b08bd684e928eb3b13ebdaa3b780953d742b03da48a98f91607e5b0` |

The Linux `7.0.0-44-generic` library run had 1,842 passes, 25 failures, and
14 ignored tests. All 25 failing tests failed at the preceding experiment
revision too. This control does not establish mounted progress or matched
performance.

## Receive a write before the earlier sync replies

A private native FUSE session received an `fsync` on one file and a
4 KiB `pwrite` on another. The receiver checked the writable handle,
offset and length. It took the precharged Pool slot and a permit from the
original filesystem admission issuer while the publisher waited just
before member sync submission. The test received that admission before
opening the gate. Neither caller had received a reply at that point.

| Prepare outcome | Kernel replies | Read-only reopen after unmount |
| --- | --- | --- |
| Release to member sync, three runs | The earlier `fsync` returned first. The later write returned 4 KiB after buffer installation, then its own `fsync` succeeded. | Exact, distinct new contents in both files |
| Inject `EIO` before sync submission, three runs | Both syscalls returned `EIO`. The later buffer did not install. | Exact predecessor contents in both files |

| Evidence | Revision or SHA-256 |
| --- | --- |
| Experiment (`experiment/pool-close-cohort`) | `53a2f4ff71f7292bfa7a70518cc6b46540072b23` |
| Linux test executable | `aa279d409afe184a05b30eaff1ccee7438402c5f5e516e7be70e1939b8fe3a25` |
| Three paired runs | `56a7776649cddf5fefde99567209b9afc5e328e2076aca1eeef9f645e57edc30` |

The fixture used Linux `7.0.0-44-generic`, a private mount namespace, and
fresh 64 MiB regular-file members on the disposable ext4 device. It uses
real FUSE requests and the filesystem checkpoint and buffer paths. The
private receiver admits one known disjoint overwrite at a time and does
not implement the daemon's close or interrupt handling. The test checks
write admission during publication, not write acknowledgement during it.
It does not measure throughput or prove production routing, cancellation,
crash recovery, or shared worker capacity across Pool processes.

## Interrupt only the admitted write

After admission, the test signalled the thread blocked in `pwrite`.
The FUSE receiver observed `INTERRUPT` for that write's request ID before
the test released the held member sync. The earlier `fsync` succeeded.
The interrupted write returned `EINTR`. The filesystem released its two
reservations without installing its bytes in the file buffer.

Read-only reopen recovered the earlier file's new bytes and the later
file's old bytes. Three runs reproduced the outcome. Three uninterrupted
success controls and three injected `EIO` controls passed on the same
build and fresh disposable members.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Experiment (`experiment/pool-close-cohort`) | `e622cbb470b1658ffdaaad6cf7ca3f59ecb2ead2` |
| Linux test executable | `141b638400731ad3312238783380f0fbf0024bf41cb9efba93e31515470f911e` |
| Client signal helper | `c112fd54af9c7a2fdedd8ddf8b2e17df6ff5d7c87ca6b90a001adcfd699a7171` |
| Nine mounted runs | `8d6216e39bcff858b26a1bbe4cea8c79165ef7e43f99b18e91794e5e2d45cb6b` |

Only the private FUSE session enables this write interrupt registration.
The test does not cover interrupts after buffer installation, daemon close
handling, or loss of the owner process.

## Collect deferred replies without another request

The native Linux FUSE loop can wait on a completion descriptor alongside
`/dev/fuse`. The mounted test uses the ordinary session entry point. A
parked `fsync` stays pending after the result is queued and returns after
the completion source wakes the receiver. A second test request reads
exact bytes from another inode while `fsync` waits.

Closing the completion source must not stop kernel dispatch. An early
version exited the receive loop and left a client blocked in the `FLUSH`
from `close()`. The revised loop reports the loss once and keeps serving
kernel requests. In the fixture, the parked `fsync`, a subsequent `fsync`,
and `close()` all report `EIO`. Unmount calls filesystem teardown once.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Experiment (`experiment/pool-close-cohort`) | `d5f92ce3139ebc805b33d48e67740da0d5ccdb56` |
| Linux executable without the test receive gate | `616f48e505f18622f8ec5d7643b28c81fe0ccb2d8672cda842b5b31495f39255` |
| Three mounted repeats without the test receive gate | `42d3d4f170c4c7ab4d84c6a91d7fba4348dddb46f3584f8b223e08858a4db27b` |
| FUSE library tests without the test receive gate | `dd79ad1ab2bca1c46690d28ec3099ae45f7e2c079922367b1617e63e80a41e61` |

The library suite passed 1,737 tests; the ignored mounted test also passed
when run separately. Tests ran on Linux `7.0.0-44-generic`. This validates
the receive loop and reply lifetime with a fixture, not a TideFS member
operation or daemon routing. The daemon still runs `FLUSH` and `FSYNC`
inline. It must preserve its own close errors and dirty-range settlement
when it starts using deferred replies.

## Hold an adapter reply after the storage barrier

A test-only branch of the native adapter runs the real `fsync` storage
barrier, settles the shared range tracker under the inode lock, then
holds the reply and adapter mirror cleanup. A 4 KiB write to a second
inode finished before the held reply in three Linux runs. A same-range
write through a hard link did not finish in the 300 ms pre-reply window.
Both later writes were synced; a read-only reopen verified all bytes.

The direct adapter test forced the same-range overwrite before old
mirror cleanup. A read-only open saw the first bytes even after the
new write was accepted. Collecting the old result left the new range and
cache page dirty. The later `fsync` made the new bytes visible on a fresh
read-only open. Removing the newer-write check from the probe made the
test fail: old cleanup deleted the later write's range from the adapter.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Experiment (`experiment/pool-close-cohort`) | `659287d5c26d633ac124eb74c65155d3d6f393c3` |
| Linux test executable | `833d34a1f4d042c0c6f5020e08b13decf3c744740385ef30c6f5692683254107` |
| Three mounted repeats and the adapter test | `56cbfcba7daf07f122381f592c15d48ee10eb977d041a47e5900684f92052485` |
| Control with the newer-write check removed | `7cf3fdee876f2ea1eebe6530f01f61fb19f8449dd572e568a849c2e4e171f028` |

The probe covers normal buffered writes through one adapter. It does not
establish same-inode kernel dispatch while `fsync` is pending, progress
through a held storage barrier, or a guard against every inode mutation.
The ordinary daemon does not enable deferred sync. No performance claim.

## Separate member sync from root selection

The raw receipt-witness path now has an experimental split at its member
`fdatasync`. The owner stages the append prefix and writes a witness in a
separate slot. After the syscall returns, the owner rereads the tail and
witness before allowing either normal selector copy to change. The
experiment still calls the syscall inline.

A Linux store test exercised both the serial replacement and shared
checkpoint paths on fresh file-backed singleton Pools. At the exact
syscall boundary, the two normal selectors still named the predecessor
in all six cases:

| Result at the boundary | Selection and read-only reopen |
| --- | --- |
| Real `fdatasync` succeeds | All three slots agree; reopen returns the exact successor. |
| Inject `EIO` instead of issuing `fdatasync` | The owner fences mutations; both normal slots stay unchanged and reopen returns the exact predecessor. |
| Real `fdatasync` succeeds, then the test damages the witness | Readback refuses activation; both normal slots stay unchanged and reopen returns the exact predecessor. |

Fourteen focused store tests passed, including this matrix. All 20 mounted
FUSE sync smoke tests passed on a build that also includes the upstream
Pool-import build repair. The mounted run did not inject these witness
faults or exercise a shared worker. The existing
[pinned native FUSE control](../performance/hosted-singleton/NATIVE-BODY-WAIT.md)
remains the evidence for receive-loop blocking during an actual file-body
barrier. This experiment targets the separate checkpoint preparation barrier.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Store experiment | `d815e38670ba7dff9e35e949e84949fb962056d8` |
| Linux store executable | `22a536e532a10296605a50f86e60714dc960a5ab5cb46b4b2e6b9df9813230bf` |
| Focused Linux store tests | `3405d082fc0780d31b328759a827bd815f84fd919a06323b66b3cf811b8fb9c4` |
| Mounted smoke experiment (`experiment/receipt-witness-cut`) | `7d6883bd5e647d57fb79a54a40dab880087add77` |
| Linux mounted smoke executable | `cd27a3fec3a23f0fb2e7e6258aac59ecfe7b42427935c4841576adf312de02a7` |
| Mounted smoke tests | `b706b3a30ccf30498e49ec29da48770984b642c1cdd82bb7cf6e5a2c12253bf2` |

## Bind the member result to one attempt

A test worker takes an owned duplicate of the admitted member descriptor.
The Pool owner keeps the staged prefix and witness. The worker's result
can reach tail and witness verification only if it matches the original
attempt. The test pauses before `fdatasync`: a separate read-only open
returns the exact predecessor before the worker is released.

Both singleton routes passed five cases on disposable Linux members:
healthy sync, injected `EIO`, witness damage after sync, a successful sync
on a different descriptor, and a lost return after the worker finished.
In the last four cases, the Pool fenced mutations and a read-only reopen
returned the exact predecessor. Removing the attempt check made the
serial route accept the other descriptor's success and move both normal
selector copies. Readback on its own did not reject that result.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Experiment (`experiment/receipt-witness-cut`) | `66132ecfc28077f707543ceed763922dd961e512` |
| Linux store executable | `cad24069aa8de9e0dc16e5534f700fb12d342c1ef11e516875e25da29241f003` |
| Three ten-case runs and five receipt tests | `dbf2ec39384c010b2ecebf2ed42d8fed0c43dcd435c529897eaae6eaffad64d8` |
| Control with the attempt check removed | `09fa407ffe8826c3ea8c2348ff9d35ace69e25e0c35055dd01ea486440db21d0` |

The local test joins a scoped worker. It does not hand the descriptor to
another process, prove that a live worker can be revoked, or return the
native FUSE receiver to dispatch while media work is pending. The
production path still runs inline.

## Keep the Pool fenced when the worker disconnects

The shared checkpoint probe hands a read-only descriptor for the admitted
file-backed member to a separate Linux process. It passes the descriptor
on a private Unix socket, without sending a path. The worker checks the
device and inode. The Pool keeps the checkpoint and verifies the returned
attempt before rereading the tail and witness. A separate read-only open
sees the exact predecessor while the worker waits to call `fdatasync`.

| Worker outcome | Pool outcome |
| --- | --- |
| `fdatasync` succeeds and the worker exits | Select and reopen the exact successor. |
| Worker returns an injected `EIO` | Fence writes and reopen the exact predecessor. |
| Sync succeeds but the returned attempt is wrong | Reject the return, fence writes and reopen the exact predecessor. |
| Worker closes its reply direction before sync | Observe EOF while `/proc` still shows the exact descriptor in the child. Keep the owner fenced until the test kills and reaps the child. Reopen the exact predecessor. |

After each case, a fresh writable owner verified the selected receipt,
synced a new object, and recovered its exact bytes on read-only reopen.
All four cases passed in three runs, along with 14 focused store tests.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Experiment (`experiment/receipt-witness-cut`) | `e256d2d1ea5de2aab8a3bdf37a14980fe6cfcf1d` |
| Linux store executable | `318046b9ffa50559f7ce7744eb46750abebc196724a9dd9cf3a3a1bfcc87f29c` |
| Three four-case runs and store regression tests | `a78f574cc4352498d4c1a9bc937860ca966e6bd228c1cffbb34027c0c981141a` |

The fixture spawns a trusted child per case and waits in the owner. It
covers regular member files. The disconnect occurs before `fdatasync`;
reaping this child does not prove that a shared service can revoke I/O
already submitted to a device. Native FUSE dispatch, sharing across Pool
owners, and the block device path remain to be tested.

## Retain a checkpoint after its inputs go away

The parked singleton checkpoint owns the bounded dependency bytes and the
staged append debit. A Pool test overwrote and dropped the input buffers
before settlement. Publication and reopen returned the originally funded
root and dependency bytes. Clean cancellation restored the staged debit
without advancing the append frontier. Dropping another funded checkpoint
without restoring its staged debit fenced the writer and kept its charge
until reopen. The later write did not inherit that charge.

Three Pool tests and two gated member tests passed. The existing private
FUSE fixture also passed three successful and three injected `EIO` runs
with the owned checkpoint. A kernel write reached the reserved successor
slot during the held member barrier. On success it still needed its own
sync. On failure both calls returned `EIO` and reopen returned the exact
predecessor bytes. This fixture does not route the ordinary daemon.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Experiment (`experiment/pool-close-cohort`) | `9b3620bd36f1b9f29499599a9faea5e928ad444b` |
| Pool test executable | `ffe2e543476928d7791caf52814466428b7f17cf39afa63c7356fe9a8c8fca4f` |
| Pool and member tests | `85f94956c7149f57c360af8619221c6e065639272dcbe90ccfdb10aa57cd56bc` |
| Mounted fixture executable | `1e67aa1b57efa618b89b7a076138673915e6d976d901db27a57bdacd6d761672` |
| Six mounted runs | `b39f427b4f7c8bd8e3f4a04bdeda58a5d96bcd16723f92de8ba140adcc354f22` |

The trial copies only the already bounded checkpoint inputs. This is not a
performance result. The request path still needs an owned Store submission
and completion; the ordinary FUSE daemon still waits inline.

## Keep the Pool with the owner during member sync

The shared singleton checkpoint can stage its dependencies, root, and
witness before starting the member `fdatasync`. The worker gets only an
admitted descriptor and a one-shot identity. The owner keeps the staged
bytes and debit. It rejects a result from another Pool without releasing
the pending turn, then verifies the exact prefix and witness before
selection. Fourteen focused store tests passed, including a real
read-only reopen before selection and refusal of an intervening sync or
write through the original Pool.

In the private Linux FUSE fixture, the owner started the checkpoint and
held only the worker before the syscall. An independent read-only reopen
saw both predecessor files. The receiver admitted a later kernel WRITE
into its precharged slot before the worker was released. The Pool and
its mutable Store did not move to the worker.

| Ending | Exact result |
| --- | --- |
| Member sync succeeds | The first `fsync` completes. The later write needs its own `fsync`. Reopen sees both new files. |
| Inject `EIO` before the member syscall | Both requests fail. Reopen sees both predecessors. |
| Kernel interrupts the admitted WRITE | WRITE returns `EINTR`. The first `fsync` still completes. Reopen sees the new earlier file and the old later file. |

Each ending passed three times on fresh members. The fixture joins its
worker outside FUSE dispatch. It does not exercise completion collection
in the ordinary daemon, a host-wide queue, or a worker lost during an
issued syscall. It establishes no performance result.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Experiment (`experiment/pool-close-cohort`) | `6d58ac0598058aa3590961cc852c3c2980b4f85f` |
| Linux store executable | `0df03c545403b3d88a561172392b7c1cb80355a97cf6f8877f114e18682d4ba3` |
| Focused store tests | `7ab89f716d3598439c39cf75097d66cd1661bb15a89875df51503e950d272c78` |
| Mounted fixture executable | `2bd74263c6bb934726b34f3889d23d860c3e2b58e166ad145310f255648d928e` |
| Nine mounted runs | `5c272bb4e205a6b19f2aa2a37bd3f46711dab102370d67b148c1eb6fd3bf5018` |

## Dispatch a native read during the member wait

The test mounts the real `FuseVfsAdapter` through the native Linux
receiver. An ordinary kernel `FSYNC` reaches a test-only branch that
stages the singleton checkpoint and retains its reply. A test worker
holds the admitted member descriptor before `fdatasync`. With direct
I/O and atime updates disabled, a normal `READ` on another open inode
returns the expected bytes before the worker is released. The test
keeps the file handles open so `FLUSH` and `RELEASE` cannot wake the
receiver while it collects the `FSYNC` result.

| Ending | Observed reply and recovery |
| --- | --- |
| Member sync succeeds | Completion readiness wakes the receiver without another FUSE request. `FSYNC` succeeds and reopen reads the new file bytes. |
| Pre-syscall `EIO` | `FSYNC` and teardown report `EIO`. Reopen reads the predecessor. |
| Completion stream closes while the worker still holds the member | `FSYNC` returns `EIO` before the worker is released. Another peer read succeeds and the adapter refuses a write with `EBUSY`. The owner retains the staged turn until the job ends. Teardown reports `EIO` and reopen reads the predecessor, even though the worker eventually syncs the prefix. |

Each ending passed three times with fresh regular-file members on Linux
`7.0.0-44-generic`. Read-only reopen during the first wait confirmed the
predecessor in every run. The adapter still owns selection. This test
does not enable the path by default, exercise loss of an issued syscall,
or demonstrate host-wide worker capacity or matched performance.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Experiment (`experiment/pool-close-cohort`) | `14ea5c211e1969ad31e5c9eb76dc386a589a544f` |
| Adapter test executable | `997721df2ada88e79cb05703c096bc0a93fdb8ddc876abc7cb0256527671f76b` |
| Nine mounted runs | `699644e3faa7c90e902fa5adc0f7eb4fb82b1e82d5e77e633273675e112db881` |
| Twenty-one focused adapter regression checks | `1ae261ec85db49702973b75ad3ef7fdde823d93620ca74dc10dd13c4967d89b6` |

## Hold one native write for the next checkpoint

While the member sync waits, the real Linux FUSE adapter can hold one
4 KiB overwrite of another open file under the experiment flag. The
adapter checks the handle and limits the request to a full overwrite of
an unchanged, clean file. It takes the existing dirty-data permit and
physical append credit. It neither edits the live inode nor replies to
the write until the first checkpoint settles.

| Ending | Observed reply and recovery |
| --- | --- |
| Member sync succeeds | Both requests succeed. An independent reopen sees the new first file and the old peer file until the peer gets its own `fsync`. |
| Inject `EIO` before the member syscall | Both requests return `EIO`. Reopen sees both predecessors. |
| Close the completion stream during the member wait | Both requests return `EIO` before the worker is released. The Pool keeps the unpublished checkpoint until the worker ends. Reopen sees both predecessors. |
| Interrupt the admitted write | Only the write returns `EINTR`. The first `fsync` succeeds. Reopen sees the new first file and the old peer file. |
| Use two inodes on the same reconciliation stripe | Both requests succeed. The adapter releases the first inode's stripe before it installs the successor, so the two inodes do not deadlock. |

Each ending passed three times with fresh regular-file members on Linux
`7.0.0-44-generic`. Seventy-six focused adapter checks passed. The trial
uses a test-only provider. It does not qualify concurrent namespace
changes, general write admission, host-wide worker capacity, or matched
OpenZFS performance.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Experiment (`experiment/pool-close-cohort`) | `85d6f8bbc47f1702144a51e945ef67bb18a862e5` |
| Adapter test executable | `c8eec92b8784856e09f5657ca66f216fb5892a16653be55d7d0839038e704897` |
| Fifteen mounted runs and 76 focused adapter checks | `5abca3b10ecc70b9a57277a17cc3270a0174a84cffbe60705052307a04f85552` |

## Share member sync capacity across Pool processes

Two independently owned native FUSE mounts used the same Linux
member-sync service with two workers. Before entering FUSE dispatch,
each test owner reserved a slot. The service received a read-only
member descriptor, not a path or a Pool handle. The owner matched the
result to its attempt and kept the authority to verify and select the
checkpoint.

With the first member held before `fdatasync`, its mount served a peer
read and a read-only import still saw the old root. A third reservation
was refused while both slots were held. The other Pool then completed
`fsync` and reopened with its new bytes before the first member was
released. The freed slot accepted another reservation while the first
member was still held.

Three runs completed both syncs. In three more, the service closed the
first reply stream while its worker still held the descriptor. That
mount returned `EIO` and refused a write. Its teardown waited on a
separate custody pipe until the worker dropped the member, even though
its reply stream had already reached EOF. After the worker finished,
reopen still found the first Pool's predecessor. The other Pool
recovered its new bytes in all six runs.

The trial uses a private socket, trusted workers, and disposable regular
members. It reserves capacity outside the callback. It does not qualify
production admission, owner process death, a worker lost during an
issued syscall, foreground worker routing, or OpenZFS performance.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Experiment (`experiment/pool-close-cohort`) | `91bf0e2c0b645b0bb4161af89d98cabe17c8a106` |
| Linux adapter executable | `b9417c3349fa140c45d0796223f8ab951584378a401ea5e90c20e789f4b43204` |
| Six paired runs and 74 adapter checks | `cb5fb7e5bff3f7e4391907d06e7ccab34a3c1a2a9114197e5be331cd8d05ef33` |
| Five mounted local-provider regressions | `413e4e7b7eea5e629266bb8bf7530b7f678043fa0ed785dddd87b151a0cf4e4b` |

## Fetch native read payloads through a shared service

Two independent Pool processes issued 128 KiB no-atime `O_DIRECT`
reads through their native FUSE mounts. Both owners used the same
bounded, two-worker read service. Each owner admitted the exact open
handle and selected a window from its existing authenticated read
view. The owner sent a read-only member descriptor and positioned
frame ranges. The worker returned a sealed byte image. Before replying,
the owner checked the attempt, member custody, frame integrity,
placement receipt, and file content.

In six paired runs, the first mount served a peer read while its shared
worker was held before the member read. With both reservations in use,
the service refused a third reservation. The second mount finished its
request before the first worker was released. In three runs, the second
mount returned its expected bytes. In three others, the worker damaged
the returned frame and the owner returned `EIO` without changing the
caller's buffer. After the second worker finished, the service accepted
another reservation while the first worker was still held.

The trial uses a private socket and regular-file members. It routes
only the qualified payload reads. Manifest and initial receipt reads
still run in the owner. It does not qualify simultaneous saturation
of the read and write services, general admission, or a performance
improvement. The [Rocq model](../../proofs/local-root/SharedReadReply.v)
checks the logical reply conditions and distinguishes a closed result
stream from terminal custody. It does not verify the implementation.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Experiment (`experiment/pool-close-cohort`) | `0f058c896b5aa869bbd29dc94ae3a8b94d8387fd` |
| Linux adapter executable | `b4afd863f066907c35851bf9ea72a6e4cf7eca9fb76fee0fba9a3d53a185cb7d` |
| Six paired runs and 89 focused adapter checks | `3aa801960f5afb79a699e5da349be226beae4f6bd87891d595910f84c087f45d` |
| Broader read and directory sweep: 110 passed, one failed | `0f64fe8ccbf5a422fcd683b50913893dd2d5e8fef7d08127d11b190ca6eebad8` |
| Directory `StaleCursor` failure reproduced on the preceding revision | `1cd9fb2778b4a70e1df4bf82835d988375b3885408c8d669f3e5c763434526b8` |
| Rocq 9.3.0 assumption check | `e48860f73316a42d574e923cda848bcb6d474abd18fef10499e88630d5a78335` |

## Settle a checkpoint while the read service is full

Two native FUSE mounts shared the bounded read service. One read held
a worker before member I/O, and the other mount reserved the remaining
slot. The service refused a third reservation. During that interval,
the first mount sent `fsync` for a disjoint, previously dirtied file to
the separate member-sync service. An independent read-only import saw
the old file bytes at the member barrier and the new bytes after `fsync`.
The held read worker had not been released when the sync reply arrived.

The FUSE receiver polled both completion descriptors and the kernel
request device. In three of nine paired runs, the read worker closed
its reply stream while both jobs were pending. The read returned `EIO`
without writing to the caller's buffer. The Pool completed the sync
and retained the read pin until the worker released the member. Mount
teardown waited for that release. Three runs returned clean reads on
both mounts; three more rejected a damaged read result on the second
mount. All nine recovered the expected bytes after the checkpoint.

The fixture still uses reservations acquired before FUSE dispatch. It
exercises direct-read payloads and an `fsync` member barrier. It does
not move ordinary write bodies to a host service, qualify general
admission, or measure performance.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Experiment (`experiment/pool-close-cohort`) | `31acd832187e8543e75c0905c8f4af1746e22dc6` |
| Adapter source for the combined run | `bf5d1f17a4dec902dc4558a5a03329a3fe929159` |
| Linux adapter executable | `e67de148aa73d9e9575db92d716fe661f014d02ab4a8fe76001c6a21da76b462` |
| Nine paired runs and 89 focused adapter checks | `30d9081b625b340a85a84f2c19eecc5f714476ede024b16969328e8939f8c1a3` |
| Six paired sync-only regression runs | `b84efb469d294ef2b7813aa88d5a66a0108deb56c53f1dcd1649aa3c33079278` |
| Final FUSE crate: 1,698 unit checks and three mounted loss checks | `77186ae709bd86cf60c7ab7789f65cb6611d30c3390ce8252cfd3a818024b50f` |

The final experiment commit changes only the standalone mounted FUSE
fixture's EOF assertion. A closed stream can report `UnexpectedEof`
from the collector or `BrokenPipe` from poll. The fixture accepts both
and still verifies the exact `EIO` replies and close behavior.

## Measure on-demand read handoff

The native receiver can request a read slot as the kernel read arrives.
It polls the grant instead of blocking for it. It rechecks the handle
and pins the member generation after the grant. In three runs with
both service slots held, the mounted read returned `EAGAIN` and left
the caller's buffer unchanged. After the slots freed up, eight reads
on the same handle returned the expected bytes in each run.

The shared path was slower in all six matched pairs. Both modes used
the same test binary, a fresh regular-file member, the same committed
1 MiB file, and one no-atime `O_DIRECT` handle. Each run warmed up with
32 sequential 128 KiB `pread` calls, then timed 512 calls cycling across
eight offsets with one call outstanding. The runner alternated which
mode ran first and checked every returned buffer. These measurements
include the FUSE round trip and represent a warm backing-file workload,
not cold-device throughput or an OpenZFS comparison.

| Path | Median run p50 | Median run p95 | Median run p99 |
| --- | ---: | ---: | ---: |
| Existing direct path | 0.724 ms | 0.805 ms | 0.866 ms |
| On-demand shared service | 1.112 ms | 1.236 ms | 1.413 ms |

Across the six shared runs, the owner measured a mean of 108 µs for
the admission round trip, 89 µs for owner preparation and submission,
194 µs from submission to completion collection, and 644 µs for
collection, verification, and reply. These intervals include warmup.
They do not isolate the cost of each syscall or identify how much of
the verification time is new. This per-read connection and sealed
image remain experimental. The result leaves open whether a reusable
transport or concurrent workload can make the shared path worthwhile.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Experiment (`experiment/pool-close-cohort`) | `06442fed7ba3602891e5cce01a286084124e499a` |
| Linux adapter executable | `e4ff086fbbdc2da6d8cffb0924196de75b8d65ea00aa2c1968d4deebf61b703c` |
| Three capacity tests, six paired timings, and 15 focused read checks | `fd517c71415583dc07eb48fd362ae312fd16287dc4c5871f55cfba20a915f08b` |
| Nine combined read/sync regression runs and 89 focused adapter checks | `30b11d33d04b21be5da2c3b184f3dac1ed0ccb4377a2d576fa7e5b5d273c52be` |

## Prepare a mounted write in the shared service

Two independent Pool processes sent ordinary mounted `pwrite` bodies
to the same two-worker codec service. The fixture overwrites the first
128 KiB chunk of a clean two-chunk file. The service receives sealed
bytes and codec parameters. It receives no member descriptor, storage
key, or root authority. The Pool checks the returned body against the
original bytes before admitting the write through the existing VFS path.
It binds the result to the live inode version and materializes the chunk.

While the first worker was held, reads on its mount returned the old
chunk and the bytes of a separate file. A separate reservation occupied
the last slot. The second mount's write returned `EAGAIN` at capacity.
On retry after the reservation cleared, the second mount could finish
while the first worker was still held. In three pairs the second write
succeeded. In the other three pairs a damaged codec body returned `EIO`
before admission and left the selected bytes unchanged.

Read-only imports saw the predecessor even after successful `pwrite`,
and saw the new chunk after `fsync`. Each import preserved the untouched
second chunk. The worker used two valid Zstandard frames in place of
the local encoder's single frame. For all nine successful writes, the
importer followed the selected manifest and receipt and found the exact
worker body. This check distinguishes remote preparation from a local
fallback. The [Rocq model](../../proofs/local-root/SharedWriteBody.v)
separates a candidate, live admission, and durable selection. It does
not model errors between live admission and materialization.

The fixture excludes other mutations while preparing the write. It
leaves member writes, allocation, and root publication with the owner.
The next trial adds a fence for failures after live admission.
A later trial covers codec reply loss and kernel interruption before
admission. Matched write performance remains unqualified.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Experiment (`experiment/pool-close-cohort`) | `a45182064d34e32f30aee654f8e7eb44fddf6324` |
| Linux adapter executable with `data-policy` | `2ab63b762568562399dc4de23a746a5cb40f1b497029a663fc8d7b85c7544ab2` |
| Six paired mounted writes and 74 focused checks | `a2f2e935b0aaaa4032e3587c4c51afa9461ed8fa17dab3978e2a47d545c57301` |
| Nine paired read/sync regressions and 89 focused checks | `f9674337dbcf0466f4beb67ff13798498cbb073b71e32156328762ecc2df278c` |

## Fence failed writes before root selection

A failed prepared write can leave admitted bytes in a dirty buffer or
materialized in an unselected chunk. The trial starts from a clean Pool
with deferred writes. It rechecks the clean state and exact predecessor
before admission. Materialization stages the chunk without selecting a
root. On error after admission, the Pool requires reopening and the
adapter refuses further requests except handle and reference cleanup.
The owner uses its existing reopen fence to block publication during
normal shutdown and destruction.

The Linux matrix held a separate Pool's write worker throughout each
fault. In three pairs the second write failed after buffering but before
materialization. In three pairs it failed after materialization but
before root selection. The mounted request, retry, `fsync`, and `close`
returned `EIO`. The teardown barrier also reported `EIO`. Read-only and
repair-enabled reopen recovered the exact previous bytes, including the
untouched second chunk and peer file. The other Pool still completed its
write. Six further pairs covered healthy writes and damaged results
that fail before admission and do not fence the Pool.

In a separate control build, removing only the owner fence left the
adapter's refusals intact, but the normal FUSE teardown reported success
instead of `EIO`. The control stopped at that assertion; it did not
check the resulting media. The control is not on either branch.

The [Rocq model](../../proofs/local-root/SharedWriteMaterializationFence.v)
checks the two pre-selection faults and the separation between
materialization and durable selection. This is a reopen contract for a
clean starting Pool, not a way to roll back one request inside an active
commit group. The trials inject errors at owner boundaries. They do not
simulate partial device writes or loss of the final selector barrier.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Experiment (`experiment/pool-close-cohort`) | `cf80715e7cdb31c658f7390488f23bec2d9015db` |
| Linux adapter executable with `data-policy` | `bba8d29c8e01cd4f496a398dafcc037b774d1525a58c69fee53c3681228c082e` |
| Twelve paired mounted writes and 74 focused checks | `57da7297c3e4c4afe74d8b1ac80357e0188f797702030989f46c51031a63e9da` |
| Nine paired read/sync regressions and 89 focused checks | `991c4654127cd7ce361612ec303b5df4d7e5c9886f45b0bf4e195d393f759d5d` |
| Control with owner fence removed: teardown unexpectedly succeeded | `cd4ac57b8b11d629059d22816dde6deab539d5a1f397099408fc014e3c468967` |

## Retry a write after codec reply loss or interruption

A mounted write can fail before the Pool admits any dirty bytes. In
three paired Linux runs, the codec worker closed its reply stream but
kept the input bytes and its worker slot until released. The mounted
`pwrite` returned `EIO`. A retry got `EAGAIN` while both workers were
still occupied. The caller could `fsync` the old state and then retry
on the same open handle once the worker released its slot.

In three more runs, the client signalled its blocked `pwrite` thread.
The fixture observed a real `FUSE_INTERRUPT` for that request before
allowing the worker to return a valid result. The Pool refused the
result and the syscall returned `EINTR`. The test does not require the
worker to stop immediately when the kernel signals interruption.

In both cases, the live mount and a read-only import returned the old
bytes before retry. The new write used different bytes from the failed
one. The other Pool's worker remained held until the retry completed
and `fsync` selected the new bytes. A repair-enabled reopen also found
the retry's exact bytes and the untouched second chunk and peer file.

A control build removed the abort check after codec completion. The
kernel still delivered the interrupt, but `pwrite` returned 131072
instead of `EINTR`. The test stopped at that assertion. The control
build is not on either branch.

The fixture still handles one qualified 128 KiB overwrite at a time.
It does not test a whole service process crash, a client with multiple
outstanding writes, or performance.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Experiment (`experiment/pool-close-cohort`) | `3dcedc0bca9d8d7e4334239fb8c04014ec5b3fa0` |
| Linux adapter executable with `data-policy` | `acda8f8664a2fef3007a25d745b719ddc4c63d35c8379b8e17153e3b6f19c80e` |
| Non-restarting signal shim | `bfbf6f184d53b18f00ef8c306251272026c946d740f687530de85981b107d103` |
| Eighteen paired mounted writes and 74 focused checks | `4a70afed62166266333b7aaa6c514f27f22998f19839eb1a4404fbda34bba5a3` |
| Control without the post-codec abort check | `c63e58775304dd76d8e75eec29205727989f6fa8688f28e6a5582bca94a8ce54` |

## Measure shared write handoff

The shared codec path did not improve a serial, durable overwrite
consistently enough to enable it. In all twelve pairs, median `pwrite`
took longer because the shared path also materializes the chunk before
replying. The existing path can leave that work for `fsync`. The
comparison therefore uses the full `pwrite` plus `fsync` cycle as its
primary result. The syscall split does not isolate transport or codec
cost.

Each arm used the same Linux adapter binary, Zstandard level 3 and a
fresh 512 MiB regular-file member on the guest's ext4 filesystem. One
buffered FUSE handle overwrote the first 128 KiB chunk of a two-chunk
file. Each `pwrite` was followed by `fsync` before the next write. The
runner alternated arm order across six pairs per input. Each arm ran
eight warmup cycles and 64 measured cycles. The compressible input
produced a 22-byte body. The dense input exercised the same encoder,
but fell back to the full 128 KiB body. Before unmount, a read-only
import verified the final selected body's exact encoding and plaintext,
including the unchanged second chunk. A repair-enabled reopen repeated
those checks after unmount. Imports and payload generation were outside
the timer.

| Input and path | `pwrite` p50 (ms) | `fsync` p50 (ms) | Cycle p50 / p95 / p99 (ms) | MiB/s |
| --- | ---: | ---: | ---: | ---: |
| Compressible, existing | 0.588 | 10.499 | 11.080 / 24.470 / 54.514 | 9.911 |
| Compressible, shared | 4.144 | 10.978 | 15.052 / 25.387 / 29.433 | 7.563 |
| Dense, existing | 0.618 | 13.568 | 14.225 / 22.727 / 25.221 | 7.661 |
| Dense, shared | 6.387 | 9.530 | 16.060 / 21.463 / 25.331 | 7.493 |

The table reports the median of each arm's six per-run statistics.
Cycle percentiles are computed from paired syscall sums, not from sums
of syscall percentiles. Throughput divides the 8 MiB of measured
payload by the sum of measured cycle times. Taking ratios within each
pair gives a median change in cycle p50 of +3.2% for compressible input
and +14.5% for dense input. Paired throughput changes ranged from
−32% to +36% and from −68% to +37%, respectively. The guest showed
large I/O stalls in some runs. An earlier batch stopped during the
fifth pair, before all rows were available; its results are excluded
from the table.

This test neither measures concurrent scaling nor compares against
OpenZFS. It starts each write from a clean owner and includes both
service handoff and the owner-side verification and materialization.
A replacement should demonstrate progress with outstanding writes and
use a lower-cost data path before another matched performance decision.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Experiment (`experiment/pool-close-cohort`) | `f97db75f264e90fb76b83c8263007d16a303af24` |
| Linux adapter executable with `data-policy` | `3f99a0e74b3d3339f0ff5d94344799cbc27f4e674a662b2296fc4881cae0282c` |
| Complete 24-arm timing log with raw syscall samples | `ccb4d6c88aaee2fdd69e9b19c51b3c8caeb2018aa0691b5d3e44b9afbde404e2` |
| Incomplete first batch | `69d656e14eeea6da94829155319502777ef19f9965a3c441517dbe50e1145b7d` |
| Eighteen paired write regressions and 74 focused checks | `25309906dcb249ac01ff591d40d5216fd0bfd6ff129d5e9ab574490f27793f6b` |

## Reuse the write connection

The write service can reuse one connection per mount without reserving
a worker when the connection is idle. One listener accepts up to four
live channels. Two shared workers perform codec jobs. Each connection
can have one request outstanding. The client sends a bounded sealed
image with its request; the service returns either the prepared image
or a capacity refusal on the same connection. This removes connection
setup and the separate grant round trip for each write, but still
creates and copies sealed images. The worker never gets a Pool member
or publication authority.

In twelve paired Linux cases, one mount served reads while its worker
waited. A third connection held the remaining worker. The second mount
received `EAGAIN` and retried on its original connection after that
worker finished. Three pairs exercised healthy writes, three rejected
corrupted codec results, and six covered the existing pre-selection
fences. The successful cases recovered the worker's exact encoding;
the rejected requests left the old bytes intact. The previous
one-shot write and read/sync matrices also passed. They do not qualify
reconnection after persistent session loss.

The timing test compared the existing write path, the one-shot service,
and the persistent session in the same binary. It used the serial
workload above with six groups per input, each rotating the three arm
positions. All 36 runs recovered the final exact bytes and encoding.

| Input and path | Cycle p50 / p95 / p99 (ms) | MiB/s |
| --- | ---: | ---: |
| Compressible, existing | 10.059 / 12.600 / 15.607 | 12.205 |
| Compressible, one-shot | 10.958 / 15.940 / 17.654 | 10.988 |
| Compressible, persistent | 11.362 / 14.288 / 17.383 | 10.989 |
| Dense, existing | 13.046 / 18.901 / 20.261 | 9.149 |
| Dense, one-shot | 13.721 / 18.633 / 20.076 | 9.137 |
| Dense, persistent | 13.511 / 20.048 / 21.011 | 9.016 |

As above, the table takes the median of each arm's six per-run
statistics. Within groups, the median change in cycle p50 for the
persistent session was +0.9% for compressible input and −2.6% for dense
input relative to the one-shot service. Relative to the existing
path, the changes were +14.2% and +5.8%. Keep the candidate off by
default. The comparison does not isolate codec and copy costs or
qualify parallel writes within one Pool. The finite listener has no
idle or operation deadlines, nor a reconnect policy.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Experiment (`experiment/pool-close-cohort`) | `23e5a3bf3e78eeafd9b4735463f1ba23a1c97189` |
| Linux adapter executable with `data-policy` | `4e96853fdd04dd0a6ba9137b31221754e9de01824f97c91466a480ba4ff7fe1e` |
| Twelve paired persistent write cases and 74 focused checks | `008a7cbbbd3201ba9364e1d399006241c79a33311e7a1bded967d3ac4516acc4` |
| 36-run timing log with raw syscall samples | `74c92ffce1fff1ffc6e9217c00268d45acd2ec7fae0f65e75e172e11d069ef7e` |
| Eighteen paired one-shot write regressions | `dbe253fe6dc6d38b24ee18f66731e9b81fbcc6baa8ab491e668f3f46d23cf773` |
| Nine paired read/sync regressions and 89 focused checks | `fbd25af9781dcefa7ae942dd4d055d7cfcb8b85e091a0d7d54297b31188fba28` |

## Prepare two writes in one mounted Pool

Two ordinary buffered `pwrite` calls to different, already-open files
reached separate codec workers in the shared service. Both overwrote an
aligned 128 KiB first chunk of a two-chunk file. An unrelated 4 KiB read
finished on the same mount while both workers waited. A second write to
the queue head's exact range returned `EAGAIN` after the original
`pwrite` replied but before its `fsync`. The test does not claim that
Linux dispatched concurrent buffered writes to the same inode.

The fixture released the later worker first and observed its ready
result in the adapter. Neither the worker nor its ready result could
change the selected root. The owner admitted and materialized the
first write, then selected it on that handle's `fsync`. A read-only
import saw exactly the earlier overwrite and the later file's old
bytes, even if the later `pwrite` was now admitted. In three healthy
runs the second `fsync` selected the later overwrite. In three other
runs a real kernel interrupt marked the exact later request after
preparation. That `pwrite` returned `EINTR` and the earlier overwrite
remained the only selected change. Read-only imports and repair-enabled
reopens checked exact file contents, unchanged tails and peer data, and
the exact distinct worker encoding for each selected overwrite.

The ordering control changed the queue to choose any ready result.
It let the later write dirty the owner before the earlier write could
enter. The clean-owner check then rejected the earlier `pwrite` with
`EIO`; the test failed there. The control did not reach a successful
`fsync`, so it proves nothing about control media recovery. The
[abstract pair model](../../proofs/local-root/OrderedPreparedWritePair.v)
checks the owner gate, the selected prefix and cancellation before
admission. It does not model kernel dispatch or storage persistence.

This test uses two bounded channels from one mount to the same write
service, with no mount-local workers. The fixture serializes admission
and forces a successful `fsync` between the two admissions. It does not
qualify an overlapping dirty transaction, deadlines, service restart,
crash recovery at selector write, or concurrent throughput. Its
unrelated read uses the ordinary mount path; it does not demonstrate
simultaneous use of the experimental shared read and write services.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Experiment (`experiment/pool-close-cohort`) | `f6cdacd012dcfdf8704ae5dae38871735ae6ff68` |
| Linux adapter executable with `data-policy` | `1a1c5f1b08c13fdf147a0d95765cb72f9386a54c6899eac22c120d9a3c3df3c4` |
| Six mounted ordering and cancellation cases | `ae1a21880facdd004c51945436b34c02cce0a9a10c2646c1760e94723b910ae9` |
| Out-of-order admission control | `a9cdba4ea84c2c3bbd4da6f9061518e090585ba02aecd898c065e2d982ca7028` |
| Thirty paired write and nine paired read/sync regressions | `540529d714ec8a029e5803da073f969036bbbfa89e3471e10b56108f1c51eecc` |

## Preserve an acknowledged write after service death

In three Linux runs, the first buffered overwrite completed and its
actual `fsync` returned success. A separate read-only import confirmed
that overwrite was selected. At that point the second write was still
waiting on the codec worker. The runner killed the exact codec-service
child with `SIGKILL` and waited for its exit. It did not kill either the
mount or the Pool owner.

The pending `pwrite` returned `EIO`. Another `pwrite` on each
already-open file also returned `EIO`, including on the channel that
had been idle at the time of the kill. The mount did not switch to a
local codec path. Reads of both files and their peer returned the
expected bytes, and the mounted handles still accepted `fsync`.
Read-only import and repair-enabled reopen recovered only the earlier
overwrite, with its exact selected encoding and untouched tails and
peer data. The same binary passed three healthy and three kernel
interrupt cases from the two-write fixture.

This test covers service death while a write is outside the owner. It
establishes no reconnect or replay behavior and does not cover death of
the Pool owner or power loss during publication.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Experiment (`experiment/pool-close-cohort`) | `33e3de9137539e1cbfa327b6f8651ef2bf38e258` |
| Linux adapter executable with `data-policy` | `778ae995dbce29b3a7759e93eb30990c673c63f9697ba804afdaadbd5816a75b` |
| Nine mounted cases, including three service deaths | `af9e817f16201ad3d5bac4c4ae34826a03524b465a829089a8257318a67d99c5` |
| Isolated Linux runner | `95f8c3e85139ea08d73ab69dd785e007dd371618810b6b941f0a1d5d698224e2` |

## Group two writes behind one sync

Two ordinary buffered 128 KiB overwrites to different files returned
success before either caller called `fsync`. The later request prepared
first in the shared codec service. One Pool owner staged the writes in
submission order. It checked the selected root, open commit group,
and predecessor inode before admitting the second write. The successor
also had to match its own inode and codec contract. The fixture allowed
no third write or competing mutator.

| Second write | Before `fsync` | Outcome and recovery |
| --- | --- | --- |
| Valid result | Both writes visible through the mount. A read-only import saw the original root and bytes. | One `fsync` used the existing mount-wide barrier. Subsequent import and repair-enabled reopen saw both overwrites. |
| Corrupt result | The second `pwrite` returned `EIO` before admission. Import still saw the original root. | The first handle's `fsync` succeeded. Import and reopen found the first overwrite and the old second file. |
| Fault after materialization | The second `pwrite` returned `EIO`. The first had returned success from `pwrite`, but had not reached a durability barrier. | The owner fenced writes. `fsync` and teardown failed, and import and reopen found the exact original root and bytes. |

Three runs per case checked exact file data, unchanged tails and peer
bytes, and the worker's distinct encoding for each selected overwrite.
The earlier separate-sync cases also passed. A control made the second
write select the group before a caller barrier. Read-only import found
new bytes where the test expected the predecessor and failed the test.
The [abstract model](../../proofs/local-root/GroupedPreparedWritePair.v)
checks the selection boundary and distinguishes refusal from a fence.

The fixture promotes a qualified `fsync` to the existing mount-wide
barrier. It does not change ordinary production `fsync`. Two fixed
inodes, deferred commit, and exclusion of background and unrelated
mutators are prerequisites. It does not test crashes during root
selection, deadlines, group-seal scheduling, or concurrent throughput.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Experiment (`experiment/pool-close-cohort`) | `98e94c6f1eae1920f0ffa52192c47fe3072f54c7` |
| Linux adapter executable with `data-policy` | `f16c13bebf4ab84cf555c1af4ecf294b346e52c960156a6683afd7634aabd2d9` |
| Eighteen mounted cases, including nine grouped cases | `e3876566f33fb5e34730cefc80b59320d02759ae9367aaac73d1c6d9b369ef47` |
| Early-selection control | `239fe184dfe5c3bd0b40a706b5cfa1a2d82217ec7c60a0788a236093f8c9883d` |
| Thirty paired write and nine paired read/sync regressions | `bc86ff2f6b7bc2e5c0e1b93adeed40609c147c324fa2200c4b253c50703d15e8` |

## Measure grouped write throughput

The shared codec path did not beat ordinary buffered writes when both
arms selected a group after the same two overwrites. The shared path
returned `pwrite` later and spent less time in the final barrier. The
full durable cycle is the basis for comparison.

Each Linux run used two concurrent clients on one mount. The clients
overwrote the first 128 KiB of two separate files and waited for both
write replies. They then issued one `fsync`. Both arms used the same
adapter binary, deferred commit, Zstandard level 3, inputs and fresh
512 MiB regular-file member on guest ext4. The runner alternated arm
order across six pairs per input. Each run included eight warmup and
64 measured groups. The shared arm used two persistent connections
and staged both results in submission order.

The test adapter sent the mounted `fsync` through the same existing
mount-wide barrier in both arms. The initial `syncfs` smoke test
returned success without reaching that handler on this guest; no
samples from it enter the comparison. The final test counted exactly
one successful barrier per group. Read-only import checked the exact
old root and bytes before the first barrier and the new bytes after
it. Read-only import and repair-enabled reopen also verified the last
pair's exact encoded bodies, payloads and unchanged tails. Those
checks and payload generation were outside the timed samples.

| Input and path | `pwrite` p50 (ms) | Both write replies p50 (ms) | Sync p50 (ms) | Durable cycle p50 / p95 / p99 (ms) | MiB/s |
| --- | ---: | ---: | ---: | ---: | ---: |
| Compressible, ordinary | 0.703 | 1.014 | 13.268 | 14.271 / 18.131 / 21.145 | 17.375 |
| Compressible, shared | 3.533 | 4.698 | 10.349 | 14.825 / 17.018 / 21.458 | 16.873 |
| Dense, ordinary | 0.711 | 1.004 | 17.309 | 18.294 / 21.519 / 28.785 | 13.641 |
| Dense, shared | 6.749 | 8.799 | 10.326 | 19.042 / 22.024 / 27.713 | 12.988 |

The table reports the median of six per-run statistics per row.
Throughput divides measured payload bytes by elapsed group-cycle time.
Within pairs, the median change in cycle p50 was **+3.5% for
compressible data** and **+3.9% for dense data**. Throughput changed
by **−2.4%** and **−4.1%**, respectively. The syscall split does not
isolate codec, transport, verification or publication cost. This is
a TideFS-only comparison with two writers and an explicit barrier for
every pair, not a scaling curve or a matched OpenZFS result.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Experiment (`experiment/pool-close-cohort`) | `1fb39050607dd8c9dd08f9767d9776ac07da6193` |
| Linux adapter executable with `data-policy` | `4b25d4ede6d5dd4b68f1f68deb3c49926e1fa8b6162ebe0b738b309e2a91bdd9` |
| 24-run timing log with 1,536 raw group samples | `b2d5ef40a2d67bafb40167512064c2575a86ad703d0a5a0f7e98665151e1da0d` |
| Eighteen cohort, eighteen paired write and nine paired read/sync regressions | `bcbca8f3e743ba4fde54e57b0e07e9376f25a61b7e309894f824dab20de3239c` |

## Measure staging and publication

Serial materialization took more time than any other measured owner-side
stage before the shared path replied to the two writes. The final barrier
still spent most of its time publishing the root and its dependencies.
Reducing transport copies alone does not address either cost.

The Linux test repeated the two-writer benchmark above with wall-clock
spans recorded in the mount dispatcher and the codec service. The
recorders retained samples in memory and printed them outside the timed
work. Each input and write path had six runs of 64 measured groups.
The parser checked stage counts, that owner write spans fit inside the
write interval, and that root selection was nested inside publication.
It did not add worker spans to owner latency: workers can run in parallel
and the samples do not measure scheduling or queue wait separately.

| Stage | Unit of work | Compressible p50 (ms) | Dense p50 (ms) |
| --- | --- | ---: | ---: |
| Shared input seal | Pair | 0.189 | 0.173 |
| Shared result receive and read | Pair | 0.072 | 0.171 |
| Shared result verification | Pair | 0.204 | 0.049 |
| Shared codec | One job | 0.108 | 0.207 |
| Shared worker read, codec, output seal, and send | One job | 0.236 | 0.391 |
| Shared write materialization | Pair | 2.928 | 6.857 |
| All measured shared owner write stages | Pair | 4.350 | 8.276 |
| Ordinary commit preparation | Pair | 3.187 | 7.366 |
| Shared commit preparation | Pair | 0.050 | 0.054 |
| Ordinary publication, including selection | Pair | 8.785 | 8.576 |
| Shared publication, including selection | Pair | 8.704 | 8.419 |
| Shared root selection within publication | Pair | 3.738 | 3.656 |
| Shared final carrier sync | Pair | 1.184 | 1.159 |

Values are medians of the six run p50s. Materialization includes the
content rewrite and its side-state work. The selection span includes
publishing required dependencies and is not a measurement of a single
selector write. Only shared pre-barrier stages were instrumented; the
ordinary write path's pre-barrier cost remains measured at the syscall.

A second 24-run batch used the same executable with timing disabled.
Durable-cycle p50s were 14.228–19.052 ms with timing enabled and
15.269–22.537 ms in the later batch with timing disabled. The batch
order does not isolate instrumentation overhead from guest and media
variation. Every run used the same counted barrier and checked exact
recovery. The regression matrix also passed on this executable.

Next, split materialization into predecessor and allocation work,
immutable member writes, and side-state updates. A replacement should
reduce owner work under the same durability contract and pass the
selected-root, corruption and failure checks before a promotion trial.
These measurements do not compare against OpenZFS.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Experiment (`experiment/pool-close-cohort`) | `1a7924b5a81bf46b7abb788dee3373bad2f478fb` |
| Linux adapter executable with `data-policy` | `79fdda188749260d1111e20b2aa14ce22036fdde7a25b94d22d3a942621f6680` |
| 24-run profiled batch with owner and worker spans | `e6ce5ca23edb812a10eb9d6cbea61b935cc9aaa99b037a56559348a62d9b1112` |
| 24-run batch with timing disabled | `5be2fb62bc86003e5c1bf498d17421569273b10f9dbad95c17f4e4cde9c791d4` |
| Eighteen cohort, eighteen paired write and nine paired read/sync regressions | `52e7fd145d54635727fed454d2a048433d318fe15306f4ef14fbbf5eae475922` |

## Count member barriers within staging

Grouping two writes under one filesystem root did not group their
member barriers. Both paths sealed each file's new content and manifest
in a separate batch. These seals precede the final filesystem root
selection; they are not additional `fsync` calls from the application.

The fixture used the same six paired runs per input, with 64 groups per
run after warmup. Each measured group had two calls to the strict member
barrier, two strict readbacks and one mount-wide barrier. For the ordinary
path the staging spans ran inside commit preparation. For the shared path
those spans ran before the write replies. The test checked exact selected
and recovered bytes and kept the same durability cadence in both arms.

| Stage, per pair | Ordinary compressible (ms) | Shared compressible (ms) | Ordinary dense (ms) | Shared dense (ms) |
| --- | ---: | ---: | ---: | ---: |
| Predecessor layout | 0.068 | 0.068 | 0.072 | 0.070 |
| Filesystem allocation checks | 0.024 | 0.027 | 0.030 | 0.029 |
| Immutable content and manifest batch | 2.592 | 2.606 | 6.521 | 6.358 |
| Member append | 0.172 | 0.176 | 0.988 | 0.996 |
| Member tail | 0.039 | 0.041 | 0.126 | 0.121 |
| Strict member barrier | 2.175 | 2.179 | 4.343 | 4.194 |
| Strict member readback | 0.071 | 0.071 | 0.751 | 0.718 |
| Side-state plan | 0.014 | 0.014 | 0.018 | 0.017 |
| Owner installation | 0.017 | 0.019 | 0.020 | 0.020 |
| Write buffer finalization | 0.184 | 0.190 | 0.200 | 0.197 |

Values are medians of the six run p50s. The member spans are parts of the
immutable batch. The timer for that batch includes Pool placement and the
manifest encoder; the filesystem allocation span does not. The strict
barrier spans measure elapsed time in the member sync call, not raw device
service time. Durability latency and throughput are not improved by the
instrumentation. This run does not compare the paths with OpenZFS.

The Pool already supports a [multi-parent immutable batch](../../crates/tidefs-local-object-store/src/pool/mod.rs),
and the filesystem uses it for [grouped new small files](../../crates/tidefs-local-filesystem/src/content.rs).
Test the same primitive for two qualified overwrites. Each manifest must
receive only its own leaves and assigned receipt generations. Keep
pre-admission rejection of a corrupt successor independent of the head.
After a failed append, barrier, readback or owner installation, neither
new manifest may become selected from an uncertain batch. Verify both
imports before and after the single root switch. Count one strict member
barrier instead of two, require exact per-file bytes and receipts, and
rerun the same paired durable cycles before widening scope.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Experiment (`experiment/pool-close-cohort`) | `431b28f8e4aad7237b1b83cb1ede8f97afe95e46` |
| Linux adapter executable with `data-policy` | `fd5e0c972e6e3902045145538f1ebec299ff02b487302e8fcc81b45b2c658e29` |
| 24-run stage timing and exact recovery batch | `88752d8a1531f6e9c251a5e4c3dfdac78d1227efd787dceef6d63eb7a2a2f3d0` |
| Eighteen cohort, eighteen paired write and nine paired read/sync regressions | `707e28e81ec061ed1117821aaa56098bbb0ef2b890da1512b6a3e6c2652f1421` |
| Filesystem release check without the probe feature | `d75d103f8e4ad0c5136d9c0413fc4cc575460fce51d53bb0e6b0c4831876f101` |

## Seal two overwrites together

The mounted trial sealed two first-chunk overwrites in one immutable
Pool batch. Each of the two manifests received its own new leaf and
retained its own second chunk. The Pool supplied the receipt generations
and verified the bytes before replying. A subsequent mount-wide barrier
selected one filesystem root. This was a two-inode test on a singleton
raw member with Pool-backed allocation limits, not a production route.

Each benchmark batch ran six repetitions of three arms for both
compressible and dense input, with eight warmup groups and 64 measured
groups per run. All arms used a fresh 512 MiB member, the same allocation
and codec policy, and the same counted FUSE `fsync`. The fixture checked
the old root before the first `fsync`, the new bytes after it, and exact
recovery of both files and codec bodies at the end. The profiler counted
one strict member barrier and readback for the batched arm, against two
for each control. On the shared path, the member-barrier p50 fell from
2.215 to 1.548 ms per compressible pair and from 4.143 to 2.561 ms per
dense pair. Final publication still took about 9 ms per pair.

| Input | Cycle p50: ordinary / two seals / one seal, ms | One-seal throughput vs ordinary | One-seal throughput vs two seals |
| --- | ---: | ---: | ---: |
| Compressible | 16.937 / 15.289 / 14.335 | +12.33% | +5.50% |
| Dense | 18.729 / 19.214 / 20.003 | −0.88% | +11.88% |

The table reports the timing-disabled batch on the fault-qualified
executable. Cycle times are medians of run p50s; throughput changes are
medians of paired differences. Dense throughput versus ordinary varied
from −18.31% to +9.85%, and the profiled batch had a different ranking.
Keep the prototype off `master`; the result does not establish a general
throughput gain or a matched OpenZFS result.

In three mounted failure runs, the test injected a member barrier error,
a strict readback error, or a failure after the first inode installation.
Both writers and the subsequent `fsync` returned `EIO` in each run.
Read-only and repair-writeback imports recovered the exact old root and
both old files. The [model](../../proofs/local-root/SingleMemberSealPair.v)
checks rejection of crossed leaf identities and the abstract seal,
installation, fence and selection transitions. It does not model sector
tears. The fixture refuses both unadmitted requests if either preparation
fails and may return `EAGAIN` to the clean request. It does not establish
production progress for a lone writer or a canceling or lost peer.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Profiled experiment revision | `7ba7eb36f2ab8b4b3debc8f9d7d29c1d622ad02d` |
| Profiled executable | `cd32b76652c147371749f85a1fb39a21f51c33289c66d569cc04056e6df4b906` |
| Profiled 36-run matrix | `698f9fe2dd969644ee30e9e4302745b06e2b630cf9d37d2387665fbc2aebb759` |
| Fault-qualified experiment revision | `d074f55e6d80e3973a132497194c9c9104afddc1` |
| Fault-qualified executable | `c69873f2bf181903d856ba50238521d305f2d6c213da636803b626cda3d473dc` |
| 36-run matrix with timing disabled | `bfa8caebdfc88104378216674b2610d19960531346ad15e83f1cb719f1d196a0` |
| Three mounted failure cuts and exact imports | `95439eea0129424462b5d254f9fc448387b246513fca256bf9b0a02e01a9d88e` |
| Eighteen cohort, eighteen paired write and nine paired read/sync regressions | `ec76f457d68625a248564fd78769c7caebac7a33491eb7561387ee04d2f8d666` |

## Let a prepared write run without a peer

The forced-pair probe left a lone FUSE write pending after the receiver
collected its preparation from the shared worker. The untimed experiment
uses the existing single-body path when only the head can run. When the
first two pending requests are ready, the owner verifies both before
attempting a multi-parent seal. The timing control still forces a pair.

Fourteen mounted cases passed on Linux 7.0.0-44, with each inode taking
its turn as the first writer. The successful cases checked the selected
root before and after `fsync()`, exact file bytes and stored codec bodies,
and a cold repair-enabled reopen.

| Mounted case | Result in both orders of inode submission |
| --- | --- |
| No second request | The first write replied and synced on its own. |
| Second worker held | The first sync selected only the head. The tail selected under a separate sync after release. |
| Tail prepared first | It stayed pending until the head was ready. The owner sealed both in one batch and selected them on one sync. |
| Tail returned a corrupt body | The tail returned `EIO` before dirty admission. The head replied and synced without it. |
| Existing ordered, grouped, and damaged-tail controls | Exact recovery behavior was unchanged. |

The first adaptive run passed the lone and held-peer cases, then the pair
refused the fixture's allocator policy. The complete rerun used the same
Pool-backed allocator policy as the original pair test. It did not
relax seal admission. Three existing forced-pair fault controls also
passed with the same executable. An injected member barrier failure,
strict readback failure, or partial owner installation returned `EIO`
and left the exact old selected root and both old files.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Experiment | `0a9b40813f682b5ddcbff30af85aa7e5bbfd6974` |
| Linux executable | `187f2e1c16c0532e25618a882e5a8c1799024a78368035e755a4cefa8fa2ded2` |
| Lone-writer negative control | `03ea01834e42e93d45e26419b998a82b6138006e49be5655c30c37b2d5e9c899` |
| First adaptive run | `dc2b3eaf4fe1186447247dfe88cb76107a4ab55f32edfeb5bd62d23d30c3b50d` |
| Complete mounted matrix | `ed76ac76a87172d5ea3cd559432a08bbade52638d6aa7ebb5cb5d550702e8cfb` |
| Three forced-pair fault controls | `96bc6301daa60b37d7b77541f3d3e7623b58b702fa964365c7e56d246d30079b` |

The checked scheduling model covers the choice between waiting and
running one or two ready bodies. It does not model member durability.
The fixture does not qualify provider loss, cross-Pool capacity, ordinary
foreground routing, power loss, or performance against OpenZFS.

## Measure reclaim verification during root publication

During root publication, reading and verifying the previously selected
reclaim pages took more time than both root sync calls combined. Building
new reclaim pages took less than 0.1 ms per write pair at the median.
The large cost was the serial readback of predecessor pages and their
placement receipts, not encoding the successor queue.

The Linux singleton benchmark repeated the three-arm, two-overwrite test
above in two 36-run batches. The first resolved the root path; the second
split reclaim preparation into selected-index read, page verification,
and candidate construction. Each run measured 64 pairs after warmup.
The fixture checked exact bytes and selected roots across the same
counted mount-wide barrier. All measured groups took the prepared
witness route. The parser counted one witness sync and one selector sync
per group, in addition to the file-data seal or seals measured earlier.

| Stage, p50 per pair (ms) | Ordinary compressible | Batched compressible | Ordinary dense | Batched dense |
| --- | ---: | ---: | ---: | ---: |
| Publication inclusive | 9.186 | 9.642 | 9.128 | 9.723 |
| Reclaim preparation inclusive | 5.146 | 5.365 | 5.183 | 5.402 |
| Strict predecessor page reads | 4.736 | 4.940 | 4.754 | 4.961 |
| Reclaim candidate construction | 0.074 | 0.081 | 0.078 | 0.084 |
| Witness and selector syncs combined | 2.412 | 2.486 | 2.461 | 2.659 |

Values are medians of the six run p50s from the second batch. The page
reads are part of reclaim preparation, and root syncs are part of
publication. The directly measured page reads span payload, receipt and
verification work; they do not measure raw device latency. Across all
three arms the fixture checked 80–251 predecessor pages per measured
pair. The shared two-seal control spent 4.843 ms and 4.826 ms in page
reads for compressible and dense input, respectively.

For the next trial, map exact page and receipt frame offsets to bounded
read windows. Check every selected page against the same predecessor and
receipt identities, and compare the number of reads, bytes fetched, and
elapsed time against the serial path. Sparse placement may make a merged
window cost more than separate reads; account for the gaps. Keep the
[existing damage refusal](../../docs/design/foreground-storage-redesign.md#preserve-file-sync-damage-refusal)
for old selected pages, including pages that the successor drops. Keep
both root barriers and exact cold recovery. This measurement is not a
throughput improvement or an OpenZFS comparison.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Root stage experiment | `6a031c2d4409933df2c4f9ed180b9a4e6239d6c7` |
| Root stage executable | `ab0dd43241ce97c1d58612d2b7dc8c5402ac86c86c092ae52c85df0d0bb551a3` |
| Root stage matrix | `3159408d26b622c645c9da74e4a0f84a519ed07ab0729dfc1d243519b25976ce` |
| Reclaim stage experiment | `64f71ed380fd8ff3861e35a317c6d66795fe1d1f` |
| Reclaim stage executable | `b43e2a5bf8c7d01af63225d169cd3e4120c886230390a18830f4860fb1181cc1` |
| Reclaim stage matrix | `ce53566df6e9969253386a70f6e0d277ceae797d8a2b1790c9de9a3f69a963fb` |
| Mounted regressions and three exact recovery cuts | `efee7650660d398ce649d315721a264b06e667412483c6789713533c0a37c53e` |
| Linux filesystem release check without the probe | `67543ac77374a06ee5e98c4ea37d0d65015bb281e99dd76c3893edabf9115492` |

## Read a reclaim page with its adjacent receipt

All 150,410 page observations in a 768-pair Linux trace had the page
frame immediately followed by its receipt. Many pages recurred across
pairs. Merging reads across different pages was less attractive. With
separate first-receipt, page, and final-receipt phases, the modeled
256-page plan with a 1 KiB gap limit cut the median number of reads by
30.3% but fetched 26.8% more bytes. A 32-page plan cut reads by 4.1% and
fetched 3.6% more bytes. These are estimates from frame offsets, not I/O
measurements.

The mounted trial kept the first receipt read separate and fetched the
page and the second receipt in one positioned read. It checked the
indexed frame boundaries and both records, then compared the receipt
bytes. A qualified page used two read requests instead of three, with no
extra bytes read. Both root sync barriers remained in place, and the
verification still ran under the Pool owner. The new path covered all
measured predecessor pages in the instrumented candidate runs.

Each input and arm ran six times with 64 measured durable overwrite pairs
per run, on fresh disposable Linux singleton members. The fixture used
the ordinary write path and the same counted mount-wide FUSE barrier in
both arms. Reported latencies are medians of the six run percentiles.

| Input | Profiled page-read p50, ordinary → adjacent (ms) | Uninstrumented cycle p50, ordinary → adjacent (ms) | Uninstrumented cycle p95, ordinary → adjacent (ms) | Paired throughput change, median (range) |
| --- | ---: | ---: | ---: | ---: |
| Compressible | 5.030 → 4.453 | 16.221 → 13.881 | 22.598 → 16.636 | +13.15% (−5.45% to +45.98%) |
| Dense | 4.725 → 4.519 | 19.759 → 18.588 | 26.072 → 25.727 | +3.86% (−5.30% to +27.63%) |

The dense arm regressed end-to-end in the separately instrumented batch,
alongside longer root sync times. The fixture checked the exact selected
root and file bytes after healthy runs. With a damaged selected page
header or receipt header, both arms returned `EIO` from mounted `fsync`.
The fixture stopped the owner before restoring the damaged byte. Read-only
and repair-writeback imports then recovered the previous root and both
previous file contents. The model checks window bounds and acceptance
for the bytes actually observed; it does not treat the combined read as
an atomic media snapshot.

Keep the prototype off `master`. It reduces requests per page without
bounding the number of selected pages. Before expanding its use, resolve
how the ordinary reader's predecessor fallback maps to the candidate,
check relocated and nonadjacent pairs, and test corruption between the
two receipt observations. Price a packed, bounded reclaim base and new
debt under sustained overwrite load. This is not an OpenZFS comparison.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Mounted frame trace source | `346a0ffb0f3b3679ff3f755a3954e8b814d5170e` |
| Mounted frame trace log | `a58f9fb4ee2e039f9a948505624f67bce1232be5dde6f8e3b64a40c807675993` |
| Adjacent-frame experiment | `56204cd6b9e70dfa7c7f39fc926f1f559dfb4e2b` |
| Timing executable | `07c2e005fb81b7e4361fe0a66f05f35c08f8c4afbdde399bc273333982088035` |
| Profiled timing matrix | `c6ac664372757ca037cbc1d709d1d59f370ef445c2d924394b288e41ec9e204f` |
| Uninstrumented timing matrix | `f8d671e0e5fcd71b623474468d3f28ec7b0bddc366f98dc18c099dedc9821659` |
| Mounted damage test source | `ded9eb9ffb16064939d4f3f3fb8d7c43694e1226` |
| Mounted damage test executable | `41f84e8f67393e693a4e453785e0a1eb406286985b79a05fbd4d8eb224ea38d4` |
| Mounted damage log | `1cf82faed594a07271aa90fa7cdc22f6c006e187f8109a1ddcb87dd731f5cfc6` |
| Mounted regressions and filesystem release check | `33a88ff8c0b835c9e870ea84529f3bcc6d9fde548961c4e994888dce85106249` |
| Rocq model, `AdjacentReclaimRead.v` | `dc99a91df2032120a811ccee80e96430a287227b` |

## Pack reclaim rows into fewer pages

The Pool owner grouped reclaim rows by the first four key bits instead of
the first eight. It kept the 1,024-row split limit, the same page and index
encoding, the ordinary strict reader, and the same publication authority.
This changes how many frames hold the rows, not which rows the owner must
verify. It does not impose a new limit on selected queue bytes.

The Linux singleton fixture compared the two layouts on fresh disposable
members. Both arms used ordinary writes and the same mounted barrier.
For each arm, input and history length, four runs measured 64 overwrite
pairs after either 8 or 192 warmup pairs. Separate runs counted page work
or measured latency without instrumentation.

| Warmup pairs | Input | Strict page checks per sync (p50) | New page payload per sync, KiB (p50) | Cycle p95 without instrumentation, ms | Median paired throughput change |
| ---: | --- | ---: | ---: | ---: | ---: |
| 8 | Compressible | 212 → 16 | 1.25 → 9.74 | 19.56 → 14.54 | +33.88% |
| 8 | Dense | 209.5 → 16 | 1.19 → 9.37 | 27.35 → 43.80 | −18.13% |
| 192 | Compressible | 765 → 48 | 4.04 → 45.53 | 52.37 → 31.78 | +68.04% |
| 192 | Dense | 768 → 48 | 4.02 → 43.58 | 66.71 → 40.02 | +54.69% |

Values show ordinary → packed. The page counters sum all strict sweeps
inside the measured sync. The short-history path made one sweep; the
long-history path made three. The latter crossed the 64 KiB limit for
copying the tentative queue into a combined filesystem checkpoint. The
ordinary and packed arms used the same limit. The instrumented long runs
also took different root publication routes, so their barrier timings
should not be compared as if every sync used the combined route.

The page payload counter excludes index bytes, framing and receipts. In
the long-history runs, counting the smaller index as well still raised
new logical reclaim bytes per sync from about 21 KiB to 45–47 KiB.
This does not measure total member traffic, wear, or steady-state space
reuse. The strict reader still observed the predecessor rows, and aggregate
selected page payload grew with history in both arms.

Healthy runs checked exact file bytes and selected roots. With a damaged
selected page header or receipt header, both layouts returned `EIO` from
mounted `fsync`. After the owner stopped and the fixture restored the
damaged byte, read-only and repair-writeback import recovered the previous
root and file contents.

Keep this layout off `master`. Test the [selected base and debt design](../../docs/design/foreground-storage-redesign.md#keep-reclaim-debt-in-the-selected-commit)
with a fixed joint bound on base and debt verification bytes. Charge the
legal placements for additions and retirement work before admitting more
writes. Test an exact-fit admission and the one-short case with retained
roots, then compare sustained durable cycles against ordinary TideFS and
matched OpenZFS. This trial neither bounds foreground work by the change
size nor qualifies a new default.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Mounted range experiment | `90aaaf57353cf73b7b1ffdbe72d9285429627405` |
| Linux executable | `e78328fed9ab852069c6815845f076de7a14423b1bf598e965c14c8eca6429a9` |
| Short history with instrumentation | `edb83665af0f197cfb56ae1a1d8cfcd8b07ed35bdfa8b9cb5d8c2134687bad76` |
| Long history with instrumentation | `745cd8b36d5fafaa824f921f4e1e52292ab271ece296ae06f401a4552da93ac9` |
| Short history without instrumentation | `d8cfe370083d2986faabf545b73ed12531c870bb7b2a16332c3e6b27ccdf7e89` |
| Long history without instrumentation | `2fc9c721645540da2878c48e9e3b32fac46ae15cf467a1d0784700f5d4277f9f` |
| Mounted page and receipt damage | `c1ee3460416e3de356003303b4e4d6db8f6389d22b933c41bfb68481fc6cf073` |
| Mounted regressions and filesystem release check | `23ec8ce07c20249db57302644660c8472e26349bb0c807e2e81bfbe9ab61c33d` |
