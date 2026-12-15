# Two disjoint writes on the current FUSE singleton

The private candidate reserved two one-use slots on the same raw
member. Two ordinary buffered 64 KiB writes to different empty files
used the actual FUSE receive loop and the shared write provider, with
no per-mount I/O worker. Only the Pool could publish filesystem state.
The two immutable keys were distinct by inode; the completion checked
the target inode and exact chunk key rather than rejecting a write
just because the other inode had committed. The fixture used a fresh
128 MiB disposable image per case and disabled kernel writeback cache.

| Test | Result |
| --- | --- |
| Two write workers, A stopped at the provider's `fdatasync` | B wrote and read back a disjoint member frame, then `write` and `fsync` returned before A was released. A was still pending and its file was empty. After release both files reopened byte-for-byte. |
| Kill the mounted owner after B's `fsync`, while A was still held | Read-only takeover refused without changing the image while the provider held the import record. After the provider was stopped, a cold read-only mount returned exact B bytes, empty A, and the unchanged guard file. |
| Flip one byte in B's exact provider frame on the cut image | Cold read-only mount refused without changing the image. This rules out recovery through a second ordinary append copy. |
| One write worker, A held at the same point | B's write reached FUSE but did not reach the member until release. A separate open and read returned exact guard bytes while A was held, as in the two-worker cases. This read used the native mount path, not the shared read provider. |

The frame offsets were 133,685,248 and 133,816,320, with 65,804 bytes
per frame. The fault changed byte 133,816,671, inside B's frame.
This was a process cut, not a power cut or either half of a selector
update. The hold was before A entered the real barrier; this tests
other requests' progress, not the kernel's behavior when the device
itself is stalled.

The candidate is not ready to ship. The reserve still supports only two
one-use slots. The [cross-Pool trial](MOUNTED-SHARED-WRITE-WIDTH.md) uses
the same write path; range reuse, shared mounted reads, and matched
OpenZFS performance remain open.

| Item | Revision or SHA-256 |
| --- | --- |
| Carrier base | `87317c636` |
| Private runtime | `1d5f02ab7e064d9c21afa1d45a5160b0b9994f99` |
| Private fixture | `64d1dbdc353f0291c0a3a0cc1f50f582ff1be293` |
| Rocq disjoint-body model | `47c445d60` |
| Linux `tidefsctl` | `155ec43cc8a40a538fdb6f73def7466a1e7eda679ae54066a4b54cd054aea308` |
| Linux provider | `1a7fce8578966769e7e2415a28d4ff2cc96f6f6930e3bbf691fe5da3f48a06ab` |
| Retained log manifest | `b3242b00f68a47fd40524ac55040b2e527bcf8d90c2b3e781ec9ee50093a540a` |


## Namespace control

The first rename probe released the body from the same process that was
waiting for `rename` to return. The probe took 27.792 s; by the time the
rename reached the FUSE callback, the hold shim had exited with its
watchdog code 194. The engine returned `EIO` and the original name was
still present. That run does not show a rename changing the selected root
and then failing. An earlier `chmod` probe used the same release pattern.

With the metadata syscall in a separate process, the fixture could
release the body without waiting for metadata to return:

| Operation | Target | Before release | After release and cold reopen |
| --- | --- | --- | --- |
| `rename` | Pending inode | Syscall had started; no FUSE rename callback | Write and rename succeeded; new name held exact written bytes |
| `chmod` | Pending inode | Syscall had started; no FUSE setattr callback | Write and chmod succeeded; mode and bytes were exact |
| `rename` | Different inode | Callback and syscall completed while A was still held | New name, empty file, and A's written bytes were exact |
| `chmod` | Different inode | Callback and syscall completed while A was still held | Mode and A's written bytes were exact |

Same-inode delay is observable before userspace dispatch on this carrier;
this test does not identify a particular kernel lock or generalize to all
metadata operations. There was no change to rename, chmod, or publication
behavior. The independent release removes the fixture's circular wait.

| Item | Revision or SHA-256 |
| --- | --- |
| Diagnostic build | `4ab31f9098c9723a20a9278041debf99f669827c` |
| Paired fixture | `6446225ad22ec7b0404f9f579bb59d1619738917` |
| Linux `tidefsctl` | `933d45660c5415c6eca4e9a36d7c0b004bc05f8af22c3d2d90aca867ab13891f` |
| Provider | `1a7fce8578966769e7e2415a28d4ff2cc96f6f6930e3bbf691fe5da3f48a06ab` |
| Retained log manifest | `fcb374fa2a60e08cb32fd68976fbe221efeebe1e582711886f5c3c2e612b9be3` |

## Reuse across mounted owner loss

The next private candidate allocated disjoint ranges from a Pool-owned
allocation group instead of burning two fixed slots. The group excluded
all detached locators still present in raw inventory history, including
retained records. A posted worker held exclusive custody of its range
until it reported terminal completion. The allocator did not interpret
bytes found in an unreferenced range as a committed object.

On one disposable 128 MiB Linux Pool, B reached stable media and `fsync`
returned while A's worker was held before its data barrier. After the
owner died, takeover refused until the provider released the old import
lock. A cold mount then read B and the unchanged guard; A remained empty.
The fixture took a snapshot and replaced B's live contents. Three more
owners used A's same 65,804-byte range with births 12,293, 16,389 and
20,485, up from 4,100. The first two retries were cut before selection;
the last synced and survived owner loss. Snapshot rollback restored B's
exact original bytes and left A empty in the restored view.

This test proves reuse of an **unselected** allocation while preserving
committed and snapshot contents. It does not show reclamation of a
previously selected range after retirement, near-full steady state, or
bounded replay on a large Pool. The trial uses a private format and a
fixture-gated write provider. Its guard read uses the ordinary mount path,
not the shared read pool. No runtime change or performance claim follows.

| Item | Revision or SHA-256 |
| --- | --- |
| Private runtime | `4019f9ac48d99dbd7df753cb87196c59380fde79` |
| Mounted fixture | `4439c93f71afffbe284686bebf7cf5387b5e6696` |
| Rocq exclusion and terminal custody model | `06418ebf249b413d8c8dac9a72e55b91eba8f406` |
| Linux CLI | `573ee43e2323b9a69d0a7af1bc7f7426ddaee3c26e344be4e6b35a6abac0e4d5` |
| Linux provider | `55a0bb8c033f7ebd7231b8e7837dd4d965ff935d7770b39ae21c51c378e5261f` |
| Successful run log | `25e38ebc7d33d34ecf340563d19abbae8eaa16ab57cc16c3b655d3730e8fb2c8` |


## Previously selected range was not reused

The next private candidate refreshed the protection set after a verified
raw inventory change, without dropping in-flight grants. The mounted
fixture selected both bodies, saved a snapshot, and truncated B. While
the snapshot existed, a new full write used a different range and
snapshot scrub verified the retained bytes.

After snapshot deletion, the owner synced 90 one-MiB pressure files but
still used raw inventory epoch 2. A second run unlinked ten of the
pressure files and left an eight-second idle interval. The result was
unchanged. Reading the first run's stopped image found the exact 112-byte
locator still in its append stream, with about 30.6 MiB of append space
remaining. A follow-up used the receipt's exact target to verify a detached
body during retirement. That change did not produce the required selection
in the same mounted workload. These runs do not establish which admission
condition kept the checkpoint from selecting or that all workloads fail.

Do not promote this path or lower the raw checkpoint threshold to make
the fixture pass. The [design](../../../docs/design/foreground-storage-redesign.md#select-a-bounded-mapping-update-not-a-new-member-inventory)
keeps raw inventory rollover for control storage. A mounted retire and
reuse must be driven by the allocation state selected with the Pool root.

| Item | Revision or SHA-256 |
| --- | --- |
| Private exact-target candidate | `e7305a1ef99246eebf9850a38e81b35dcbbebc0b` |
| Mounted fixture with idle interval | `abcd91a8afd0a318f709922eef712f58eb735ba9` |
| Rocq selection model | `7eb869fadc35ab793c522fdfafd2d0c127724252` |
| Linux candidate CLI | `6788aab94927af9f9b1f71c28c5ad3254bd2e9684c5dc6f2b6778c3d55694a72` |
| First run's stopped-image observations | `b41d801c9883ec5978c065a1ce2bbe103504c481d3a1f606c72d407917e2e7ff` |
| Final mounted refusal to qualify | `40478d1dfc6f2138b5ffa43d54eaa20d927cfcdce1ba586797446afa11be3ce9` |


## Pool root selects mapping and reuse together

A separate trial reserved one arena on a file-backed Linux singleton. The
raw span selector excluded that arena from ordinary records. The canonical
Pool receipt selected one bounded page that described the logical blocks,
the retained view, and the occupied slots. Only the initial reservation
changed the raw span selectors. Later writes could not find a body by
looking for its key in the append stream.

While the selected retained view named slot 0, the runtime placed the
next body in slot 1. After releasing the view, it used slot 0 at four new
births. Cold read-only open recovered the surviving logical blocks. When
the test corrupted a selected body, both writable and read-only open
refused the damaged view instead of choosing its predecessor.

Two process cuts exercised the actual canonical receipt selector writes.
Before the first normal copy, cold open chose generation 5. The next
writer still could not use slot 0. Before the second normal copy, cold
open chose generation 6 and the next writer could reuse slot 0 at a later
birth. The first run exposed a missing step on writable reopen: settle
the selector copies before reissuing space. The rerun verified that step
and checked both raw span selector copies stayed byte-for-byte unchanged.
These are process cuts on a file-backed member, not power-loss tests.

The trial calls the Pool runtime directly. Its retained view is not a FUSE
snapshot, and the writer does not delegate member custody. It does not
qualify an on-disk format, mounted allocation, execution pools, or any
performance claim. The next test must drive the same selection from a file
commit and keep mounted snapshots and readers on their exact births.

| Item | Revision or SHA-256 |
| --- | --- |
| Private runtime and tests | `8bcd57c89ae7792c3eaaec724866db66a2209728` |
| Rocq selection model | `909820f3becd3702ca4719ab3529b0b8f5e308ad` |
| Linux test executable | `686ecbb0ae73c86cda1352b65d412b90f001713a98778eeb26a88df0bff93a56` |
| Linux selector-cut log | `2f474964269ef8592371442cea44362885ccb986ae56b91fe7cd025dfaa11619` |
| Pool runtime suite, 133 passed and 3 ignored | `1643b38912f0023c21d6262e571cf5b7cbc4fe4b3677ea27b88ca618de1e207c` |


## Filesystem roots identify the exact birth to retain

The follow-up used a real filesystem on a disposable Linux file-backed
Pool. It checked the bounded candidate set against the signed successor
manifest and the typed snapshot sources in the proposed Pool composition.
The parent content layout had to name each tracked chunk's exact placement
birth and checksum. The test rejected a stale birth, a changed checksum,
and a wrong root authentication key.

After truncation and snapshot deletion, a clone still protected the exact
old chunk births and returned the original bytes. Staging removal of the
last clone changed the proposed protection set. The selected generation
and clone still existed, and discarding the proposal restored the same
protection. After the real deletion committed, a cold read-only open found
no remaining source for the old chunks.

This test used ordinary append-backed chunks. It proved where the prototype
can obtain protection evidence; it did not free detached ranges or route
FUSE reads. An allocator must not spend that proposal before the same
selector commits it with the file root. The test walks bounded fixtures;
production must maintain changed references without scanning all retained
manifests for each transaction.

| Item | Revision or SHA-256 |
| --- | --- |
| Private exact-birth projection and test | `1c8cdd2cc38358f2091036a1ec50312061a2b155` |
| Rocq retained-source and tentative release checks | `50ee86b4aae75e9462b94db032003a65c6562679` |
| Linux test executable | `094eeb9bc9fc75c8c1379a232c46f0cd43b8265400ee3b7aef5485927a3dedce` |
| Linux test log | `c8851e90e6b790700551e6f7898989d965f35edf0f3b548dbd7f73f87e3aa8c7` |


## Mounted file commits select detached space

An ordinary 128 KiB FUSE write and `fsync` selected a detached body on a
file-backed Linux singleton. A snapshot kept its exact slot occupied across
remount. After snapshot deletion, a new file write reused the slot at a new
birth. Both current files returned the expected bytes after remount.

In two more runs the owner stopped during snapshot deletion, immediately
before a canonical selector write. The interrupted commands did not report
success. Read-only import before the first copy recovered the snapshot and
its original bytes. A new writable owner used another slot. After the first
copy but before the second, import recovered the deletion and the next writer
reused the original slot. Both cases preserved the unrelated file.

Live Pool scrub and retained snapshot scrub detected a byte flip in the
selected body on disposable media. After the fixture restored that byte, both
scans passed. The live diagnostic still labels the damaged detached birth
`receipt-missing`, although it reports the checksum failure separately.

The implementation, commands and reproducer are on
`experiment/mounted-root-bound-allocation` in
`validation/performance/hosted-singleton/MOUNTED-ROOT-ALLOCATION-TRIAL.md`.
This covers process loss, not power loss. The following trial covers one
scoped reader lifetime. Bounded production bookkeeping, general scheduling,
and matched performance remain unqualified.

| Item | Revision or SHA-256 |
| --- | --- |
| Tested implementation | `dcb04ebc9f5ed289d72190c48ff10637d3a84844` |
| Reproducer and scrub results | `7f00f5f27bf58dfb5079f85956cde6a60de2de94` |
| Linux process-cut log | `153e8472d262913b12f7fe1cf17f2c4a3c4da3d8906e8b44be41f8226210225c` |


## Shared host reads keep released slots pinned

A host READ worker held one selected detached frame before transfer. Two
same-mount writes completed `fsync` while the read was held, using other
slots. A stale completion returned `EAGAIN`. In a second run the read
returned `EIO` at its deadline while the worker still held custody. The
writer preserved the old bytes in both cases. After the worker finished,
the next write reused the original offset at a new birth. Read-only import
returned the expected bytes from all three live files.

Two separate Pool owners used the same Linux READ service. With one worker,
Pool B's request waited for Pool A's held transfer. With two workers,
Pool B completed before A was released. Both payloads matched in full.

The implementation and reproducer are on `experiment/detached-shared-read`.
The tests cover aligned 128 KiB direct reads on disposable file-backed
singletons. The writes in that run used ordinary FUSE and the Pool publisher.
The following trials cover scoped shared WRITE and buffered READ paths.
A later matched run missed the OpenZFS target.

| Item | Revision or SHA-256 |
| --- | --- |
| Implementation | `6035fd0b4b2a07b2a85af7762c1bdf28af3aa418` |
| Cross-Pool reproducer | `41d252aa2bc44a8a50ebb82a0c02fb40119c5e49` |
| Linux held-read log | `990e4927475e97255acb382a9a56e9f7d0bbaa41243b03f0b7ee749ca79fb961` |
| Linux shared width log | `a7d7441dde703892676f55dd989d7793a8270565c94cde54e13516112cc529fc` |


## Shared host writes do not select the root

For one plain 128 KiB buffered write followed by `fsync`, the Pool reserved
a detached slot and sent the frame to the shared WRITE service. The owner
verified the written frame before the canonical selector made the file and
its allocation visible. While the worker was held, neither selector changed
and `fsync` did not reply. A read on an already-open handle to an unrelated
file returned exact bytes on the same mount.

In the success case, `fsync` acknowledged the selected file and read-only
import verified it. In the process-cut case, the worker wrote the frame
after the owner died. Neither selector changed, and read-only import saw
the old empty file. Both cases preserved the unrelated file.

Two separate Pool owners then used one shared WRITE service. At width one,
Pool B's `fsync` waited for Pool A. At width two, B synced before A was
released. Both Pools reopened with exact payload and guard bytes. The
experiment still parks other mutations in the same Pool while the worker
holds the slot. It does not qualify same-Pool write/write progress or power
loss.

| Item | Revision or SHA-256 |
| --- | --- |
| Implementation | `e817863706ebf0d841934d6cae69720922876953` |
| Cross-Pool reproducer | `a5c7d045a4265112a94932d434e1669c518a7e68` |
| Linux held-write log | `f674960234ae1fb89d49639f944be078e171a65a4bb7a468aa81801abe90ed7c` |
| Linux WRITE width log | `d02f8b70140973bf22fc7dccaa01ace1ee7841beffda75ad5878577ea56b0690` |


## A detached slot does not lock the append frontier

The Pool no longer takes the raw append reservation for a detached
transfer. The filesystem engine held the shared WRITE worker at slot
zero and synced an unrelated inode into slot one. Only the unrelated
inode entered the selected root. After terminal collection, the next
inode sync reused slot zero. Read-only reopen verified both files.

Linux FUSE regression runs checked the two shared-lane widths, owner loss,
`fsync` timeout, and refusal to import while the worker still held custody.
FUSE still parks mutations during the hosted sync. The engine test proves
storage isolation; it does not prove that a mounted sync can leave an
accepted dirty buffer out of the selected root. The current commit drains
all dirty buffers and clears shared tracking. The next slice must separate
those effects, not just unpark requests.

| Item | Revision or SHA-256 |
| --- | --- |
| Experiment and reproducer | `6a93aa25b3082f76bb05b0499a701c4e57becd8f` |
| Filesystem engine log | `34e26e03f33a05691364e7134644debe201e6415e49b7d521c8e1b54ac62db8c` |
| Mounted timeout and takeover log | `2931ebcf97dd31efc9eeaa9b968d756e56d9b7172ce367d400cfe720120c01fa` |
| Mounted READ/WRITE width log | `1c49ede5ed0d81d2cd9b5125236524fa1d8a5083cce122a277975cc45ae8fb82` |


## Two fresh writes share the same mounted Pool

Two ordinary FUSE writers targeted different, previously synced empty
files on one mount. Each wrote 128 KiB at offset zero. The Pool passed
both immutable frames to the existing shared WRITE service before making
either write visible. With one worker, B waited while A held the worker.
With two, B completed its write and `fsync`; A had not received a write
reply and still appeared empty.

A process cut after B synced left its selected root unchanged. A new
import refused until A's worker returned custody. Afterward, read-only
import recovered B's exact bytes and A's old empty file, even though A's
frame had reached the member. In the success case, both files reopened
with exact bytes after A's worker was released.

A held write also returned `EIO` at timeout and `EINTR` after an interrupt.
Both cases recovered A's old empty file and B's exact bytes. In a separate
mounted run, changing a byte in B's selected frame produced one unreadable
content chunk. A and the guard remained readable. Restoring the byte made
scrub and read-only reopen pass, without invoking repair. The same-inode
`chmod` and rename probes returned `EIO` while A was held, so neither
qualifies metadata progress or rejection of a stale frame after a rename.

The feature-gated path prepares a write before acknowledging it. It does
not isolate a write already admitted into the ordinary dirty buffer. This
trial does not measure throughput against OpenZFS.

| Item | Revision or SHA-256 |
| --- | --- |
| Experiment and reproducer | `8f19ae017d21dac7fc46ea6094db5e973d0bf2cd` |
| Linux mounted log | `4a63354c9600b409495820eb88185865fbdc36929cbf0a902a475c520b34cd70` |
| Timeout, interrupt and scrub reproducer | `eb55e38a0071d6971cf0f8d18632e11f33fbdc33` |
| Linux timeout and interrupt log | `f1eff2ef7b9e36834b0bacbefd703cab7cd6deeda7426aced01ab08c4940e57a` |
| Linux mounted scrub log | `65736bcb6f977849550dbf0c87661469de66e871e8812094f718ff800558a5eb` |


## Short fresh writes use the shared WRITE service

The detached ingress trial now accepts 4 KiB through one content chunk,
with a 128 KiB cap. It still requires a write at offset zero to an empty,
linked, plain file. The Pool owner retains placement, readback and root
selection. The Rocq model checks that an accepted encoded body fits one
arena slot.

With two workers, a second writer on the same mount wrote and synced
while the first transfer was held. This held at 4,096, 7,631, 65,536, and
131,072 bytes. After both writes synced, killing the owner preserved both
files and the guard. With one worker at 4 KiB, the second writer waited.
A 4,095-byte control used the ordinary path, as did a 4 KiB write on the
previous fixed-size build.

At 4 KiB, interrupting a held write left its file empty. A retry used the
same slot with a new birth and recovered the exact replacement after
owner loss. Killing the owner before the held transfer completed refused
takeover until the worker released custody. A separate cut after the
parent barrier and a damage injection before readback each recovered only
the second writer's synced bytes and the guard.

The fault tests do not qualify overwrites or multi-chunk requests. The
[matched short-write runs](#short-writes-missed-the-openzfs-target) did
not justify promoting the runtime to `master`.

| Item | Revision or SHA-256 |
| --- | --- |
| Runtime and size model | `1454f3b78a01ac85d37ccff7d2855334951b597c` |
| Mounted fixture and fault shim | `d45324d38ab1dc0a0215016420317a2cd381ae29` |
| Linux CLI | `9b95b3c96b1bb4811a7d1ffc7e71cc6316ebfc7de698488a03d23f26cb61e52a` |
| Mounted controls and faults | `6eb8896bf1ac6383e58162955680d1e55f5dbf467c976a31775304a133bd8797` |

## Short writes missed the OpenZFS target

The shared write path did not beat ordinary TideFS consistently. The
four modes used fresh, preallocated 128 MiB file-backed members on the
same disposable ext4 volume. Each run wrote 16 precreated empty files,
synced each file, and synced the directory before stopping the timer.
Each mode ran four times at each size and client count, with run order
rotated. All 64 runs verified exact bytes on read-only reopen.

The three TideFS modes used the same binary and 128 KiB chunks. The
OpenZFS control used 128 KiB records, BLAKE3, standard sync, and device
cache flushes. Both systems ran without compression, deduplication, or
atime updates. The VM ran Linux `7.0.0-44-generic` and the OpenZFS
`2.4.1-1ubuntu5.1` kernel module. This comparison covers buffered fresh
file writes with explicit sync on file-backed members, not raw devices.

| File size | Clients | Ordinary TideFS | Detached, no worker | Detached, shared workers | OpenZFS |
| --- | ---: | ---: | ---: | ---: | ---: |
| 4 KiB | 1 | 0.547 | 0.412 | 0.468 | 2.339 |
| 4 KiB | 2 | 0.632 | 0.495 | 0.636 | 3.773 |
| 64 KiB | 1 | 7.738 | 6.095 | 6.597 | 28.161 |
| 64 KiB | 2 | 11.383 | 8.963 | 10.506 | 46.612 |

Values are median MiB/s. The four paired 4 KiB runs at two clients
ranged from 0.73× to 1.13× ordinary TideFS; one hosted run recorded
10.5% guest CPU steal. At 64 KiB, ordinary TideFS beat the shared path
in every pair. OpenZFS led in every pair at both sizes.

Six separate traced runs at two clients confirmed that the shared
workers transferred all 16 frames at each size. The owner still
issued 48 successful member `fdatasync` calls, versus 64 for detached
placement without workers and 40 for ordinary TideFS. All three modes
issued 16 selector writes. The counts do not measure where each run
spent its time. They show that sharing the transfer does not remove
ordered publication or bring its barrier count below the ordinary
path. Prioritize that boundary before increasing worker width.

Run `detached_compare.py` with `--write-only --preallocate --bytes 4096`
or `--bytes 65536`. Use `--trace` on separate TideFS runs to check
member operations, not for OpenZFS timing.

| Item | Revision or SHA-256 |
| --- | --- |
| Benchmark fixture | `aa516e9027b61f2cbb53f135822970787dd11c8c` |
| Worker binary | `62cc4c314f13de201aed27dc91ef4e95b5f85fd1a2eae85794dc3d364e32212c` |
| 64 matched runs | `be038a0253535efbe2077a30a29406b93723052845e5345bc2d19eceb5c51794` |
| Six diagnostic runs | `50cd2faf06f66e80f38afb025d137a3fc0b443caf4cb48b1b03ba212cb79a547` |

## Buffered misses use the shared READ service

Ordinary `pread` on a read-only file handle reached the detached READ
worker on a cache miss. An unrelated inode on the same mount completed
its write and `fsync` while the read worker was held. On release the read
returned the original bytes, and read-only import verified both files.
Two independent Pool owners shared the service: B waited at width one and
returned exact bytes before A's release at width two.

The trial covers a clean whole 128 KiB file on a `noatime` mount without
writeback caching. It does not qualify buffered same-inode overwrite or
timeout behavior. The direct-I/O stale and timeout controls still passed.

| Item | Revision or SHA-256 |
| --- | --- |
| Experiment and reproducer | `20a41e8617947516d6eb378c8c5ea2a2d1d87ed4` |
| Linux same-mount log | `3796a05d3199b6a98fc74310b48764b3a215eace5f665ef4904dd97d3053e18a` |
| Linux shared width log | `6813fa0ee0e8f12e5b06d4d52f42c194736e2292773bd18f058e63c12cb6c800` |
| Linux direct-read regression log | `58df04452e688ed76d63df013d0be36c2f7078aa5bdec5add9c73eb0c394b147` |


## The hosted path missed the OpenZFS target

Four alternating rounds on one disposable Linux VM compared ordinary TideFS,
inline detached TideFS, hosted detached TideFS, and OpenZFS. Each run synced
16 fresh 128 KiB file writes and read every file twice after reimport. A
separate read-only import verified all files. All 32 measured runs returned
the same payload digest.

| Two-client median | Ordinary TideFS | Inline detached | Hosted detached | OpenZFS |
| --- | ---: | ---: | ---: | ---: |
| Durable writes, MiB/s | 15.78 | 13.58 | 13.97 | 55.19 |
| Durable writes, p95 ms | 17.515 | 21.912 | 19.238 | 11.779 |
| First buffered reads, MiB/s | 125.30 | 134.28 | 88.40 | 428.22 |
| First buffered reads, p95 ms | 2.796 | 2.448 | 3.537 | 0.948 |

Both one- and two-client hosted runs fell short. The small write gain over
inline detached falls within run variation. First reads were measured after
reimport, not after a backing-cache flush. Keep the candidate off `master`.
The member trace below counts barriers and routing separately from timing.
This small batch does not replace xfstests, extraction, pressure recovery,
or power-loss tests.

| Item | Revision or SHA-256 |
| --- | --- |
| Experiment report and reproducer | `7a437628e3ad7775230c91f63d9bff6cad41b188` |
| Linux measured output | `4b26f22fca66c94bf966f688547c670d39169d0f96d92c7d214004ca9b1c260a` |


## Hosted transfer kept the owner barriers

Across three diagnostic repeats at two clients, the WRITE service transferred
all 16 detached bodies. The Pool owner called member `fdatasync` 64 times,
identical to inline detached and higher than ordinary TideFS's 40 calls.
All three arms issued 16 selector writes. At one client, the corresponding
barrier counts were 96, 96, and 64, with 32 selector writes per arm.

The READ service transferred all 16 bodies per pass at one client and eight
at two clients. That revision admitted one hosted read at a time; requests
arriving while that slot was held could use the existing fallback. The trace
counts transfers but does not assign a cause to each request that missed the
service.

| Item | Revision or SHA-256 |
| --- | --- |
| Trace reproducer and counts | `c21a16f8d0c6e68120f2ea5595f2bf3500468983` |
| 18 diagnostic rows | `ffa784862e0e317da7732e084bf9d5eac58fdf65f8e24355148d392fd160bd16` |


## Two read completions on one mount

The second completion slot admits another read to the same host service.
In the mounted hold test, both buffered reads targeted the same member. With
one worker B waited for A; with two, B returned exact bytes before A was
released. The direct stale and timeout cases and the cross-Pool width controls
also passed. The custody model checks that a timed-out read retains its pin
when its peer finishes.

At two clients the shared READ worker transferred all 16 bodies on both read
passes in each diagnostic repeat. The owner still issued 64 member barriers
for hosted writes. In the untraced matched rerun, hosted first reads reached
118.67 MiB/s at 2.620 ms p95, versus 136.32 MiB/s at 2.443 ms on ordinary
TideFS and 446.23 MiB/s at 0.806 ms on OpenZFS. All 32 measured runs passed
exact readback. The one- and two-slot revisions ran in separate batches, so
this establishes routing, not a paired speedup over the one-slot revision.
The candidate stays off `master`.

| Item | Revision or SHA-256 |
| --- | --- |
| Two-slot experiment and report | `eb6351aac9e560b3e89ca9c8d91ebeacf21428d8` |
| Same-mount width log | `72f15caa57a0db78d10f1c9a34048242bf2b74ce86f7b173039cd4a5b57a5a2c` |
| 32 untraced rows | `45216b997b707b164fe0bfefce25abec9ab6e3b630209beddc097b29a1cc30a2` |
| 18 diagnostic rows | `5653bda71e5b70d46c61d5ca26618f3bf561f152eb89e2db23593e259871a02c` |


## One barrier for the body and parent

The Pool keeps the exact detached slot reserved after worker completion.
The immutable parent's existing member barrier covers both writes. The owner
checks both records after that barrier, before selecting either root copy.
Reusing an existing parent receipt cannot substitute for a new barrier.

A process cut after the barrier and a separate fault that damaged the body
before readback both left the selector copies at B's previously synced root.
Read-only import returned B's exact bytes and A's empty predecessor. These
are process and damage tests, not a physical power-loss test.

In each two-client diagnostic repeat, the owner issued 48 member `fdatasync`
calls instead of 64 for 16 hosted writes. The 16 selector writes stayed the
same. In the untraced matched runs, hosted writes reached 16.91 MiB/s at
15.968 ms p95, versus 18.07 MiB/s at 15.832 ms for ordinary TideFS and 52.51
MiB/s at 11.377 ms for OpenZFS. All 32 measured runs passed exact readback.
The two TideFS revisions ran in separate batches, so the count reduction
is established but a paired speedup is not. Keep the candidate off `master`.

| Item | Revision or SHA-256 |
| --- | --- |
| Experiment report and reproducer | `b0ac0ee225c983da85fd518ec4e6691a78bb9c4f` |
| Mounted barrier faults | `bf11a4c45495ba14fa5030a2001cd5c38c70d2e40828d09b464e4f6611952c56` |
| 18 diagnostic rows | `d0b65b389a395763bb84810edb988874955b201c0bcd6212d2079c056470f31e` |
| 32 untraced rows | `34644cf5088e8c6356081e5f069e749b910ffa23a325197226290f98a1a5c7ed` |

## Reuse the shared WRITE worker's empty pipe

The detached WRITE worker transfers the sealed body to the member. This
trial keeps one empty pipe per worker after each complete transfer. A
short or failed transfer drops both ends before the worker replies. The
worker still closes the request's member and import descriptors before
replying. The Pool keeps the barrier, stable readback, and root decision.

A one-worker Linux fault test used a file-size limit to let only the
first byte of the second transfer reach its member. Both providers
returned `EIO`; neither kept the partially drained pipe. The next two
requests to another member wrote their exact bytes. The parent retained
no idle pipe. The trial retained one after success and reused that same
pipe for the next successful request. Rocq checked the abstract rule
that a short transfer cannot return a pipe to the idle state. This is a
worker isolation test, not a mounted fault or an owner-loss test.

The mounted comparison used the same owner executable across the two
provider roles and the ordinary TideFS control. Each run wrote 16 files,
synced and closed each file, then synced the directory. All 24 timed runs
reopened read-only and checked exact bytes. Each cell below is the median
of three interleaved runs on the same disposable ext4 backing. Each cell
reports throughput in MiB/s and application file p95 in milliseconds.

| Workload | Fresh pipe | Reused pipe | Ordinary TideFS | OpenZFS |
| --- | ---: | ---: | ---: | ---: |
| 4 KiB, 1 client | 0.068 / 198.54 | 0.085 / 110.04 | 0.071 / 172.28 | 0.131 / 177.21 |
| 64 KiB, 2 clients | 1.325 / 177.86 | 0.842 / 374.18 | 1.335 / 238.70 | 3.743 / 14.87 |

Guest CPU steal ranged from 21.1% to 37.8%. Keep the trial off `master`:
the one-client change was inconsistent and the two-client median was
worse. The pipe identity test establishes reuse, but the timing rows do
not count mounted transfers or syscalls. This change saves no publication
barrier and does not qualify the detached allocator for general writes.

Run `validation/host-write-pipe/pipe-fault.py PROVIDER SCRATCH fresh|reuse`
in a private mount namespace on disposable Linux. For the timing, use the
existing `detached_compare.py` with `--write-only --preallocate --files 16`,
changing only the provider executable between hosted roles.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Unchanged provider and owner source baseline | `aa516e9027b61f2cbb53f135822970787dd11c8c` |
| Trial and model | `9b21c63fab359144917048a8e60948aa4eb30097` |
| Worker failure fixture | `b06d987a9503952051b6ad4e3e8751da1591b937` |
| Mounted timing | `038456b137396e7306c6d26c914a7fa592d3925816e04c32647c3f27ccf88894` |
| Worker failure and pipe identity | `1f8b81682cf713e22d9c20100a97bf8ec5389a4f52fdbbac8b9b445f27455b4c` |
| Binary and timing fixture manifest | `34e3e4b55b245d3e57039d003bf24b17dc18403e143c0da0e33b96d5c1f12ba9` |
| Rocq compile and kernel check | `ad225ffc8dacec4017548954b22a909971eb2eb5d61e6e2ecd597a9c0adb1011` |
| Guest software | Linux `7.0.0-44-generic`; OpenZFS userspace `2.2.2-0ubuntu9.5`, module `2.4.1-1ubuntu5.1` |
