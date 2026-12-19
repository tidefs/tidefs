# Share the mounted raw checkpoint transfer across Pool owners

On the ordinary local FUSE overwrite-and-`fsync()` path, two Linux Pool
owners used the same WRITE service to install their staged checkpoint
prefixes. With one worker, the second Pool waited while the first worker
held its member. With two workers, the second Pool returned from `fsync()`
and its normal selector pair differed from the predecessor before the
first transfer was released. The Pool owners still ran the barriers and decided which
root to select. The prototype stays off `master`.

## What the worker takes

The Pool plans the append and lends its exact member and open import
record together with a sealed buffer. The buffer includes the staged raw
records and the zero stop header at the end of the range. The worker
copies that range and drops its descriptors before replying. It cannot
select a root. The [Store seal](../../../crates/tidefs-local-object-store/src/store.rs)
still owns the prepared witness, barrier, exact readback, and activation
check. If a posted transfer fails, the seal fences the old in-memory
indexes rather than submitting the same range again.

This path moves the positioned write, not the full seal. The owner waits
for the transfer with its mutable turn held. The prototype makes a sealed
memory-file copy and uses `splice` for the worker transfer; it does not
establish a lower copy count or a throughput gain. Admission covers only
selected, bounded prefixes on local file-backed singletons. Fixed worker
width and a maximum frame size do not bound queued bytes across a node.

## Disposable Linux checks

The fixture used two fresh raw singleton images, ordinary buffered
128 KiB overwrites, a disjoint guard file, and a retained snapshot on each
Pool. It held the first worker before the positioned write. At the hold,
the separate prepared witness had changed; the two normal selector copies
had not. A pilot that required all three sectors to stay byte-identical
failed for that reason. The final fixture tests the witness and normal
copies separately.

| Arm | Observed outcome |
| --- | --- |
| Flag off | Both writers used the existing path and reopened exactly. |
| One WRITE worker | The second writer did not reach a worker or change its selector copies before release. Both writes then synced. |
| Two WRITE workers | The second writer synced before release. The first remained unacknowledged with both normal copies unchanged. |
| Worker process killed | The held writer got `EIO` and did not select a successor. The peer's acknowledged write survived. |
| First Pool owner killed | A fresh read-only import refused while the worker still held the import record. After release the worker wrote the unselected range and dropped custody. The predecessor reopened exactly. |

All ten read-only reopens in the final matrix verified exact live file,
guard and snapshot bytes. The successful hosted peer also exported while
the service was alive. These are process cuts, not power cuts or injected
short transfers. The model checks authority transitions only; it does not
prove correspondence to Rust or replay after a partial raw write.

## A transfer deadline does not release the member

A follow-up takes a claim on the Pool's raw mutation gate before lending
out the member. A successful worker reply lets the Store accept the
transfer only if its member identity, active span epoch, selector
predecessor, next record sequence and staged byte range still match.
Failure after posting fences that owner. The Store does not use a timeout
to retry locally or infer that the worker stopped touching the member.
The Pool still owns the barrier, stable readback and publication.

In two mounted deadline runs, the worker held the prefix before its
positioned write until `fsync()` returned `EIO`. The live owner refused
a later mutation to a disjoint file. The held range and both normal
selector copies stayed unchanged. After the owner was killed, a
read-only import refused while the same worker held the import claim.
The worker then wrote the unselected range. After it dropped custody,
reopen returned the exact old file, guard and snapshot. The peer Pool's
acknowledged write survived. The final matrix repeated all five earlier
arms and added both deadline runs, for 14 exact read-only reopens.

The runtime stays private. The Store now separates posting from joining
but still calls both under the same mutable owner turn. Neither the live
receiver nor the Pool mutation path parks the original request yet. In
particular, the current Pool conflates a busy raw gate with a reopen fence
at some callers; an async caller must keep these states distinct. The
Rocq model checks claim transitions, not Rust correspondence or recovery
from a partial write.

| Item | Revision or SHA-256 |
| --- | --- |
| Private runtime and model | `c5c02d3e0df31888ed36e047cd17d88a1578eb26` |
| Private fixture | `ca2c939d132b9a25f598e2e8cff3ed4d81e12f63` |
| Linux `tidefsctl` | `b5fcd2b677e640839a6964f5cb701cea6ae2eb0378caa910a491b879e5fd7571` |
| Linux WRITE service | `0ca5e283a4eafd40f54d153c01292664828ff99411f1ec731d207e408e89319d` |
| Fixture | `d78ee0ca102d156580e7735a79bf11564a67c825a33820fe9006b03aaf2c2af3` |
| Seven-arm matrix | `d994d5b269dbb6880d6f38dfe2489522f64d16de87e1a93023c9228a55248e71` |
| Rocq compilation and assumption check | `f0532d0e8a885018e887fe9f2fc1415078fabe8f12825919a931ee3c625a3996` |

## Separate a busy publisher from a fenced owner

A healthy Pool can refuse a competing mutation while a staged prefix owns
its publication turn. This refusal does not require reopening the Pool.
An abandoned claim still fences the old owner, even if receipt authority
is refreshed. The prototype carries the distinction through Store, Pool,
and mounted mutation admission. The adapter can distinguish a retryable
refusal from a publication failure. It does not park or retry requests yet.

Two Linux component tests held the actual raw mutation gate with a
file-backed raw singleton. Writes and syncs refused without changing the
member image. The Pool returned the exact committed object while busy,
and accepted a write after the test claim released. The successor reopened
exactly. A separate drop test preserved the fence after receipt authority
was refreshed. The existing serial witness test passed. The six mounted
regression arms verified 12 exact read-only reopens; they still wait under
the mutable owner turn and do not exercise a competing mounted `EAGAIN`.
The model checks admission states, not Rust correspondence. No performance
comparison was run, and the runtime remains off `master`.

| Item | Revision or SHA-256 |
| --- | --- |
| Private runtime and model | `3fe2ac4adc17af6336cc5465ac70550d01d781d` |
| Private component tests | `219fa19b3a340d19bc2d9580bcefc5d6357429bd` |
| Linux `tidefsctl` | `3a22106ef7ac525206b093106978cb9a04f00f32f8a9565bf32165607b525572` |
| Linux WRITE service | `9b3810abba7c40bbb37191e6871fbbce5a8f09b27cd5630ffb9424d4127578f5` |
| Linux component tests | `b4345de1cf152566cb7399c0ab5a523ad3fdb8ca2d981b8d99a6753acfa93d9d` |
| Component result | `2b82d4e4cb9df35cbf4d611f4e55c9af19a6b68bb17f2aadcb1326a89884dc37` |
| Mounted regression matrix | `e241c9ce35d5167e06d53ba53d5b511159aedd8e58d3c51af76df5fd98c27e40` |

## Transfer the ordinary append batch on the existing layout

A private trial moved the existing coalesced append, including its zero
stop header, to a shared WRITE service. This left the layout unchanged
and added no member barrier. The worker performed a single positioned
write and closed its descriptors before replying. The Pool still held
its mutable turn while waiting and retained the existing barrier, exact
readback, and root selection. The handoff copied the staged bytes into a
sealed memory file; the worker copied them back into its write buffer.

Two Strict FUSE owners on fresh 64 MiB regular-file members shared one
service. With one worker, the second Pool posted but did not reach its
member until the first write was released. The same worker performed both
writes. With two workers, the second Pool synced before release on a
different worker. On the same mount, however, a disjoint writer did not
reach the service until release, despite an idle worker. The held member
submission contained 132,738 bytes for a 128 KiB overwrite.

A real 1,057-byte short write and a service kill each returned `EIO` and
fenced retry; neither changed the two normal receipt selectors. Killing
a queued owner left its exact import lock held while the first worker
was blocked. After the worker drained the queued transfer, the lock
became available and the selectors remained unchanged. The final matrix
verified the expected data, a peer file, and a guard on ten fresh
read-only reopens. An earlier custody probe let unmount outlast the hold;
the final fixture checks the lock before unmount. These were process
cuts, not power-loss tests. Rocq checked the abstract ordering and
custody rules, not their correspondence to Linux or the Rust transport.

Three rotated timing groups used one client, the same TideFS binary,
and 24 buffered 128 KiB overwrites with `fsync()` after each overwrite.
All nine arms exported and reopened read-only, with exact data and guard.
The OpenZFS arm used a 128 KiB record size, BLAKE3, compression off,
and `sync=standard` on the same file-backed fixture. Times below are
medians across the three runs per mode, in milliseconds.

| Mode | Workload elapsed | Per-run `fsync` median | Per-run `fsync` p95 |
| --- | ---: | ---: | ---: |
| Stock TideFS route | 1,432.43 | 48.35 | 97.83 |
| Shared WRITE transfer | 1,259.81 | 39.47 | 112.20 |
| OpenZFS | 316.82 | 9.15 | 35.64 |

The hosted route took 0.81×, 0.88×, and 1.69× the stock elapsed time
in the three groups. Guest CPU steal ranged from 28.5% to 35.2%. The
hosted route did not demonstrate a repeatable gain, and its sync tail
was slower than stock in all three groups. No timing isolates the
cost of the memory copies. Keep the runtime private. Use this trial
as a control for a design that releases the owner turn, rather than
adding workers to a blocked publisher. The listener and per-frame limit
are not a configured Pool/node budget for queued bytes.

| Item | Revision or SHA-256 |
| --- | --- |
| Carrier base | `e0ca97eabcb451d38f1b1f9b422b46431f5759ca` |
| Private runtime | `92c957c1947413b00aa5cb8a403345635ba4e86f` |
| Private fixture and checked model | `c16c1877fe91ea03ddabda3599dad2ffbb0d648e` |
| Final seven-arm mounted matrix | `f34f3b0b6388a9ddfdf99fe5765de1c867dfda9bb35678d19ddbad67652b56f0` |
| Nine rotated timing arms | `c22adc8ac14f037e90d4d63f086472b8d52224b1812051957a9de860aedab11c` |
| Kernel and OpenZFS | Linux `7.0.0-44-generic`; OpenZFS userspace `2.2.2-0ubuntu9.5`, module `2.4.1-1ubuntu5.1` |

## Prepare a disjoint write during a posted append

With the earlier parked checkpoint carrier, a second ordinary `pwrite()`
on the same mount prepared its 128 KiB body on a spare shared WRITE
worker while the first file's selecting append was held. The second
request did not return success or install dirty state while the first
`fsync()` waited. With one worker the body waited behind the append.
With preparation disabled the receiver refused the same request with
`EBUSY`. This trial used the parked prefix, not the ordinary coalesced
batch above, which still holds the owner turn.

The receiver quotes a clean, resident inode under a nonblocking Pool
borrow. It cannot read a cold inode from the tentative Store view. The
worker gets sealed input bytes and codec policy, without a member or
import descriptor. The Pool checks the original handle and exact file
version and policy at rejoin. It installs the body only after the head's
barrier and selection complete. Editing the live dirty set earlier would
let the first checkpoint's cleanup consume work outside its candidate.
A failed head returns an error to the successor; releasing the request
does not release the worker's byte charge before confirmed retirement.

The mounted trial held the first append after the preparation witness
changed and before either of the two normal selectors changed. The spare
worker finished compression before release in both two-worker runs. A
service kill at that boundary returned `EIO` to both requests and kept
the old data. A separate owner kill after the first `fsync()` and second
`pwrite()` both returned, but before any second sync or close, recovered
the first edit and the old second file. All six fresh read-only reopens
matched the expected bytes and both seed snapshot files. The process
cuts did not simulate power loss. Rocq checked the abstract ordering,
not its implementation in Rust.

This qualifies preparation overlap for existing, buffered full-grain
compressed overwrites on the private Strict singleton mount. It does not
qualify independent dirty admission, overlapping physical append or
same-mount sync acknowledgments, or a speedup. Test a successor quota and
version boundary on the ordinary batch before generalizing the route.
Then measure the combined carrier against stock TideFS and matched
OpenZFS with the same durability contract and multiple clients.

| Item | Revision or SHA-256 |
| --- | --- |
| Private carrier base | `10c20195fe1450c27c17016ffa2603661cb75f58` |
| Private runtime | `b6c787c0a1b7320af024299d09826650942881bd` |
| Private model and fixture | `04a0b5f92f66086faabdff8eddd59a695c85aa3d`, `bb14504ba7f3f5a42b10e2cedf4272139f906e81` |
| Six mounted arms | `79e4e554319cd6cbe1e5d8abbf08c924f9943e053f83809ed6d8526d0c49aebe` |
| Linux `tidefsctl` | `7722672085e229a9c0d72b71da1de0a35c23e46a57fb6e859da1ec9107d10e73` |
| Linux WRITE service | `d2a64d08be9c6eb8ae5cbc13bfa96794b051641d0286fcc3dee332b2ebd944c1` |

## Separate the ordinary content transfer from its seal

An ordinary file sync can wait on a coalesced content append before it
starts the selecting checkpoint. File materialization goes through
`put_prepublication_data_with_parent()`: the Pool computes leaf and parent
placements, the Store stages the bytes, and the Pool verifies payloads and
receipts after the member barrier. Parking only the later checkpoint does
not move this earlier wait.

A private trial gives the ordinary transfer an owned token. While the
worker holds the member and import descriptors, the token binds collection
to the originating Pool gate, staged range, next birth, span selector and
in-memory receipt choice. The worker's terminal status only makes the
range available for readback. The owner still verifies the stop header,
runs the barrier, and checks persisted records. Dropping an uncollected
token fences mutation. It does not release the worker's import descriptor.

A Store test held a real member write. The owner could poll without
waiting, but a competing Store write and barrier were refused. On release,
the transfer reply provided no verified payload before the barrier and
readback. A changed record byte was rejected on readback. When the test
abandoned a held transfer, the import lock remained held even after the
Store dropped its copy; the lock became available after worker exit.
There was no change to receipt selectors. The success and abandonment
arms reopened their scratch members read-only and recovered the expected
bytes. The damage arm checked rejection, not damaged-member recovery.

The mounted route still waits inline under the Pool turn. On disposable
Strict FUSE mounts, it passed the ordinary overwrite, short-write, and
worker-loss controls. The latter two returned errors on the original
request and retry, left the normal selectors unchanged, and recovered
exact bytes on fresh read-only reopen. No timing or same-mount progress
claim follows from this split. Rocq checked the abstract distinction
between transfer and verification. Keep the runtime private.

| Item | Revision or SHA-256 |
| --- | --- |
| Private exact carrier base | `c16c1877fe91ea03ddabda3599dad2ffbb0d648e` |
| Private runtime | `7185317339468f125f09b734da2103e50001680b` |
| Private model and fixture | `73c3df52924ca76467e87fa3cddd7a15bf212562`, `406a0c59ff038a50b6dc171577a400905c02ad7a` |
| Five focused Linux tests and three mounted controls | `43fa2e63daf91f9735b165e24e70173c710b321cc7ec442334fd29070a81f0ef`, `24a1e08fb8b8952defd76f7715c22269083db32bf6b0b4721a608f96449e8e8f` |

## Retain exact dependencies across the ordinary content append

The Pool continuation retains its expected payloads, placement receipts,
and parent order once staging finishes. The trial limits the retained copy
of logical payloads to 2 MiB and the input to 64 leaf and parent entries.
Only the originating Pool may collect the transfer. It checks the raw
frontier and placement authority, crosses the member barrier, then checks
newly staged records and reused dependencies before returning the parent
receipts. The continuation cannot select an inode or a filesystem root.

A held-write Pool test verified that another Pool cannot consume the
continuation. The originating Pool reported busy, not recovery required,
while the worker was held. Changing the caller's source buffer did not
change verification. The success arm returned two parent receipts in
input order, including a parent built from a reused leaf. An injected
readback error and an abandoned transfer each fenced the originating
Pool. All three arms recovered the same selected predecessor on read-only
reopen.

On a disposable FUSE mount, an ordinary buffered overwrite and `fsync()`
reached the continuation. The worker held the 132,738-byte content append
while all receipt selectors still matched the predecessor. File sync
succeeded after release and read-only reopen returned the exact bytes.
Short-write and worker-loss controls refused the original request and
retry, and recovered the predecessor. With the route disabled, the same
binary used no host transfer. A second same-mount writer still could not
post its append during the hold, even with a spare worker. Keep the
prototype private; the filesystem still waits in the Pool turn.

| Item | Revision or SHA-256 |
| --- | --- |
| Private runtime | `7ea73a0047acad87ac3f3ca53a0640ea5cfeaee9` |
| Private abstract model and fixture | `df07ffaa3bf418208739a7679bd2bdff86a1269d`, `cea63fdc125c942ce956f325d7c799507b0de53a` |
| Focused Linux tests, mounted hold, mounted controls | `11295c4644188bae4cd352b8c5415013cb085c273320b604ed688865101da6ff`, `2bc0ec71ff76a71b6588163a0ca2a3aa337c0a3532347e4b0f492c88e4c54b79`, `a007fd0abe5593ea2cc33c8804650346bb18c5d68c4976a46c798c907561c5ad` |

## Keep the dirty buffer through the content append

The owner pins the accepted bytes and keeps the existing dirty buffer and
space claim in place. The private path covers one aligned, same-size
buffered overwrite of at most 128 KiB in the singleton raw root mount. It
carries the exact inode versions, predecessor layout, and commit group
alongside the Pool's pending dependency. After strict verification it
checks that the buffer and inode versions still match. Only then does it
install the content layout and update allocation and reclaim. The normal
file sync still owns root selection and the caller's durability reply.

The mounted trial held a 132,738-byte member write. The owner retained the
131,072-byte dirty buffer and its 133,753-byte space claim. All three
selectors stayed unchanged in the hold, and no rewrite installed before
release. The short-write and worker-loss arms refused both the original
sync and retry. Each arm reopened with the expected file, peer and guard
bytes. With two workers the second writer still waited on the first. The
prototype stays private; this test does not qualify performance.

| Item | Revision or SHA-256 |
| --- | --- |
| Private runtime and fixture | `1f49868f3dd00cd006c48f539f88ece1233f043a`, `ce29ffc525d899dde7c5be784923a6700c61aef4` |
| Kernel-checked abstract model | `2d4a8115a6a9d2c207ffd508c02c9b42ab9092d78e44e561725c7f53ec4508f4` |
| Linux CLI and WRITE worker | `2aae066b5073cb8ad1e032ce50f85f074e7b2f35c5f8c1875c2f1356b9e22cc9`, `ee312e42f83f10b4e6838467f6c87fcf519e66d498d4d9c92b09eb485958aa2e` |
| Mounted hold, route-off, short, lost and same-mount controls | `f808ded9b60ca4fe030336556dde16706a46877761694be175ff4eed50231949` |

## Release the mutex without opening the tentative index

A private owner test parked the ordinary content append while a shared
WRITE worker held its member write. The Pool mutex was free, but ordinary
owner borrows waited, and a nonblocking borrow refused the turn. All
three on-disk selector records stayed unchanged during the hold.

The original continuation kept the dirty buffer and could poll without
waiting. After verification, it installed the layout and completed the
normal file sync before admitting a waiting caller. Dropping the
continuation or killing the worker instead fenced mutations. A read-only
reopen returned the exact replacement in the success case and the exact
predecessor in both failure cases. This test invoked the owner directly;
the native FUSE callback still joins inline.

| Item | Revision or SHA-256 |
| --- | --- |
| Private runtime and Linux test | `35ec21ba81226dd5a1dca937cdc8e79ea679fcd6`, `0dd956726eeff31d07e8198c65046f8ce6f86346` |
| Kernel-checked abstract model | `d4a953bf0e07b35ff8396039e1c4272ff17cf6642c5d9c649f2361f633edc23d` |
| Linux held-write, abandonment, and worker-loss log | `13c3111f432b96b1d1fce3a8621342f760559b4185e7b3396f0b4e271b271b47` |

## Park the native file-sync reply

A private native Linux mount ran full `fsync()` through the suspended
Pool turn. The receiver kept the original reply and polled the shared
WRITE worker. It deferred ordinary requests in receive order, preserving
requests without replies such as `FORGET`. The prototype retains at most
four received frames and leaves excess requests in the kernel. A full
queue also delays new interrupts until the receiver can read again.

The mounted trial held the real content append. Seven later callers
waited during the hold and completed after release. The three selector
slots stayed unchanged during the hold, and a cold reopen returned the
exact replacement, peer data, and guard file. In separate trials, a
kernel interrupt returned `EINTR` before release, and worker loss
returned `EIO`. Both reopens returned the exact predecessor. The stock
control used the inline path and recovered the replacement.

| Item | Revision or SHA-256 |
| --- | --- |
| Private runtime and mounted fixture | `1472366949325a5ef2adb12babe138e6582a8c46`, `3442c5efacb287e41e1df0577717eed588b2ea18` |
| Held completion and followers | `08f3b9b03edbcd281a55f3c200d5a8b3a55a38a4beacdf5ad02d9512ad3b761a` |
| Kernel interrupt | `1598d1ae45360697798add3e4abd15bbb901d2a77c12281eb45951b86b8ac294` |
| Worker loss | `b9e71a757da620e7632cf28f88a4ba53bba518e78b611f723e50cc78308dc814` |
| Inline control | `3b6ace498f172e90f831f853f1a10e671e01a841bbc7d21a3c11d55370b05071` |

## Read a clean peer file during the content append

On a disposable native Linux mount, the shared READ service returned
64 KiB from an already-open clean file while the shared WRITE service
still held the member append. The READ worker fetched the manifest and
payload with their receipts. A read of the edited file did not reach
that service and waited for the original `fsync()`. The three selector
slots stayed unchanged during the hold. After release, scrub reported
six clean blocks, and cold reopen matched both files and the guard.

The trial admits one aligned `O_DIRECT` read from a read-only handle on a
writable `noatime` mount. It uses a pinned clean view and requires an
empty deferred queue. An unavailable pin or ineligible request waits in
the ordinary queue. This trial does not qualify buffered reads or
independent write preparation.

Killing the READ worker during its first member read returned `EIO` to
the reader while the append was still held. The original write could
then finish. When the READ worker instead outlived its deadline, the
reader received `EIO` and the Pool fenced reuse. The original write
also returned `EIO`; cold reopen returned the predecessor. An earlier
repetition did not reach the READ worker during the hold. The progress
result is for an admitted clean view, not an unconditional guarantee.

| Item | Revision or SHA-256 |
| --- | --- |
| Private runtime and mounted fixture | `e9e5d428d53cbaaa84aee42f8a66a6b6daef1001`, `a98a32d4c0e4a2906241be777cb256215745756f` |
| Kernel-checked abstract model | `5da893d4f654efbce46ef42472d5abf6913b5ddb` |
| Held append, peer read, and scrub | `c9750ec4c2ff11e4f87461438d02949c15bceed9d70ea053e344064d6b64a016` |
| READ worker loss | `e4a419212fb9c37cc4efe6d1af73403ce5d4a4c2456ceb556261fac046d18a0c` |
| READ deadline with worker still alive | `ac9a493cce9699f7fd4af3a72e3cd6dd323dcd6e7cf8b22f7a6835151cea60ef` |

## Prepare a peer write during the content append

With two threads in one host WRITE service, a positioned FUSE write to
another file on the same mount prepared a 128 KiB Zstd chunk while the
first thread was held in the member append. With one thread, the same
preparation waited for release. The preparation worker used sealed
staging memory and received no member descriptor. The peer write and a
conflicting write to the original file both waited for the original
`fsync()`; selector slots did not change during the hold.

The original owner checked the live request and inode before installing
the prepared bytes. Both worker-count arms scrubbed six clean blocks
and reopened with exact, distinct file contents. Killing the WRITE
provider after preparation but before releasing the append returned
`EIO` to both requests. All selector slots stayed unchanged, and cold
reopen returned both predecessor files and the guard.

This test covers one resident, disjoint, aligned overwrite in an empty
deferred queue when compression is enabled. It does not show general
admission, cross-Pool capacity for this preparation path, or a speedup.

| Item | Revision or SHA-256 |
| --- | --- |
| Private runtime and fixture/model | `7bacf46a578d670af7a43ecf6135a6d95f660c8c`, `1d932720e397f0c7f9dd39f8603a390c1b61a763` |
| Two WRITE workers, prepare during hold | `ee3809f1b0b31b91604ce6b6ff14727c2569a0b06eb35c6f56b403ba0588c46c` |
| One WRITE worker, prepare after release | `075ad018163f62169228c26cf367d6beb307ef58ea6e03c609d9a477f8d7acaa` |
| Provider loss after preparation | `e38a60082133f582f0d22b974e5853771eda1baee5f3b8b01b27aaa121f34b0b` |

## Share the foreground workers across Pool processes

Two simultaneously mounted Pools used the same host READ service and
the same, separate WRITE service. With both Pools held in a native
content append, one READ worker held in the first Pool's member read
could not serve the second Pool until release. Both reads then completed
on that same worker. With two READ workers, the second Pool received
its exact 64 KiB before the first read or either append was released.
The worker trace identified each member by device and inode. Read
completion left both Pools' selector slots unchanged.

With one WRITE worker, the second Pool submitted its append but never
entered member I/O during the first Pool's hold. With two workers, it
finished `fsync()` and advanced its own selectors while the first
Pool's selectors stayed unchanged. Both Pools scrubbed six clean
blocks and recovered their distinct expected contents in all four
runs. The result is for the qualified direct READ and actual content
append, not for arbitrary foreground requests or cross-Pool fairness.

| Item | Revision or SHA-256 |
| --- | --- |
| Private runtime and cross-Pool fixture | `7bacf46a578d670af7a43ecf6135a6d95f660c8c`, `aaa31f5fed5daddb58aba5543fd1237162f00ac9` |
| One READ worker | `329a3bea76ce5476eb3e4f6a0e0f6a94c8877544b2d3ffab01e1629255bf2b92` |
| Two READ workers | `bc97a40071a361999e47c3a004bbfb214792dac4b31b354a3996f5a00b12b766` |
| One WRITE worker | `14f2af63553988e13d6df367829b667a6d5005d1e8e65174aa62132a1857762b` |
| Two WRITE workers | `5e834a915305ad767244425912e3aa4bb5421fda80d663110c93d845ac568290` |

## Measure mixed demand without holding I/O

The shared carrier did not beat the same binary with hosting disabled.
The benchmark ran four rotated rounds for each configuration, with one
and two simultaneously mounted Pools. Each Pool issued 32 full 128 KiB
positioned overwrites with `fsync()` and eight 64 KiB reads of a separate
clean file per overwrite. Both files were open before timing. The 32
timed runs exported cleanly and reopened with exact data, clean peer and
guard bytes.

| Pools | Arm | Mixed time, s | Write + fsync p95, ms | Read p95, ms |
| ---: | --- | ---: | ---: | ---: |
| 1 | Stock TideFS | 5.45 | 268.76 | 96.42 |
| 1 | Candidate, hosting off | 3.96 | 191.66 | 65.46 |
| 1 | Candidate, shared READ and WRITE | 4.51 | 323.20 | 67.17 |
| 1 | OpenZFS | 0.99 | 71.82 | 9.07 |
| 2 | Stock TideFS | 5.19 | 187.87 | 71.60 |
| 2 | Candidate, hosting off | 4.58 | 166.72 | 60.17 |
| 2 | Candidate, shared READ and WRITE | 4.71 | 181.99 | 64.78 |
| 2 | OpenZFS | 1.09 | 40.62 | 11.32 |

Each cell is the median of four round values. The test matched the
application workload and sync boundary on the same guest and disposable
ext4 backing disk. TideFS used file members; OpenZFS used loops backed
by the same kind of preallocated files. Both workloads opened the read
side with `O_DIRECT`, but the test did not verify equivalent cache
behavior. The guest recorded substantial CPU steal time. These timings
are a rejection gate for this prototype, not a device-equivalent
throughput claim or a precise estimate of the transport overhead.

The routing runs used separate tracing and no timings from those runs
enter the table. All 32 writes per Pool parked on native content appends.
The READ service issued 112 member `pread()` calls with one Pool and
100 with two. A complete hosted read needs four member calls, so at
most 28 of 256 and 25 of 512 read requests could have completed on that
path. No injected hold created an opportunity for these reads.

The first run also caught a clean export failure: the idle READ client
held the import-record lock after the FUSE session joined. The private
fix makes the mount own the lending handle and drops it before export.
A worker's received descriptor retains the same exclusion until the
worker closes it. The fixed candidate passed clean export and exact
reopen in the matrix.

| Item | Revision or SHA-256 |
| --- | --- |
| Stock TideFS | `8bde69261e178bf5a70797c04f3da54938bcdae1` |
| Private runtime with export fix | `9bab687eff313991686b72adc045fec1adcde32e` |
| Private harness and custody model | `1c5e78edfc2b257febba0eb9484c5b3494c34ff8`, `7ec84838ff253e1ef4cdb7e2bc0be3a5d6f26714` |
| Guest OpenZFS userland / kernel module | `2.2.2-0ubuntu9.5` / `2.4.1-1ubuntu5.1` |
| Full run with two additional route-only arms | `8ba38cf5efebea8c1295066d86e6189f6256ea6da784d25c31fc795878cc0e46` |

## Locate missed READ admissions and serial fsync time

The FUSE receiver counted 2,304 READ requests across three unheld mixed
rounds at each Pool count. It received 2,030 requests outside a parked
turn, where it could not offer the request to the shared READ service.
It received 274 requests during a turn. No older deferred frame blocked
a read in this workload. The adapter posted 213 of those 274 requests.
A post is not a completion count.

| Pools | Received outside parked turn | Considered | Posted | No live view for the handle |
| ---: | ---: | ---: | ---: | ---: |
| 1 | 674 | 94 | 84 | 10 |
| 2 | 1,356 | 180 | 129 | 51 |

All 61 refusals after consideration stopped before a raw lease attempt:
the view table had no entry for the live dataset, inode, handle and
handle generation. The trial does not identify which invalidation or
admission path removed or failed to populate that entry. A larger
socket backlog or more READ workers would not make these requests
eligible.

The 288 successful native syncs spent more time in `sync_inode` than
waiting for worker completion in 285 cases. The timings are wall clock
from the owner, with tracing enabled. The worker interval includes
receiver scheduling; the `sync_inode` interval includes more than
selector writes. This split locates the remaining serial work without
measuring the cost of the transport or any individual durable barrier.

| Native fsync phase | Median, ms | p95, ms |
| --- | ---: | ---: |
| Prepare and post member append | 1.58 | 21.59 |
| Post to receiver resumption | 0.57 | 5.64 |
| Collect and verify worker result | 3.53 | 9.01 |
| Install content layout | 0.22 | 0.56 |
| Run `sync_inode` | 12.71 | 62.12 |

All six runs exported cleanly and reopened with exact data. These
traced runs did not replace the untraced performance matrix.

| Item | Revision or SHA-256 |
| --- | --- |
| Private attribution revision | `b34d13ec373b7b5ef99f298a09d5f4dabe617440` |
| Linux candidate | `a35b10a41673081ee41b49155ed2c582f68d532b51d33b4db5b7bdd89eaac21b` |
| Full attribution log | `8339cdd07bb6c7b02ed2870d023278ac22ce7581d92becc4272ed2f059e88bda` |

## Route ordinary direct READ without a parked write

A private native Linux FUSE receiver submitted a qualified, clean direct
read to the existing shared READ service before posting any WRITE work.
The worker stopped in a member `pread`. A later write to the same inode
could not change the selectors or reach the WRITE service until the read
retired. The read returned the exact old range. The write then synced,
readback matched, scrub checked six clean blocks, and cold reopen matched
all three files. A buffered read and the same binary with the ordinary
READ switch off did not use the worker in this fixture.

Killing the READ worker returned `EIO` for the pending read. After
confirmed worker loss, the queued overwrite synced and cold reopen
matched. With a timed-out worker still in `pread`, both operations
returned `EIO` and the selectors stayed unchanged. The worker retained
the import lock after the owner died. The lock became available on
worker death, and cold reopen selected the exact predecessor. These
cuts cover ordered FUSE requests and import custody, not arbitrary
concurrent live controls, reclaim or interrupt behavior.

The trial retains strict receiver order around a single pending READ.
It uses the same service for both ordinary dispatch and the qualified
read during a parked WRITE. No extra executor or media authority is
involved. The checked model covers the order and retirement rules; it
does not model every Linux carrier or member mutation.

Three paired, untraced rounds compared the same binary with ordinary
READ admission off and on. Both arms still used shared WRITE and allowed
qualified READ during its parked append. Each Pool issued 32 positioned
128 KiB overwrites with `fsync()` and 256 direct 64 KiB reads on a peer
file. Every run reopened with exact data. These are medians of the
three per-run results on the disposable guest.

| Pools | Median elapsed, off / on | Read p95, off / on | Write p95, off / on |
| --- | ---: | ---: | ---: |
| 1 | 3.01 / 3.16 s | 52.20 / 56.55 ms | 168.52 / 216.01 ms |
| 2 | 5.02 / 4.50 s | 67.02 / 59.97 ms | 170.14 / 156.68 ms |

Elapsed time rose in all three one-Pool pairs and fell in all three
two-Pool pairs. Separate traced runs recorded 284 worker member `pread`
calls with one Pool and 100 with two. These calls are not FUSE request
counts. This test did not attribute admission misses or prove that
strict ordering caused the one-Pool regression. It did not repeat the
matched OpenZFS comparison. Keep the runtime private.

| Item | Revision or SHA-256 |
| --- | --- |
| Private runtime | `3295e0c90bb77a970db378faf0f797774389c616` |
| Mounted fixture | `43e7c742230f7192a0312d7053df205466d3ade6` |
| Mixed fixture | `ebcda51fb7380c8dda85ddc571237f9b5f62ba8d` |
| Checked model | `41ca94cc7ba3cd9fb5ae378c03ca2ae3b21f9282` |
| Linux candidate | `7958387c78747c303261049a64ab407b5836d6086a9d3302bf46044862e00be8` |
| Mounted order and scrub log | `978a3066a3de58ced746fcb277b6d83dfe082d4e4c2327df0d071e8b9cf664dc` |
| Worker loss log | `eb9b43ba7713abcbb1e60dd6600bd6ca3674fdcf9d05692d35dd0208330c54b9` |
| Timeout and import custody log | `26d65a220635d86a9682eb3dfffe7ba56ebb1cd6df2807d726a6b44ae3d0d456` |
| Mixed comparison log | `230752be78186538970bd412e80448d66120a4db2af8cf0cd3fe090aa1c9707a` |

## Complete a disjoint ordinary READ while another is held

The private native receiver can now track two independent READs, with
no second executor. Both use the same host service and each keeps its
own view, raw lease, descriptor handoff, completion and deadline. The
receiver admits a peer only for a different inode, with a free slot and
no older deferred frame. Mutations still wait. The parked WRITE path
retains its previous single READ slot.

The mounted test stopped the first read in a member `pread`. With two
workers, a read of a different file on the same mount returned exact
bytes using a different worker thread before the first hold ended.
With one worker, the receiver posted the peer but it did not finish
until release. With overlap disabled, or an older same-inode read
already deferred, the receiver did not post the peer during the hold.
There was no WRITE submission or selector change before release. On
clean runs the subsequent overwrite synced, scrub found six clean
blocks, and cold reopen matched all three files.

In the timeout cut the peer returned exact bytes while the first read
remained blocked. The first read and a later same-inode overwrite both
returned `EIO`; the three checked selector regions stayed unchanged.
The worker retained the import lock after the owner died. After worker
exit, cold reopen selected the predecessor. The Rocq model checks that
one successful read cannot retire the other read's lease or clear its
fence; mounted tests cover the actual transport and lock lifetime.

Three rotated, untraced rounds compared the same TideFS binary with
one or two pending READ slots and an OpenZFS arm. Each Pool issued 32
128 KiB overwrites with `fsync()` and 512 direct 64 KiB reads across two
unchanged files. All 18 runs reopened with exact data. The guest had
six virtual CPUs and the timed intervals recorded 22–41% CPU steal.
The arms matched the application sync boundary and file-backed test
disk, but did not prove identical cache or lower device behavior.

| Pools | Median elapsed, one slot / two slots / OpenZFS | Read p95, one slot / two slots / OpenZFS | Write p95, one slot / two slots / OpenZFS |
| --- | ---: | ---: | ---: |
| 1 | 2.73 / 1.64 / 0.68 s | 20.38 / 19.22 / 7.85 ms | 51.99 / 78.90 / 26.49 ms |
| 2 | 3.04 / 3.50 / 0.95 s | 30.48 / 38.53 / 10.69 ms | 115.25 / 127.00 / 32.56 ms |

OpenZFS finished faster than either TideFS arm in all six matched
rounds. Two slots beat one in two of three one-Pool pairs and only one
of three two-Pool pairs. Separate traced runs recorded 2,048 and 1,524
worker member `pread` calls at one and two Pools, respectively. They
logged 681 missing exact handle bindings across the two-Pool run and
none in the one-Pool run. These are counts of attempts, not causes or
throughput. Keep the candidate private.

| Item | Revision or SHA-256 |
| --- | --- |
| Private runtime | `9c4b3303018714eca485e3d84c66f7a5595220ad` |
| Mounted fixture | `5af18239036723e85a86c29101385133cd62ca85` |
| Checked model | `3c19c819a8157bf732540ea807d9027af0e58495` |
| Mixed fixture | `4db25627fb0ada8e9e63557befae74a7c11997c7` |
| Linux candidate | `009f9319e4ff9331b0f37d7a0217c246c274565c9e14ee9beabe9abd76a4639e` |
| Two-worker progress log | `7a215d6cba0a9a9c29ea1a6aa66251c4084ddf40f17bd3224634c68b9369e4fb` |
| One-worker control log | `59283db59c4304f18b08a5ba4fe150d1065d6da2e3ae61340d8f03a0ad8157fe` |
| Older-frame control log | `667a9a5b0e8c244501b661abf0e38274ae6dbb89cce6233bc40703e32193d5c1` |
| Timeout and import custody log | `faca1c4f05b7d0d16e4b951e60bf21d65c8bd90ec7809b6a521906244feb4e89` |
| Overlap-disabled control log | `7687219a79832771185d3b997093675612669d906e212251e837843a22826932` |
| Matched and traced comparison log | `4f9508d8884d9f0f76a1b4bb06b9453d2b376c7502aaa6ecda3eb9fbb419408d` |

## Split the exclusive inode sync at checkpoint publication

Checkpoint publication was the longest part of `sync_inode` in all
288 traced native syncs. Its median was 20.19 ms in the first trace.
The final file-sync barrier took 0.045 ms. This workload does not
support removing that barrier or adding more WRITE threads to shorten
this part of the owner turn.

A second trace split checkpoint publication itself. All 288 syncs
staged a combined filesystem checkpoint candidate. The owner spent
most of this interval preparing and checking reclaim queue state and
publishing through the Pool runtime. Together those two intervals
accounted for a median 98.3% of checkpoint publication per sync. Pool
publication was the largest interval in 208 syncs; the reclaim queue
interval was the largest in the other 80.

| Checkpoint phase, second trace | Median, ms | p95, ms |
| --- | ---: | ---: |
| Load and authenticate predecessor manifest | 0.097 | 2.367 |
| Prepare and seal filesystem metadata | 0.142 | 0.503 |
| Compose root updates and choose route | 0.012 | 0.024 |
| Prepare reclaim queue update, including selected index and page checks | 6.789 | 39.008 |
| Publish through Pool runtime and install queue candidate | 12.857 | 36.159 |
| Enclosing checkpoint publication | 23.090 | 75.825 |

Both trace series used three rounds at each Pool count. Each Pool ran
32 positioned 128 KiB overwrites with `fsync()` and two readers with
512 combined direct reads of unchanged files. All 12 runs reopened
with exact data. These are elapsed owner intervals with tracing on and
36–43% guest CPU steal. They neither measure storage latency alone nor
show which individual reads, writes or barriers account for Pool time.
The staged route identifies the filesystem candidate, not proof that
an individual lower Pool publisher or fallback succeeded.

| Item | Revision or SHA-256 |
| --- | --- |
| Private inode sync instrumentation | `c4543b66b3d2f6d0323079f0e8841e2a4bb1c403` |
| Outer trace fixture | `260eda9a569acada6c89ab7e275dde2b8884a6cb` |
| Outer trace candidate | `e2ccb03d23a281743e9a980f9959281618d1d7c8d4469ae2e94b022f482a3f72` |
| Outer trace log | `bd20867bd61d5acb5d59b9a793d69a44b37ac663639eca58afe26fc4571740cd` |
| Private checkpoint instrumentation | `dc22ed8fc4e09bf67ced60f9eb30930a01f8d675` |
| Nested trace fixture | `7704fff11c7e71dc25215ebf53256bb04c034982` |
| Nested trace candidate | `eb1483ac375f6afa8adc3e88f30d9bdf3c84f090d856e77dade91b6d94f7dc58` |
| Nested trace log | `72b1739982f8ed4854ee5b7dcea90f67c09bd2a0957a57288e737d8fe65379ba` |

## Locate reclaim verification and the shared raw checkpoint seal

Selected reclaim page checks took 7.98 ms median. Encoding and
comparing the candidate queue took 0.051 ms. The page checks accounted
for a median 97.7% of the three measured reclaim intervals per sync.
The median checkpoint verified 96 selected pages and 5,250 bytes of
page payloads, excluding the index. The page count ranged from 23 to
156. These are logical payload bytes, not member traffic: each page
lookup also resolves and checks its current placement receipt.

| Reclaim interval | Median, ms | p95, ms |
| --- | ---: | ---: |
| Read and authenticate selected index | 0.081 | 0.156 |
| Parse index rows and verify selected pages | 7.983 | 59.258 |
| Encode and compare candidate pages and index | 0.051 | 0.825 |

All 288 filesystem candidates reached the shared raw Pool publisher,
and all 288 used the singleton prepare witness. Neither the protected
Pool fallback nor the filesystem fallback selected a checkpoint.
The prepare interval was longer than the subsequent verified prefix
read in every sync.

| Shared publication interval | Median, ms | p95, ms |
| --- | ---: | ---: |
| Plan dependencies in the object store | 0.125 | 3.231 |
| Stage dependency appends | 1.306 | 13.955 |
| Encode and stage canonical root and receipt | 0.114 | 2.255 |
| Prepare witness and make staged prefix durable | 5.321 | 15.598 |
| Read back and verify the persisted prefix | 0.127 | 0.257 |
| Verify the dependency placements | 0.075 | 0.176 |
| Select checkpoint and finish its barrier | 3.307 | 8.807 |

The prepare interval in `sync_raw_checkpoint_with_receipt_witness`
includes staging the witness, flushing buffered bytes, checking the
tail before and after `sync_data`, and verifying the witness. The last
table row also includes verified root and receipt reads and Pool
completion work. Neither interval isolates a device flush or the cost
of installing selector copies.

The same mixed workload ran three rounds at each Pool count. All six
runs exported and reopened each of their nine Pools with exact data.
Guest CPU steal was 37–44%. The trace measures elapsed owner time, not
physical I/O latency or the speedup from any proposed change. The
instrumentation and workload fixture remain private.

| Item | Revision or SHA-256 |
| --- | --- |
| Private reclaim and publication instrumentation | `26a44c677395342933653f0e021408d9d561d378` |
| Trace fixture | `ea3a21d5c2a5d3101acc62881991124fb494eb73` |
| Mounted candidate | `d094ae8537d48fd84a33394a1f0a958a6463a1c6c5f65f96a0c9eca5ed3671a5` |
| Trace log | `0480dcc2a41579e6571aba6f1207615c310c36a183c4ac30d7aa7a528ab97499` |

## Park reclaim verification without publishing on the READ service

A posted reclaim check lets a disjoint direct read on the same mount
and a direct read through another Pool complete while the first Pool
waits for reclaim. Both completed on a second worker in the same host
READ service. With one worker both waited behind the held member I/O.
With posting off, the sync made no reclaim request to the service.
The successful mounted cases scrubbed clean. Both Pools reopened with
exact file, peer, and guard bytes in each of the six mounted cases.

The private native FUSE prototype checks the exact selected index and
quotes up to 160 pages, with a 1 MiB cap on the raw request's returned
frames. After the content append, it parks the original `fsync()` while
the shared READ service fetches the quoted receipt, payload, and receipt
frames. The Pool owner retains the publication turn. On rejoin it
validates the frames and compares the selected root, index, and page
births before consuming a check. It compares the binding again at use,
after commit preparation. This moves the member reads, not all checksum
or receipt work, off the owner. It does not admit a second same-Pool
mutation while the sync waits.

Timeout, READ-service death, and a flipped byte in a currently selected
page all returned `EIO` without changing any of the three selector and
witness regions. The corruption fixture restored the byte before the
cold reopen; this does not prove recovery on a persistently damaged
member. After timeout and owner death the live worker still held
import exclusion. The claim became available when the worker died.
The formal model checks rejoin decisions, not the kernel's descriptor
lifetime. No mounted test retired the checked generation during the
wave. The test also did not inject damage after provider completion
and before publication; those observations are distinct from a stale
birth check.

Do not promote the runtime. Holding I/O proves independent progress,
but the posted path did not improve elapsed time consistently. It lost
to the same TideFS build with posting off in four of six matched
rounds. OpenZFS finished first in all six.

| Pools | Local check, median s | Posted check, median s | OpenZFS, median s |
| ---: | ---: | ---: | ---: |
| 1 | 7.26 | 7.37 | 1.25 |
| 2 | 7.19 | 7.33 | 1.31 |

Each Pool ran 32 positioned 128 KiB overwrites with `fsync()` and
512 combined direct reads from two readers. All 18 untraced runs and
two separate trace runs reopened with exact data. The traced runs
posted and collected 96 reclaim waves for 96 syncs. Guest CPU steal
ranged from 29% to 44%. The applications and scratch filesystem
matched; TideFS used a file member and OpenZFS used a loop over its
file. The tests did not establish equivalent cache or member I/O
behavior.

| Item | Revision or SHA-256 |
| --- | --- |
| Private rejoin model | `ce5ee02bfb7203f2fcf33e43eeae08fef3de765e` |
| Private native parked reclaim implementation | `7c6cb0b797e0bfae62514c3a835c83ce3efea2b6` |
| Runtime candidate | `244063b128a926eaee46dd25b6c3ffb7324442bdf21dc859db8c180b5f24b23c` |
| Mounted hold fixture | `8b63f3f1a077d3c113e64a2bf37027a901b63888` |
| Timeout custody fixture | `019ed5a4155d51144f150bf4e7ea4ca09a882f51` |
| On-member corruption log | `1f5182a293ff138b0635638f9eccbefdc731907d8f5688f6c6854395cc693e8b` |
| Matched workload fixture | `791e35b798325d1eb5b9daa8899a36900b9b2489` |
| Matched and traced workload log | `bf6d4f04e927c41c9102a016959aff6dfa2ab91a317104bd10039b4e5dd960cf` |

## Count the two durable writes in the native raw checkpoint

The owner spent most of the measured prepare and selection intervals
inside two distinct `fdatasync` calls. This narrows the target: moving
selector verification to another thread would leave both waits. The
separate final Pool check reused the selector barrier in all 288 syncs.

The trial traced three one-Pool runs and three two-Pool runs on a
scratch Linux guest. Each Pool issued 32 positioned 128 KiB overwrites
with `fsync()` and 512 direct reads. Posted reclaim was off. The trace
matched each foreground sync to its combined filesystem checkpoint,
singleton shared raw prepare, and prepared selection. All six runs and
all nine cold reopens matched the expected bytes. The base build without
the new counters passed a separate repeat of the same matrix. Neither
set is an untraced performance or OpenZFS comparison.

| Owner interval | Median ms | P95 ms |
| --- | ---: | ---: |
| Prepare, entire Store interval | 3.103 | 22.842 |
| Verify old copies and stage witness, including prepare checks | 0.041 | 0.086 |
| Flush staged append, including shared WRITE round trip if used | 0.642 | 7.980 |
| Read stop header before prepare sync | 0.007 | 0.016 |
| Prepare `fdatasync` call | 2.230 | 6.284 |
| Read stop header and witness after prepare sync | 0.015 | 0.027 |
| Prepared selection, entire Store interval | 2.318 | 10.302 |
| Selector `fdatasync` call | 2.225 | 9.736 |
| Final Pool check with selector coverage | 0.041 | — |

Each prepare took six single-attempt positioned reads, one owner write
and one `fdatasync` through the raw I/O wrapper. The reads checked three
predecessor copies, the stop header twice, and the prepared witness. The
write staged the witness. The prepare sync call exceeded the elapsed
append interval in 237 of 288 observations. Prepared selector activation
instead read the two normal copies and the witness before changing the
normals, issued two normal writes and one `fdatasync`, then checked all
three copies. The single-attempt calls exclude the WRITE provider and
other Store read paths, including decoding the receipt at its birth;
they are not a count of physical I/Os. Guest CPU steal ranged from 33%
to 39%. These are elapsed times, not device service times or a measure
of physical persistence.

An earlier traced run stopped in the third two-Pool round. A background
reclaim checkpoint received a missing or malformed shared WRITE status
and required reopen. A subsequent foreground `pwrite()` returned `EIO`.
The failure did not recur in the traced or base rerun. The failed run
did not verify cold contents. The client symptom does not identify a
send failure, worker exit, or another cause. The private provider does
not record whether its nonblocking status send succeeded; capture
accept, transfer, status send and owner receive before drawing a cause.

| Item | Revision or SHA-256 |
| --- | --- |
| Additional counters | `c14fe8df20517ff4fcf200b42308638d07e793ec` |
| Fixture | `f082c3b51fb0e6ee97608cf40bb33fbe5026a0a1` |
| Trial `tidefsctl` | `6dffbfafd915ac04ef7da730cb009423728b69faa6d48887475d6b061a67d4e6` |
| Complete trace | `b404eaff546b80b7491049d09a25834400ed5920ffadf71c84268a2738a4e3c5` |
| Base control repeat | `47099619dbc51b87519486d49078f739a45759cfbc521a9306183e1e11d60220` |
| Interrupted trace | `8321408d4880b0c3df53f0bce0dc82bcc9857f46d9a4e5572b732a8f56eedfb2` |

## Withhold the WRITE reply after a background reclaim append

A background reclaim append can finish without giving the Pool owner a
usable completion. In a disposable two-Pool test, the shared WRITE
provider finished the targeted member `pwrite` and dropped the lent
descriptors. The fixture then suppressed its one status packet. The
worker process stayed alive, and the owner read zero bytes on the
private reply socket. No foreground request was pending on that Pool
when the mounted scheduler entered the append.

The affected owner required reopen and rejected the next foreground
write with `EIO`. Both normal selectors and the witness stayed
byte-identical through the cut and refused write. The peer Pool synced
through the same provider. A cold read-only import of each Pool found
its exact last acknowledged file bytes and both untouched files. This
was a process-level recovery check on file-backed media, not a power
cut. It shows the response to a deliberately withheld packet, not why
the earlier unforced status went missing.

The trace correlates owner and provider by the sealed staging file's
device and inode. It records accept, complete frame, transfer result,
status send result and owner receive result without logging payloads
or changing the request or reply formats. In six runs without
suppression, all 721 append submissions matched a successful transfer,
a four-byte send and an owner success. All nine cold reopens matched.
The earlier unforced failure did not recur. Separate mounted
regressions on the same binaries passed the existing foreground
worker-kill cut and the same-mount two-READ-worker hold. Keep this
instrumentation private; the current evidence supplies neither a
transport fix nor an untraced performance gain.

| Item | Revision or SHA-256 |
| --- | --- |
| Private runtime diagnostics | `db9b43566712b00e614c2bac1bab7df62b971d2e` |
| Mounted fixture | `425c99d7d8729e7a2579f6edac0d7c07126e6983` |
| Trial `tidefsctl` | `6b132e21f7d7396fbbaf0d9bbe386a7f176721966c4f3016c65dc5238812d708` |
| WRITE provider | `2c70beaac2c86c6eb2aefc3c4334cdff815b3ce9084723fc0cc5fe371b2b71e2` |
| Suppression and normal runs | `a5347cc83e481d538dc41da13a8f856403161ce54e1b2a3146173f8879b9d1ff` |
| Foreground worker-kill regression | `77016802d25a1d914b883e1974bb833ffd38f3aebfb6cbefdcb522a0cd6afe97` |
| Same-mount READ regression | `f2144731ea99d14d794e4eab21d10174efc0b932e579766181d2b1ad82a8baf3` |

## Seal two admitted native overwrites together

The first full `fsync()` already drains both dirty buffers into one
filesystem root. The second sync finds its inode clean and does not
publish another root. The duplicate work is the content seal: the
native turn first seals its own leaf and manifest, then the ordinary
commit drains the peer's leaf and manifest separately. Batching FUSE
requests would not remove either content seal.

The private trial takes the second file from the Pool's existing dirty
buffers, before the first append. A lone buffer uses the singleton
path. No receiver lookahead, timer, extra worker, or wait for another
`fsync()` is needed. The existing shared WRITE provider appends both
files' dependencies in one bounded job. Each manifest uses only its
own leaf receipts. The owner retains both dirty claims until checked
completion, installs the materializations under the same owner turn,
and runs the existing root commit. The second FUSE reply still follows
the ordinary request path. This trial keeps the separate root prepare
and selector barriers.

The disposable Linux test used one or two independently owned,
single-member Pools with the same WRITE provider. Each Pool issued
one or two full `fsync()` calls after admitting the corresponding
128 KiB overwrites on distinct existing files. The same instrumented
binary ran with pairing off and on. Each width and switch state had
36 Pool samples across the one- and two-Pool scopes.

| Dirty files per Pool | Pairing | Content sync calls per sample | Root prepare | Selector | Subsequent clean syncs |
| --- | --- | --- | --- | --- | --- |
| 1 | Off | 1 in 36/36 | 1 | 1 | 0 |
| 1 | On | 1 in 36/36 | 1 | 1 | 0 |
| 2 | Off | 2 in 32/36; 7 in 4/36 | 1 | 1 | 1 |
| 2 | On | 1 in 36/36 | 1 | 1 | 1 |

These counters record Store calls in the foreground sampling window,
not physical flushes. The window can also include background work;
the four high-count samples also recorded `sync_all`. A separate
baseline without the pairing code found two content calls in 35/36
paired samples and four in the remaining sample. All 12 Pool reopens
in the switch matrix matched both files and the untouched neighbor.

The cut held the actual member `pwrite` inside a shared WRITE worker.
Both syncs stayed pending and the affected Pool's three selector
regions were byte-for-byte unchanged while the peer Pool synced using
the same provider. Killing that provider returned `EIO` to both syncs
and to the next write on the affected Pool. The three regions stayed
unchanged. Cold imports recovered both predecessor files in the
held Pool and the acknowledged overwrite in the peer. The release
control acknowledged both edits, passed scrub and recovered the exact
successors. The kill affects the provider host-wide; it does not prove
that the peer can continue writing after provider loss. These are
process-level cuts, not power-loss tests.

| Item | Revision or SHA-256 |
| --- | --- |
| Count-only baseline | `65f7bf29c64e7344a8f99a1d9d52359e1b022f14` |
| Pair runtime | `f8b70fc1665faf07b5b53989ba1f09bb584dfb29` |
| Count fixture | `1debec0efd57f888b60d5f93d7cfc80ad718998f` |
| Cut fixture | `02002b3e3a3e32839bc9bec3afde69d22b5727d5` |
| Trial `tidefsctl` | `bf27dbac1872090b6dd021bf37c6a525e9cc6c2668e1878163fd01c174f480e8` |
| WRITE provider | `6d0ee39e13c996f43772451f4f48f929f2c0ec1da1ac5053a1f0767922e6ceab` |
| Switch matrix | `a961982c76e43b127ddeaad36038cad34bcb4b0b182ec5dd1380c189c0710e42` |
| Cut and release | `eebcd3e040da6eafdb61f6a12eaf2079c6b241435abbd69a3c7e096e1c354ea2` |
| Rocq model, five closed obligations | `79d0e1a248cd1682d8fbaed5fa4cddcb2f14263a` |

### Put two signed overwrites in the native prepare prefix

The December 18, 2026 Linux fixture put two compressed 128 KiB
replacements and their manifests ahead of the typed root, its metadata,
and reclaim queue in the native raw checkpoint. The Store trace showed
one prepare `fdatasync`, one selector `fdatasync`, and no standalone
content seal for this selection. The Pool's final publication check
reused selector coverage. The fixture ran ordinary commit cleanup
after selection, outside these counters. This was a file-backed member
fixture, not a FUSE mount or a physical flush count.

The fixture used two admitted overwrites of existing two-chunk files.
On read-only cold open it recovered both edited ranges, both unchanged
ranges, and the original files in a retained snapshot. It also checked
the signed root, selected reclaim index, extent maps, and space
counters. A stale quote left both buffered claims, the queue, the
selected root, and the append frontier unchanged. A closure larger
than the shared prepare bound also left the selected root, frontier,
and claims unchanged. Separate Pool tests checked owner replacement,
receipt order, lack of credit, and a post-append readback error. The
error fenced the owner; cold open recovered the predecessor.

The [December 17 mounted trial](HOST-SELECTOR-PAIR.md#combine-content-and-checkpoint-prepare-on-mounted-fsync)
used an older posted checkpoint path. Its combined prepare beat the
TideFS control but lost to OpenZFS in all four untraced rounds. The
native code measured here submits the append to the shared WRITE
provider but waits for the reply inline. Routing mounted fsync into
that call would keep the receiver from serving qualifying reads during
the wait. Leave the fixture off the mounted path.

| Item | Revision or SHA-256 |
| --- | --- |
| Native base | `02002b3e3a3e32839bc9bec3afde69d22b5727d5` |
| Private fixture and publisher | `3e78ea281063caf0a4ecb59cbd211b9f283f90cd` |
| Linux Pool tests | `3d8f81a973ee5b8c255a2edb1d52202ec3aaddf0568c19fe30ccc6ce4945805c` |
| Linux signed recovery tests | `750f89fa475966aa2060017a1532161cde1d405d689c27f515fc552fbda98363` |
| Store call trace | `4c0fb0f1dadb3f7cc91b4bbc19ac155c9a7a626e6018e5699d5e2c3292cabd54` |
| Rocq quote and dependency assumption checks | `6ec02478379155588877d3276bd10ca1b256c175244c75fb0721a0491c1e75af` |

### Post the native root append without handing off selection

A private Linux fixture held the real shared WRITE worker before it
wrote the canonical root records. The owner had written the next
witness; both normal selector copies still named the predecessor.
Polling returned pending, and a different Pool owner could not collect
the append. That Pool selected its own checkpoint through a second
worker in the same service before the first append resumed.

| Held append outcome | First Pool on cold reopen |
| --- | --- |
| Release; owner verifies the witness and prefix, then selects | Exact successor and receipt |
| Kill the WRITE provider before it writes | Exact predecessor and receipt |
| Drop the pending token without collecting a reply | Exact predecessor and receipt |
| Restore the old witness while held, then release the append | Exact predecessor and receipt |

In the release case, both normal selectors still named the old
root after the prepare barrier. They changed only when the owner
verified the prefix and selected. In the other three cases they
stayed unchanged, and the same owner refused a retry. The peer
recovered its acknowledged root and dependency in all four cases.
The test used disposable file-backed members and did not mount FUSE.
The provider-loss case is a process cut, not a power-loss test.

| Item | Revision or SHA-256 |
| --- | --- |
| Native base | `3e78ea281063caf0a4ecb59cbd211b9f283f90cd` |
| Private Store continuation | `936ed0d4bda1d7d8d1b65cc42768b4104845ef88` |
| Private Pool fixture | `fec8861efedc7b6048a7bc68830887704904f213` |
| Linux test and regression log | `6cde071f305dc0f5b49e137f1eb63e13c5628ec6af780b67ea8b2663807242a2` |
| Rocq compilation and assumption check | `e70ed2b02bbb05140ba7ad843b0286e87e58d01206b3dd29392066a9b0b9e012` |


### Time one content seal without a pairing wait

The unpaused trial grouped the same two 128 KiB overwrites used in the
[copy census](#count-ordinary-append-copies-separately-from-member-readback).
With the pair enabled, every sampled two-file epoch issued one content
transfer of 265,380 bytes. The control issued two of 132,738 bytes each.
Both arms issued one root prepare and one selector barrier per epoch.

| Routing sample, 12 epochs per Pool | Pools | Content transfers per Pool | Content sync calls per Pool |
| --- | ---: | ---: | ---: |
| Two files, pair off | 3 | 24 | 24–34 |
| Two files, pair on | 3 | 12 | 12–17 |
| Serial one-file syncs, pair on | 1 | 24 | 29 |

The sync counter covers the full window, including other owner work;
it is not a device flush count. The pair took the singleton path for
all 24 serial syncs. Each returned before the next write started.

Separate timing runs disabled tracing and held no writes. Each Pool
ran 16 epochs. Three rounds rotated the order of the TideFS control,
TideFS pair, and OpenZFS. Both filesystems used the same incompressible
bodies and sync schedule, with 128 KiB records, LZ4, BLAKE3, and no
access-time updates, deduplication, or encryption. Each used a fresh
512 MiB member on the same ext4 scratch volume. TideFS opened the file
and OpenZFS used a loop device.

| Pools | Control elapsed (s) | Pair elapsed (s) | OpenZFS elapsed (s) | Control / pair / OpenZFS `fsync()` p95 (ms) |
| --- | ---: | ---: | ---: | ---: |
| 1 | 1.711 | 1.229 | 0.440 | 182 / 147 / 100 |
| 2 | 1.289 | 1.455 | 0.427 | 128 / 164 / 69 |

Each cell is the median across three runs. The pair finished ahead of
the control in all three one-Pool runs and one of three two-Pool runs.
OpenZFS finished first in all six comparisons. Guest CPU steal ranged
from 30.1% to 41.3%; the timings do not establish device scaling.
All 34 disposable Pools across both sets passed scrub and returned exact
file and guard bytes after read-only reopen. No fresh crash cuts were run.

Keep the pair private. It removes one transfer and consolidates two
content seals when both dirty buffers are ready. It still uses a single
content append frontier and unchanged root publication. This trial does
not show independent placement for a writer arriving during the seal.

| Item | Revision or SHA-256 |
| --- | --- |
| Same-binary control and pair | `566a4f6f28369516815894357398217eeabfcac5` |
| Linux CLI | `8f2f5c5d92c1743c9428c697877eb0833e3ba567f7a81922778458a81886d9eb` |
| Guest driver | `df7337c4ba4990e1106a5d8788521bc2867cf3915acd958dc4526706e79dcc81` |
| Routing log | `d32a48dfd880117a5656e0f01d7ab4d8bc35b2f02757eefdfb6132a2550f73d3` |
| Timing log | `e75b0ff1b094f945130fefbcda001e4e04df37473fdccd3cbc7f73b62bfb6dab` |

## Verify dependencies before selecting a posted Pool checkpoint

The Pool fixture uses the same planner and selector as synchronous
shared checkpoints. It posts the combined append through the host
WRITE service and retains the root, one new dependency, and one reused
dependency. A foreign Pool cannot consume the completion. The
originating Pool refuses another mutation while the append is pending.
Without a provider, admission declines before encoding or changing a
selector.

The fixture held the positioned write against the first Pool's
file-backed member. In all five runs, a second Pool checkpointed on
another worker in the same service before the first append resumed.
The first Pool kept both normal selector regions byte-identical while
waiting. After a successful release, its owner verified the exact
prefix and dependency receipts before selecting. Cold reopen returned
the exact successor and both dependencies, including the original
receipt for the reused dependency.

Four cuts left the normal selectors unchanged and forced the first
Pool to reopen: kill the provider, drop the pending token, replace the
witness with its predecessor bytes, or damage the new dependency
after the worker replies. The last case shows that an exact reply and
a valid witness do not replace prefix verification. Cold reopen
returned the exact predecessor and reused dependency after each cut;
the peer recovered its acknowledged data in all five runs. These are
Pool tests on disposable media, without FUSE or a power-loss cut.

| Item | Revision or SHA-256 |
| --- | --- |
| Private Pool continuation | `569d56b957` |
| Private Linux fixture | `5493624e0aa692c1fe12f89bf10faa84fcb74897` |
| Private Rocq model | `c72f407c5ca9bf2a402882a4e10553d8604a1386` |
| Linux test and regression log | `f3cc928e6a0ca2e194ffde1931ab97746dfb3f9bbe252d372d77fe914168a155` |
| Linux test binary | `32f1b6e0958c0933ce8aba3beae5f8d05cc926a0398193f02f9b9b00e3122a5e` |
| Rocq compilation and assumption check | `99a6704258822ca71cbc86001bd22c279bfa19b98dd2513510b2a59528c8e97f` |

## Read on the same mount during a posted root append

The native full `fsync` trial uses the same FUSE request and owner
turn for content and checkpoint publication. Once the owner has
verified the content append, it posts the root append on the host
WRITE service. The receiver polls its completion socket. The owner
keeps the staged accounting and reclaim candidate until selection.

A worker hook held the actual member `pwrite` only after observing
the changed on-media prepare witness. Both normal selectors still
matched the predecessor. While that write and its `fsync` reply were
pending, two clean files on the same mount returned exact direct-read
bytes. The READ service issued eight member reads across the two file
reads in each run. A second Pool synced on another worker in the same
WRITE service. The two file reads ran in sequence; this does not
establish two simultaneous READ lanes during the parked root.

Release passed scrub and cold-recovered the exact successor. Killing
the WRITE service or replacing the witness caused `fsync` and the
next write on the held Pool to return `EIO`. Both normal selectors
stayed byte-identical and cold reopen recovered the exact predecessor.
The second Pool recovered its acknowledged data in all three runs.
This opt-in experiment used disposable Linux mounts and file-backed
members. It did not measure throughput or emulate power loss. The
separate content seal still runs before the root append.

| Item | Revision or SHA-256 |
| --- | --- |
| Private native runtime | `f2daddc88e48539706d4f9933d537b28991e532a` |
| Private Rocq model | `85ae1093368e463ce013c3d546cd2707118c64fd` |
| Linux CLI | `3ea376ee60e66d8c29a1939deabf310a03928545d3e6b653ae8b904f732cf896` |
| Linux WRITE service | `63b10409e4df4c6b4d7c73a3c2eb627b6b2d50db1a694019ba4e166c6a54e4fc` |
| Linux READ service | `9a27452a43082c456b38e40c1e8d79beaabb8bbf08738d2512e481996798fd66` |
| Fixture | `0255476039000be5c94bcffb79f33af2fbb70ff23f3c501bfd97f9f2b95e1a68` |
| Mounted Linux cut log | `2a4db22e80e59e1dc38f2ff3b686def04cfcaba7dd4705d47c75b1d8f1288e62` |
| Rocq compilation and assumption check | `7c97b18da34e49eb514d1cad5901f51c328894ece2ffd401a7bec2d34c3040ac` |

## Post two signed overwrites in one mounted checkpoint

On December 18, 2026, an opt-in Linux mount put two admitted 128 KiB
LZ4 overwrites into a single posted prepare. One file's `fsync()` took
both already admitted buffers. The Pool kept their pins and space claims
until selection and used the existing FUSE completion poll. A clean
refusal left both buffers for ordinary sync. Immediately after import,
the quote declined in the cold trial. An ordinary sync replenished the
receipt reservation before the successful trials. There is no pairing
window or additional wait for a lone writer.

The fixture held the first and only WRITE append for the pair after the
prepare witness changed. Both normal selectors remained byte-for-byte
unchanged and the caller had not received success. A different worker in
the same host-wide WRITE service finished a second Pool's sync during
the hold. There was no separate content seal in the release window. The
Store counted one prepare `fdatasync()` and one selector `fdatasync()`;
the final Pool sync recorded that they already covered it.

| Cut | Mounted result | Cold result |
| --- | --- | --- |
| Release the append | Original `fsync()` succeeded; the other file was already clean; online scrub passed. | Exact pair successor and exact untouched file bytes; exact acknowledged peer. |
| Kill the WRITE service | `EIO` on the held sync and on a subsequent write; normal selectors unchanged. | Exact pair predecessor and exact untouched file bytes; exact acknowledged peer. |
| Replace the witness with its predecessor bytes | `EIO` on the held sync and on a subsequent write; normal selectors unchanged. | Exact pair predecessor and exact untouched file bytes; exact acknowledged peer. |

A separate trial timed out on a same-mount direct read of an untouched
file during the LZ4 hold. Open-read registration currently requires
compression to be off for the entire filesystem, even if a particular
chunk is stored plain. The earlier uncompressed read result does not
cover this configuration. Keep the pair runtime private. Use exact
receipt-bound chunk evidence and a bounded decode path for compressed
reads; do not make a compressed frame eligible for the plain decoder.
These process cuts do not cover a power cut, late status, snapshot
retention under the mounted pair, or matched OpenZFS performance.

| Item | Revision or SHA-256 |
| --- | --- |
| Private runtime | `95416e50ddcf2609c7c80e7c0ba2a5db78a28df3` |
| Private Store counters | `238f25768390478320df2f80a39f5dbef01177be` |
| Linux CLI | `a5e26faa40d2651d2d5a25d80efe320680944d53277a08c6800643bf8233736c` |
| Linux WRITE service | `8603c759fb509b4089bb3434f470453b2d341d9abcb1bc71e6d34569ec0761aa` |
| Linux READ service | `336aa3dcafdc038f2fcaf3a23991cee29cd5571780f1f6daa959ffb66aaa666a` |
| Mounted fixture | `483cb8f447b673de75e634be502fde13b6d5c0086a120a326a974d6979ae6319` |
| Release, kill, witness log | `6d5a06830abaa10696deae9234f2382a44e96153444611465454824c862236c5` |
| Compressed mount read failure log | `91d1b301bb5a8cd97e1b0df4407509fba657518d403ce59f2843d9220344f316` |

### Time the signed pair without holding the writer

The signed pair ran without a delay hook or a pairing timer. Each round
wrote both existing 128 KiB files before starting two full `fsync()`
calls on the same mount. The control used the same TideFS binary with
the pair disabled and posted roots enabled. OpenZFS used `sync=standard`,
128 KiB records, BLAKE3, LZ4, no atime updates, and no deduplication.
Both used fresh 512 MiB members on the same ext4 scratch volume;
TideFS opened the file directly and OpenZFS used a loop device.
The files contained a different repeated 1 KiB pattern per write.

Each timed run covered 24 rounds per Pool. Three runs per configuration
rotated the order of the three arms. The table excludes the separate
routing runs. Each run checked both files and an untouched file,
scrubbed, and verified the same bytes after read-only reopen.

| Pools | Control elapsed (s) | Signed pair elapsed (s) | OpenZFS elapsed (s) | Control / pair / OpenZFS `fsync()` p95 (ms) |
| --- | ---: | ---: | ---: | ---: |
| 1 | 2.606 | 2.211 | 0.765 | 216 / 149 / 123 |
| 2 | 1.877 | 2.102 | 0.762 | 120 / 117 / 81 |

Each cell is the median across the three runs. The pair beat the
control in two of three one-Pool runs and one of three two-Pool runs.
OpenZFS finished first in all six comparisons. The guest reported
33–41% CPU steal in the timed runs; this is a missed performance gate
on this guest, not a physical-device scaling result.

The routing runs took the pair in 23 of 24 rounds on each of three
Pools. Each Pool logged one quote refusal, consistent with the earlier
cold-import cut. Both TideFS arms counted 24 posted prepares and 24
selections per Pool. The pair removed a separate content seal in the
held-writer trace, not another root publication in this workload. With
the pair enabled and only one dirty file at a time, no pair formed.

An incompressible smoke run also took zero pairs. The current draft
requires two compressed frames, and two full 128 KiB bodies alone
exhaust the Store's 256 KiB combined-prepare budget before framing.
The longer incompressible matrix stopped at a busy OpenZFS export;
that incomplete matrix does not qualify performance. Cleanup released
its disposable resources. Keep the pair private. Treat the bounded
inline pair as a compressed fast path. For a general write path, test
receipted payloads outside the small root prepare without adding a
redundant seal to the serial case. Keep exact dependency readback and
the prepare-before-selection boundary until a replacement is proven.

| Item | SHA-256 |
| --- | --- |
| Compressible test driver | `075a3a4de3959109133d9f8ebabfb80669a5323caed9b194f08cb2a956723cb7` |
| Compressible test matrix | `0a730ecbe6074290c99066b102835ffadb7cbd3222a60483e7df940b78f63565` |
| Compressible test log | `5399e1ded00e44ec7a8c6062174a0304eb4fe9e5faeb95785a057af2fdf3f473` |
| Incompressible smoke log | `7c0acea8dd4bda5a75a25629b42a786a78eacc6ec2f427578cba3495dd0ce8e3` |
| Incomplete incompressible matrix log | `00e4c25bb9f2ee285e8f442fc93ed6cb1079af7e5645ef3a5911f345bcfb95bf` |

## Read a plain chunk on an LZ4 mount during the held pair

On December 18, 2026, the shared READ service returned a 4 KiB direct
read from an untouched file on the same LZ4 mount while the signed pair
waited in the shared WRITE service. This file contained one 128 KiB
chunk stored without compression. The test counted four member reads:
the manifest, its receipt, the content frame, and its receipt.

The opt-in path checks the small manifest when opening a clean file.
It uses the indexed frame size to screen out compressed chunks. The
size is only a hint: the Pool must still match the current manifest
locations and validate the raw frames, exact receipt generation,
payload checksums, and plain chunk identity on every read. The trial
leaves other read and mutation paths unchanged.

The release, worker kill, and replaced-witness runs each returned exact
read bytes before releasing or killing the held writer. In two further
runs, the fixture damaged the untouched chunk's raw frame or receipt.
The direct read returned `EIO` without changing the normal selectors
or completing the writer. After the fixture restored the bytes, a new
read succeeded before release. Both Pools recovered exact bytes in all
five runs. The release runs passed online scrub and still counted one
prepare and one selector barrier without a separate content seal.

This path does not decode an LZ4 frame. It covers one plain-stored
chunk, not mixed or compressed ranges, and does not qualify performance.
The Rocq model checks that an open-time size match cannot substitute
for verification at reply. It does not model media or the kernel.

| Item | Revision or SHA-256 |
| --- | --- |
| Private runtime | `81169acc580826160de4ab308ca2701cf6126b54` |
| Private Rocq model | `1aaee93cf4b95296d44c73662b855f59d18d215f` |
| Linux CLI | `354345193a4d8407d09549bb6b33fa938c6338edd5379645368e9f6c0f763792` |
| Linux WRITE service | `8ed8562295571c487e181b93aad3f63440b79f9d11d54ef7a3b0a955a60e9898` |
| Linux READ service | `8987af59c44c321f2503e7ec9e5ad9776da45c27b5ea9e31c769c9462aca572f` |
| Mounted fixture | `a6ca948603163c27cfa8a75119ed25f16bb9ddf7c8ad7347ce241c6ac5a4c9a9` |
| Five mounted cuts | `8b18fcece2ae1ae73814be89e0c20e16058d3f9a99ade12402f80f478da4c2eb` |

## Interrupt a mounted READ before its provider retires

In two disposable Linux runs, a caller sent a signal without restarting
its 4 KiB direct read. TideFS matched the kernel's `FUSE_INTERRUPT` to the
parked read and replied `EINTR` before release of the first manifest
`pread`. The mount kept the provider slot and raw placement pin. On the
other shared READ worker, a preopened file on the same mount and a
preopened file on a second Pool each returned the exact bytes before
release. The worker trace showed one manifest and one data stage for
each of those reads, with no inline fallback.

After release, the interrupted operation drained the manifest's terminal
status without posting a payload read or sending another reply. A retry
used the shared READ path and returned the exact bytes. Both Pools passed
online scrub and recovered the exact seed files on read-only reopen. The
three selector regions on each Pool matched before and after the read
sequence. Disabling only READ interrupt dispatch made the test fail at
the `EINTR` check after the same held `pread`.

The adapter consumes the exact reply once and leaves the provider work
parked. If a timeout or transport error prevents terminal collection, the
existing drop path fences raw reuse before it releases the pin. The Rocq
model checks those state transitions, not Linux scheduling or physical
descriptor release. These runs cover a two-worker trial with preopened
plain files; they do not cover a full deferred ingress queue, interruption
at the data stage, compressed reads, or matched performance. Keep the
runtime private until those gates are resolved.

| Item | Revision or SHA-256 |
| --- | --- |
| Private runtime | `c8adb61dbd5fdec4a343dd293de7d8259d3dbdb7` |
| Private Rocq model | `010da27ede4b57748cab1571bdb2a295b383ea05` |
| Linux CLI | `5405d6a33c745dfba178377c879ab746a79831bb548bd6b846e4ee10dbbdf5f9` |
| Linux READ service | `103423637bc409ab122109067799cf5a8c340c8974e6ebfc5a34485d64fcf33b` |
| Mounted fixture | `4739202acf8b6d87bc81f460621c853733a9546a813678a5a7361905cda0efa6` |
| First passing run | `7127257fb9c0c22262dfd4afda7247eca14943bc19b3c1dbbc768077abb42551` |
| Repeat | `dfc291a46551e8e467541962de38e5ca8e202ff35a8a258fa9e6def9fd6b852f` |
| Dispatch mutation | `0d20d109c27b908d666681570108fb35f50d3e6576906bb6764a7b492b643c61` |


### Split the full overwrite pair before the root suffix

The split let two incompressible 128 KiB overwrites share one prepare
barrier without raising the 256 KiB root-suffix limit. It did not
qualify against OpenZFS. Keep the runtime private.

The ordered draft used the same receipt quote and signed filesystem
closure as the compressed pair. Its two chunk-and-manifest pairs fit a
separate 320 KiB framed prefix budget. The Pool priced both ranges in
one settled append span before staging and kept the existing exact
receipt and placement checks. One shared WRITE job used one sealed
buffer and two positioned writes. The first installed the payloads,
receipts and an intermediate zero stop. The second replaced that stop
with the metadata suffix and final stop. The same worker held the
import claim across both calls and reported completion only after
releasing it. The Pool owner kept the witness, exact contiguous
readback, prepare barrier and separate selector barrier. This changes
neither the on-media layout nor the authority to reclaim or reuse.
It does not remove a buffer copy or let another writer use the span.

In four mounted cuts, the first write was 265,380 bytes. The second was
18,326–18,376 bytes. At the hold between calls, each exact payload
appeared once in the first range and a 96-byte zero stop remained at
the suffix offset. The normal selectors still named the predecessor.
A peer Pool synced before release on the other WRITE worker. Release
recorded one prepare and one selector barrier, with no separate content
seal. Both successful Pools passed scrub, and fresh read-only mounts
returned the new bytes. Killing the worker, writing only 1,057 bytes
of the suffix, or replacing the witness returned EIO and refused a
subsequent write. The interrupted Pool reopened read-only with both
old files, and the peer reopened with its completed overwrite. These
are process and transfer cuts, not physical power-loss tests.

The unpaused comparison used the same binary for the two TideFS arms.
Both enabled posted roots; only the split arm enabled ordered pairing.
Two writes entered before their independent concurrent `fsync()` calls,
with no timer or worker hold. Three rotated rounds of 24 epochs ran at
each Pool count. OpenZFS used standard sync, 128 KiB records, BLAKE3,
LZ4, no atime, encryption, or dedup, and enabled flushes. Both used fresh
512 MiB files on the same ext4 scratch volume. OpenZFS used a loop device;
TideFS opened the file directly. This does not equate their caches or
member I/O. Guest CPU steal ranged from 30.1% to 42.7% in the main
untraced runs.

| Pools | Median elapsed, control / split / OpenZFS (s) | Median run p95 `fsync()`, control / split / OpenZFS (ms) |
| --- | ---: | ---: |
| 1 | 2.682 / 3.019 / 0.832 | 207 / 268 / 94 |
| 2 | 2.665 / 2.655 / 0.707 | 188 / 175 / 39 |

OpenZFS finished first in all six comparisons. The split beat the
TideFS control in three of six; variation does not support a speedup.
Separate routing runs took the split in 23 of 24 epochs per Pool, with
one quote refusal. Both TideFS arms issued 24 prepares and 24 selects
per Pool. In the width-one trace a lone file used 24 prepares and 24
selects, with zero pairs. The 26 completed runs passed scrub on 37 Pools
and recovered exact bytes after read-only reopen. The width-one timing
was a single control, not a latency qualification.

The trial saved a separate content seal in the held pair, but did not
reduce publication count in the unpaused workload. It added a second
positioned write to the prepare and retained full readback. Do not
promote this transport or raise either bound to improve eligibility.
Use the mounted cut as a control for custody and recovery; require a
new design to reduce work the ordinary same-binary control actually does.

| Item | Revision or SHA-256 |
| --- | --- |
| Private runtime | `5bc36be67d88a009725318d9deb33f668fad873c` |
| Private proof model | `db3a66512f813a175e36943e7b353cb956d8ecb8` |
| Rocq log (four closed theorems; no runtime refinement) | `f0532d0e8a885018e887fe9f2fc1415078fabe8f12825919a931ee3c625a3996` |
| Linux CLI | `b62578fbb2f59a02aa8a008d01e30a472dc20810f18e3f6ff32030a736864f32` |
| Linux WRITE service | `bfb8bf35e7e107b9a432b47f9893be49f8b3a88c40e6fd478856ae427f3944ea` |
| Cut driver | `871c732db4041daf1d545890d42a6ae60c73a88dba6bc33ea7ff77c0c99db3cf` |
| Cut interposer | `bdc7db300966bc4ffc6a978adacad2f4154d870efabe3132d2e1f01da58a97b7` |
| Four-cut log | `d4b5058386aa45e5c782957de20b085e8f72896a5e0bb0c5e014e466306dea3e` |
| Comparison driver | `e27e21fbf9562fab93e66a2f11e002992857cc206e4a8955f2b62c9cf6d0a824` |
| Comparison log | `0f064a6265de6a467aa70ee1d8d0ada37059c4db7c9764c610df38d10f6b203c` |


### Count ordinary append copies separately from member readback

The ordinary hosted control staged two content batches and one root
batch per two-file epoch. Each batch copied its framed bytes into a
sealed memory file at the Pool owner. A shared WRITE worker then read
that file into a fresh buffer and issued one positioned member write.
The Pool owner read the same installed range back once and indexed the
records. It used the authenticated slices to compare exact data and
receipt bytes, rather than issuing a new bulk read for each record.

The fixture used the [unpaused overwrite workload](#split-the-full-overwrite-pair-before-the-root-suffix)
with ordered pairing off and posted roots on. It ran six traced trials
of 12 epochs per Pool, alternating one and two disposable Pools on
Linux 7.0.0-44. Both files were overwritten with incompressible 128 KiB
bodies before the concurrent `fsync()` calls. All nine Pools passed
scrub and returned exact data, guard, and untouched-file bytes after
read-only reopen.

| Scoped foreground batch | Count | Framed bytes per batch, median | Expected data and metadata copied per batch, median | Indexed records per batch, median |
| --- | ---: | ---: | ---: | ---: |
| Content | 216 | 132,738 | 131,208 | 4 |
| Root | 108 | 19,646 | 4,918 | 40 |

The trace joined each owner-to-worker transfer by memory-file identity,
offset and length. It matched each of those 324 transfers to one member
write and one same-range readback, covering 30,773,996 bytes at each
boundary. A separate 28,866,332 bytes were copied into the owner's
pending exact-comparison buffers. The latter count comes from the sizes
at the `to_vec()` call sites. It excludes the original frame assembly,
allocator behavior, and any copy inside the kernel. The census excludes
15 other transfers without the foreground continuation tag. It is not
a whole-Pool I/O tally or a measurement of device amplification.

For the three transactions in an epoch, the median sum of memory-file
staging and worker materialization was 0.494 ms; the p95 was 4.284 ms.
The median summed time to load the member ranges was 0.076 ms; the
median summed time to index and verify their frames was 1.266 ms.
These are traced wall intervals across processes, not CPU costs or an
estimate of the improvement from eliminating a copy. Guest CPU steal
ranged from 33.5% to 39.1%. No new matched performance claim follows.

The full-range readback checks installed frames. The exact payload and
receipt comparisons check the intended bytes and placement against
those frames. Separate reads still check the live stop, witness and
normal selectors at their ordering boundaries. Do not remove any of
those observations on the strength of the byte count. The clear target
for a copy reduction is the transport or the owned expectation buffer,
not the member check. Neither copy reduction would remove the two
content seals or change the publication count in this workload.

| Item | Revision or SHA-256 |
| --- | --- |
| Private instrumentation | `566a4f6f28369516815894357398217eeabfcac5` |
| Linux CLI | `8f2f5c5d92c1743c9428c697877eb0833e3ba567f7a81922778458a81886d9eb` |
| Linux WRITE service | `9e8b839208bb12befc8ddbfed009e1fe2d3961b08fb87bfab6221c642b3a00d2` |
| Guest driver | `d888e7d5898d9537388f7090760492e1e3dee5134d29644b9ed3fdfb8f49701e` |
| Trace log | `230e12d51b35aad2a68d91c5ef7fd929e6dee3247dcb1c950fb0ebc688ac467e` |
| Trace checker | `f66dbbc66ca50bbac6c99ee68331fe46cb85a4646f2e67bb57785ab1feec34c4` |

### Cut at the payload and fill the deferred queue

The same private binary also returned `EINTR` while its READ worker held
an already-posted plain payload. The fixture identified the payload by
its exact offset and size from a prior worker read. An unrelated inode on
the same mount and a file on the second Pool completed on the other READ
worker before release. After release, only the held payload's receipt
remained; the owner drained the status and sent no second reply.

A paired run changed the number of older, deferred reads on the first
mount. Each follower read the same inode as the held request so it could
not use the overlap slot. The fixture recorded request headers at
`/dev/fuse` receipt and checked the interrupt's target unique:

| Deferred reads before signaling | Result before release | Result after release |
| --- | --- | --- |
| Three | Owner received the matching interrupt; caller got `EINTR`. | Owner drained the late status; all followers returned exact bytes. |
| Four | Owner received no further frame; caller got no reply. | Original caller and all followers returned exact bytes. |

The peer Pool completed through the other shared READ worker in both
cases. Both Pools kept all three selector regions unchanged, passed
online scrub, and reopened with exact seed bytes. The saturated case
checks follower and retry contents, not their execution route.

`Session::run_loop` stops requesting kernel input when the native owner
turn is held and the four-frame deferred queue is full. An interrupt
bypasses that turn only after receipt. The trace establishes the
userspace cutoff, not why a particular frame was or was not queued in the
kernel. Increasing the queue depth would move the cutoff. Keep ordinary
requests bounded and ordered, and test the saturation policy before
claiming prompt cancellation at that boundary. This does not qualify
compressed reads, transport loss at the payload stage, or performance.

| Item | SHA-256 |
| --- | --- |
| Payload fixture | `a8f476cdaa7182cbd353cbb75354ee13b0592a090d80a1b39dcb9ccd7b239c50` |
| Payload run | `4ffb6e58eb7fd788697e9fea5282f20bda47c363e4e52c191e2e779409a8a7d2` |
| Three/four fixture | `ffaad29a54ec2c6c7cca5d7234e4c3c56ef31e8d81d7913ec3dcfaad6d8aa6b4` |
| Preload trace and hold | `fb8522a39623825024e16aa7a0a6c8f002a98473debc9fef136920cd96476a13` |
| Three followers | `2801e3bfd1be5930ac03abcc85ab68be9e91ea1b486c3066c43ada90564c43f6` |
| Four followers | `1eaedcc9ff40445810b6d5c8272c6539f9271a84320d15da259fe50cc8756af1` |
| Three followers, repeat | `9707472355b1d489fc337b94093d76d72eb6d2afc73b74e61a61a74ed8898ee1` |
| Four followers, prior repeat | `98701a3b88fad203cff7da9dbf4c3440ba8c0520b3e2acbb4bcc24da299cbddd` |

### Trace the pending interrupt at full intake

On the exact Linux build used above, `fuse_dev_do_read` serves queued
interrupts before forgets or ordinary work. `fuse_dev_poll` reports both
queues through ordinary read readiness, with no separate priority event.
At four deferred reads, TideFS stops asking for that readiness. Kernel
queue priority cannot help while the adapter does not read the device.

The fixture first drained the available frames into the four deferred
slots. Its poll hook verified the `/dev/fuse` descriptor had no pending
readiness before signaling the blocked caller. With no other client on
that mount issuing work, the signal produced `POLLIN`, not `POLLPRI`.
In the passive arm the hook left that readiness unconsumed. The caller
received exact bytes after the payload release. In the diagnostic arm
the hook forwarded that event once. The existing receiver read
`FUSE_INTERRUPT` with the exact target unique and the caller received
`EINTR` before release. Both arms kept peer-Pool READ progress, the three
selector regions on both Pools, exact cold reopen, and healthy scrub.

The diagnostic hook knew which event it had arranged and did not add a
reader or change the TideFS binary. It does not show that an extra read
at capacity is safe: an ordinary request can arrive first, and its body
must fit or have an explicit disposition. See the [intake contract](../../../docs/design/foreground-storage-redesign.md#keep-read-loans-out-of-the-exclusive-owner-turn).

| Item | Revision or SHA-256 |
| --- | --- |
| Ubuntu source tag | `Ubuntu-hwe-7.0-7.0.0-44.44_24.04.1` |
| Ubuntu source commit | `f8a33f0611396cdbc56531d1da30b903c527f928` |
| Ubuntu `fs/fuse/dev.c` | `ba6ea3712e271106ec7a7044e70bd7271f8faf4c90788e2ef3cca676799bf8e1` |
| Poll and pread fixture | `91aa9f02c726b452006c596594795dbb51a0addd49724c4899e674db41b81172` |
| Fixture driver | `b1c10bcea1ce5053ab55cbb53ef79ba17c19832d6e61e5c73b69d8a05e53637d` |
| Passive run | `ef47c328dc9f44612537069bfb948058d151b972274d4423f82b96e617c8ebb7` |
| One-event diagnostic | `ebf9fc25165b1e5c26336cc9772f5af10bf07fe88313a435ac6d228cdbb4e8f9` |

### Fence an interrupted payload read that outlives its deadline

Both arms dirtied a different file first. The reader then entered the
shared READ worker's payload `pread` and received `EINTR` for the exact
parked request. The fixture observed the dirty file's `fsync` arrive on
`/dev/fuse` while the payload read was held. It stayed pending and the
other worker returned the exact peer-Pool read.

| Worker release | Dirty file's `fsync` | Cold reopen |
| --- | --- | --- |
| Before the deadline | Succeeded after the owner drained the terminal status. The Pool selected a new root. | Exact replacement bytes. |
| After the deadline | The pending and repeated `fsync` returned `EIO`. All three selector regions stayed unchanged on both Pools. | Exact original bytes. |

In the deadline arm, the owner logged retirement without terminal status.
The fixture killed only the disposable Pool owner and checked the exact
import record. The provider still held its lock. The fixture released
the blocked `pread`, observed its matching receipt read, then acquired
the lock without restarting the provider. Both Pools passed scrub after
reopen and returned the expected bytes. The interrupted caller received
no second result in either arm.

`PostedDetachedObject::drop` fences the raw mutation gate when the owner
cannot confirm retirement. The provider's lent import descriptor keeps
custody beyond owner death; expiration alone does not close it. This
paired test covers delayed payload completion, not malformed status,
provider death during I/O, or the full ingress queue. It does not
qualify the private runtime for delivery or establish performance.

| Item | SHA-256 |
| --- | --- |
| Timeout fixture | `68716a60efacdf52936a566a7c79e47b337b6959abc933a0ff9ed9dd1cf8a9cc` |
| Terminal-status control | `4097d568bc977e304ef756cbaff638643332d752ad12dd86caa1254a4233cd7e` |
| Deadline run | `fbe95af7197d1e18d6baaa2b19f862f772c4c29b343e2e028560664a88b463b8` |
| Deadline repeat | `cf2be67bcdb0737c20c25b921956f3da7629c8d2c822ab45c450a6461dd62ee3` |

### Share one immutable READ across exact repeats

Five concurrent 4 KiB direct reads of the same handle and range shared
one verified payload loan in a private Linux trial. The owner kept one
reply identity per caller. With the payload held, interrupting a follower
and the original caller returned `EINTR` to just those two. The other
three returned exact bytes after release. In a separate run, all five
received `EINTR`; the owner still held the loan until terminal status.
The sixth identical request did not join or recycle a withdrawn reply
slot. It remained in the ordinary queue and returned exact bytes later.
The preceding binary, with the same four followers, delayed the original
caller's interrupt until the read finished.

The trial admits a repeat only before an older deferred frame, with the
same inode, live open handle, range, flags, lock owner and credentials.
With an older deferred `fsync`, the younger read stayed queued rather
than joining. In that run, terminal retirement allowed `fsync` to publish.
In the deadline arm, `fsync` still returned `EIO` and the provider kept
the import claim beyond owner death. Both Pools passed scrub and recovered
the expected files in each arm. The peer Pool made progress through the
other shared READ worker during the hold.

This path saves provider work for identical reads. It neither removes the
blanket owner turn nor solves full intake for unrelated ordinary frames.
The Rocq model checks reply identity, bounded occupancy and retirement;
it does not prove the FUSE loop or the byte comparison. The runtime stays
private pending wider admission and matched performance tests.

| Item | Revision or SHA-256 |
| --- | --- |
| Private runtime | `71d0dc0c6a8daf8535944cc7b200f537dfb6aa8d` |
| Private Rocq model | `e2e1b3b66c37931cae110626b09f1264c95520f0` |
| Linux CLI | `53f8f13612812430d230451fc1684207938a359dfd26d35e51b9c66f201a45f8` |
| Fanout fixture | `f9d60399233a7ecaa3e67df9897626e9e907e8707d7257ff90140c8eae353a10` |
| Partial withdrawal | `f71f6eee542a6bd0a6d9c10edbdb16dad098d59ae0cec84b7fc253a433fc6202` |
| Full withdrawal | `16e0705c713e8b340de5387e2566c898735faa779c279e337ab013485cbe5c48` |
| Preceding binary | `2c62f6af6d95c3deb9b796998c3eac53b58dcfb35585de75d965657d940ebfb5` |
| Conflict fixture | `2455fde08a9fa4ed60fe68c38461247b2567646c1cc2ad93facb3e22e050f733` |
| Older `fsync` control | `0be543b55dcdf5e3425f92c229bace074059b2ab59fc4c7724a5fff88a7e39ef` |
| Deadline fence | `d76face4981386429bb0b9911875a4021565b2b82ca97bae413759845abe762b` |

### Answer resident GETATTR during a parked READ

In two disposable Linux runs, six `fstat` calls returned the same
attributes as ordinary dispatch while a different inode's payload read
was held. Each call reached the native receiver and returned before the
next call. The calls did not occupy deferred frames or submit member I/O.
TideFS then received the exact interrupt and returned `EINTR` before
release. On the preceding binary, four of those calls filled the
queue. The interrupt did not reach the owner during the hold.

The private path uses the current dataset's resident inode cache or its
live inode table under a nonblocking Pool lock. It retains the normal
session access check and attribute projection, including allocation
accounting. It declines dirty inodes, refills, and tentative publication.
A separate run sent a dirty-inode `fstat` first. The dirty request queued,
and a younger clean `fstat` did not overtake it. Both calls completed
after release. This test covers handle-based `GETATTR`, not lookup or
other path traversal.

The peer Pool returned exact data through the other shared READ worker.
No selector changed during the hold. After the deliberate sync in the
dirty-inode arm, cold reopen recovered the replacement bytes. The other
arms recovered the original bytes. Both Pools passed scrub. The same
binary also passed the [deadline fence](#fence-an-interrupted-payload-read-that-outlives-its-deadline)
with a waiting `fsync`: it returned `EIO` and retained provider import
custody until release. The runtime remains private. The receive loop
still stops at capacity when ordinary work cannot drain.

| Item | Revision or SHA-256 |
| --- | --- |
| Private runtime | `88b4e23bd86f9c83446483058516410545ad7de1` |
| Linux CLI | `94eae96854d9455ac1d78e7e8b72afb935e7b396ebdfb8d901b041909a630774` |
| Mounted fixture | `9b83d51c2865c22ff4da26933b5f2ba8d8367e49cd66d749a84d92aa1edfd6ed` |
| Resident run | `983223cf8615f91255ce7e4654fa6da5b10130ab12906ab5f4244e754302beaa` |
| Resident repeat | `b0a836a6857998cdbfc27d24380ea03fcf5ded63174397d8d63eca64345dccd6` |
| Preceding binary | `251c785af068f9fafe39367d01c76686a7fb90c0f5db237e6fa51073b9dddf75` |
| Dirty-inode order | `1fbb5cf31e8b092022eacd0544c970e84e73be0efd4cd33573018c636afdb1f1` |
| Dirty-inode repeat | `b4d6a19eb3a0b62b023478f9debd59bf694a1155d9435cb6a99b27c61526ed58` |
| Deadline fence | `1fe99cecdab8e19bd07b0f791a8c9da716ea8f9be74a53537ce7b62184664b05` |

### Retry the oldest deferred read on worker retirement

The native FUSE trial reused a freed shared READ slot without waiting for
another loan on the same mount. Two positioned reads of preopened, plain
files held both workers at their payload reads. The kernel delivered a
third read, for a different range of the second file, before either
worker was released. Releasing the second worker let that file's queued
read return the exact 4 KiB while the first read remained held. The
control left that request queued until both loans retired. The peer Pool
also read through the freed shared worker before the first hold ended.

The receiver rechecks one queued READ, at the head only, after confirmed
retirement. It uses the same pinned-view admission and leaves the frame
queued on refusal. An older dirty-file `fsync()` prevented this overlap:
neither it nor the later read finished before the first hold ended.
The three selector regions on both members stayed unchanged during each
hold. Both Pools passed scrub and exact read-only reopen. The conflict
case recovered the deliberately synced replacement bytes; the other
cases recovered the seeds.

The same binary passed the interrupted-payload terminal and deadline
checks. Normal retirement let the queued `fsync` publish; missing
terminal status returned `EIO` and kept the worker's import claim until
release, even after owner death. One deadline setup attempt never
acquired a clean read view and did not reach the cut. The unchanged
retry reached it. The causal fixture requires witnessed shared READ
traffic before arming and records declined opens separately.

Rocq checked the head-only rule, refusal, and the four-frame bound. The
model assumes that the carrier distinguishes confirmed retirement from
interruption, intermediate readiness and elapsed deadlines. This trial
does not show general buffered READ admission, lower tail latency, or a
separate interrupt lane. Keep the runtime off `master`.

| Item | Revision or SHA-256 |
| --- | --- |
| Pinned control | `88b4e23bd86f9c83446483058516410545ad7de1` |
| Runtime and model | `9bd86c521cc3e2950eb738a0ddfa6ab448bbbec8` |
| Fixture on `experiment/native-deferred-read-head` | `554174a5601efda6783e7042b354e5a1e100bc1e` |
| Trial Linux CLI | `e0bad16d553c080d4ec1f75bdbf04fa26db11eed339488877f7f998f4a1ff341` |
| Control | `79c9a7a31cd6023f8dec19dfd330797cccb56fee2c6b6e0933754f0e34d4f07b` |
| Confirmed retirement | `7de60b2bc0ec6dd76fc21bd11b7ff9d08c5a0977986afeb29faf78cfd1687bd3` |
| Older barrier | `6dfd0faf95d6963c3a6cf788dfba2b48367c18d4330774ef5df36682cc5dc601` |
| Older barrier repeat | `cbdf1a2fb08a8e92df9a8e9fdc8ff8d172be08e7f49e0d3077da277a89e9948d` |
| Interrupted, terminal | `cb2f06783293df570127decd4b60ca98722428c2166aa56b0f6cfd47e9407bd9` |
| Interrupted, deadline | `76271f020ad8f4abe432fe3bb308d57ce02f537077c9d40de2e6b3fb42d29b10` |

### Cancel one unstarted read without releasing a loan

Two shared READ workers were held in actual member reads. The same mount
then received a dirty-file `fsync()` and two more reads. With one of four
FIFO slots still free, Linux delivered an interrupt for the first queued
read. The receiver replied `EINTR` once to that read's original unique,
while both worker holds remained in place. No additional member read
started and the selector regions were unchanged. The control did not
reply to the target while it was queued. It handled the requeued interrupt
after the READ started.

Only the exact unstarted READ was removed. The older `fsync` and surviving
read kept their order. After releasing the second worker, the peer Pool
read exact bytes on it while the first worker stayed held. After releasing
both, the barrier and survivor returned in order. Both Pools passed scrub
and exact cold reopen, including the synced replacement on the first Pool.

Rocq checked exact removal and the four-frame bound. The model assumes a
validated native session and unique, and unstarted requests without provider
custody. With a full FIFO, the receiver still stops reading `/dev/fuse`;
this trial does not guarantee delivery of an interrupt in that state.
The tested kernel uses the same readable poll event for pending ordinary
requests and interrupts. It prioritizes interrupts inside the device
read, where userspace must already have capacity for an ordinary frame.
This change covers neither write cancellation nor guest transport.

The same candidate binary repeated the active-read cuts. With a
confirmed worker return, the waiting `fsync()` selected the replacement.
With no confirmed return, that call and a repeat failed with `EIO` and
left the selectors unchanged. After owner death, takeover still refused
until the worker released the member. Both cuts passed scrub and exact
cold reopen on both Pools. Keep the runtime
on its experiment branch; this is a causality test, not a latency comparison.

| Item | Revision or SHA-256 |
| --- | --- |
| Control runtime | `9bd86c521cc3e2950eb738a0ddfa6ab448bbbec8` |
| Candidate runtime and proof | `d7456379f4747da63bcf584339d0c724f89ca256` |
| Fixture on `experiment/native-deferred-read-cancel` | `161e94f061c70e7bb6e9d6135642506e0513507f` |
| Candidate Linux CLI | `c12e10efb8aa2d9fc52f4663868464e6b187bbcc3f7152efcf8b890a692e6560` |
| Control | `f639f14a38bca31002ee01830d03173b381beacd066d3b67b346904b0ccf81a7` |
| Candidate | `e59db137dfa5f194f7e23f74199d485bd70f3a5ac80e28ab61be657ef0da50f0` |
| Candidate repeat | `1e87fa58012fdcc508a96bdc401e5362ae9e693873e1e7aaf7f77c9c47adda08` |
| Active READ with terminal worker return | `2049779699b80f7daf0ffe2c95b482c0519e35f620a971f5e44b6a19d2087481` |
| Active READ with unconfirmed worker on deadline | `f7f218d3dc5485330117587d0042e0847cce4f2be03d5e577a9f7d35a28b806e` |

## Compare the LZ4 paths with OpenZFS

A short disposable Linux comparison on December 18–19, 2026 tested the
same 128 KiB seeds and whole-file LZ4-compressible overwrites. Each epoch
admitted writes to one or two files per Pool, then raced full `fsync`
calls with an aligned 4 KiB direct read of an untouched file. The clean
file was either high-entropy or a repeated 1 KiB pattern. The control
used the same TideFS binary without the experimental services. The
posted arm enabled shared READ and WRITE; the untraced runs did not count
how often either route won admission. OpenZFS used `lz4`, 128 KiB records,
metadata-only ARC, BLAKE3, standard sync, no atime, no dedup or encryption,
and enabled cache flushes. Both used the same disposable ext4 backing
storage, with a loop member for OpenZFS and a file member for TideFS.

A separate two-Pool smoke test counted 20 shared READ member calls for
the plain case and none for the repeated pattern. It seeded files after
remounting with LZ4 active. OpenZFS's userspace did not expose a `direct`
property, so the smoke test checked kernel counters: each observed 4 KiB
read incremented the direct counters by one read and 128 KiB with no ARC
read. This does not classify the placement of every timed record or prove
matched internal I/O behavior.

All 24 untraced runs verified exact bytes after export and read-only
reimport. Each table cell gives the two rounds in order. The posted arm
had a slower read p95 than OpenZFS in all eight matched comparisons. With
two Pools it also had a slower read p95 than the TideFS control in three
of four comparisons. Guest CPU steal ranged from 25.2% to 43.6%. Treat
these timings as a negative qualification result, not a steady-state
estimate or evidence that codec execution dominates.

| Pools × writers per Pool | Clean file | Elapsed ms: posted / control / OpenZFS | Read p95 ms: posted / control / OpenZFS |
| --- | --- | --- | --- |
| 1 × 1 | Plain | 436, 851 / 709, 1441 / 265, 606 | 26.4, 55.9 / 90.3, 68.7 / 7.3, 2.4 |
| 1 × 1 | Repeated | 609, 382 / 1394, 255 / 416, 205 | 142.4, 101.7 / 213.8, 24.3 / 61.9, 15.1 |
| 2 × 2 | Plain | 1669, 2452 / 612, 2256 / 1136, 566 | 166.9, 132.2 / 32.3, 89.7 / 15.3, 3.6 |
| 2 × 2 | Repeated | 455, 2462 / 458, 688 / 361, 480 | 35.9, 166.3 / 43.2, 41.5 / 18.3, 12.6 |

Keep the runtime private. Use a quieter host for qualification and vary
Pool count independently of writers per Pool. Check the actual route,
placement and record policy in separate attribution runs. The
[decoded byte verification design](../../../docs/design/foreground-storage-redesign.md#verify-decoded-bytes-independently-of-the-codec-worker)
sets the evidence boundary before testing shared decode.

| Item | Revision or SHA-256 |
| --- | --- |
| Private runtime | `81169acc580826160de4ab308ca2701cf6126b54` |
| Private decoded evidence model (six closed theorems) | `dece8ac92336c528b9c7dcd48e7ce86b64626638` |
| Mounted driver | `1f2ff917f069990f73efa3ed12597b0d7dd012e7b36f8e1db3d2a4cbbdbc8dfe` |
| Route smoke log | `ef607e6c6253cc19d072c65a6988e748ee0ae2c0a193e15ffbc9f1b03e1b1604` |
| Untraced comparison log | `f607e852c67504ff9ae17c7b5175c771a73087b23a3fe5706087f770a0357396` |

## Next gate

Keep the two-read test as a progress and custody control. Exercise
live control and reclaim cuts that would withdraw a view or reuse its
pinned range. Trace registration and withdrawal separately before
changing view capacity or admitting more file types. A small or
otherwise ineligible file going through the owner does not prove a
missed admission for a qualifying file.

Measure the storage work before adding more READ capacity. Count member
reads and result copies per selected reclaim page, and separate owner
quote, rejoin verification, and time in the READ queue. Treat the
posted path as a progress control rather than a speed improvement.
Reduce the number of scattered reads without changing the existing
damage-refusal contract. For any replacement, test a stale selection
and both sides of the physical verification boundary, including reuse
with a late result. Do not equate exact indexed births with a fresh
observation of media bytes.

Keep both barriers with the [existing selector protocol](../../../docs/design/foreground-storage-redesign.md#keep-the-ordering-boundary-for-the-existing-selector-protocol).
Keep the uncompressed mounted root cut as a control. Check
cancellation and late status on the mounted signed-pair path, and
repeat the untouched-file read with a chunk that requires decode
while the LZ4 pair is held. The Pool owner retains exact readback, both durability
decisions, and the right to select.
Keep dirty claims and the selected predecessor until rejoin; a missing
or mismatched WRITE result fences the Pool without a retry.
Require one prepare and one selector call with no separate content seal
for the qualified pair. A lone writer must not wait for a peer. The Pool
retains authority, installs no projected result before selection and
fences on uncertain completion. Reject stale or oversized candidates
before the first write. Test exact predecessors and successors at the
prepare and selector cuts, including a lost reply. Measure lone-writer
and peer-read latency as well as throughput against an untraced
same-binary control and OpenZFS with verified cache and member behavior.
The content-pair trial establishes a call-count reduction, not a
performance qualification. Keep its runtime off `master`.

| Item | Revision or SHA-256 |
| --- | --- |
| Carrier base | `d6b329606c6816f98556a494df54336d798387ef` |
| Private runtime and model | `1ad4ff5a82c7a580c96765ec31ea8a5f997ec8fb` |
| Private mounted fixture | `abb621f6504c7f955500317c4ed24a3bbf06fb04` |
| Linux `tidefsctl` | `814ce49c67001d0b577c5119493546ad8e5b610d145cd8e3199b07b1f8dd8a4f` |
| Linux WRITE service | `5fca5fc542d16a71ff659f6ba2ea83591781d867b38aa5c80c2ae86dc167909b` |
| Fixture | `4033863f5bf10410ab145fb780053ba9d2d6b58032fea3243aff00b5c8fe4100` |
| Final matrix | `ac960330efe6019e7fd6f27242cb76a2873d33fbad6a509c1edf5de673b881ff` |
| Selector-sector pilot | `76e6bbdd3f7167d003e7c9e631f690924ce3bdc1f932ff1e5a4c568bfd45f181` |
| Rocq compilation and assumption check | `f0532d0e8a885018e887fe9f2fc1415078fabe8f12825919a931ee3c625a3996` |
