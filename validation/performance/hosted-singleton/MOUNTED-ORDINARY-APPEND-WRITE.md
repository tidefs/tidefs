# Shared provider write of an ordinary singleton append prefix

Two disposable 128 MiB Linux FUSE singletons, each in its own Pool
process, used the same host provider. A diagnostic marker qualified one
ordinary buffered 64 KiB write to an empty file. Existing durable receipt
credit and a clean raw window were required. The member used its ordinary
append frontier, not a detached slot.

The write worker installed a 66,393-byte prefix: the plain Data frame,
the ordinary receipt at the next physical birth, and a zero replay tail.
It ran `fdatasync` and exact readback. The Pool kept its live frontier and
indexes unchanged until it collected the original successful result.
Only the owner installed the records and continued with normal filesystem
publication. The worker did not select the canonical root.

| Linux test | Result |
| --- | --- |
| A held before provider `fdatasync`, two write workers | B wrote, synced, exported and reopened exact while A remained pending. Both disjoint guard reads completed. A's mounted file still had size zero. |
| A held, one write worker | B reached FUSE but its member saw no provider write until release. Both writes then synced and reopened exact. |
| A held, another write on A's Pool | The already open writer received `EAGAIN`; its file remained empty and the member digest was unchanged. |
| Kill A's owner before provider `fdatasync` | Takeover refused without altering the member while the provider held the import record. After stopping the provider, A reopened its exact empty predecessor and guard. |

An early build let idle reclaim treat a temporary append reservation as a
recovery error. The tested build leaves idle reclaim pending instead and
allows a clean file close without crossing the reserved frontier. This baseline does not queue a successor. This test does not qualify
same-Pool write scaling, prepared-batch reuse, or matched OpenZFS
throughput. The follow-up below covers specific failure and publication cuts. No product runtime or
format changed.

| Item | Revision or SHA-256 |
| --- | --- |
| Private runtime | `52b421b6a3d95e02a67c9644fea004ac16b733a2` |
| Private fixture | `2d2ef1ad93706b2fb3ff9bfa6d8650e9551b3db5` |
| Linux `tidefsctl` | `71534f2cca1d13d81977ad836637eaf80394bf434830d1e804640ad745a330e7` |
| Linux provider | `2c9473fb88f4befd9f1ded3b37d4bf3b9fd857580d9fb5eb171d4fb0fd352799` |
| Retained log manifest | `9f0b7699348e9f8fe78c889a8093a1c878545b5440e1285238e38641f7e46746` |

## Readback and publication cuts

Four disposable Linux FUSE members ran the same private binaries. A provider
probe captured both canonical receipt selector copies immediately before the
ordinary 66,393-byte prefix write. Every case used a fresh image. Each read-only
reopen left the stopped image unchanged and returned the exact guard and warm
file alongside the expected target file.

| Cut | Observed selection and recovery |
| --- | --- |
| After `fdatasync` and successful exact readback, before the provider returned its result | The mounted file was still empty and no WRITE replied. Both selector copies stayed at receipt birth 112. Killing the owner and reopening while the provider was still alive and held at the result send recovered the empty file. By then the provider had released member custody. |
| After the buffered WRITE reply, before fsync or close | The live file had the full length. Killing the owner left both selectors at 112 and recovered the empty file. The WRITE reply was not a durability acknowledgment. |
| Provider readback mismatch | A single byte of the provider's observed data was flipped after the actual member read, without changing media. The WRITE and a later competing WRITE returned `EIO`. The test mount withheld label export on teardown; the image and both selectors at 112 were unchanged. Cold reopen recovered the empty file. |
| Successful WRITE and fsync | The selectors advanced from 112 to 140 by the live observation. Cold reopen recovered all 65,536 bytes, exactly. |

These are process cuts and a forced readback mismatch, not simulated power
loss or media corruption. They do not cover every root selector write or a
native writable recovery after the mismatch. No runtime was promoted.

| Item | Revision or SHA-256 |
| --- | --- |
| Private cut fixture | `e38c82ba002871e79430e1cbef5cad1a90a98633` |
| Retained cut log manifest | `abea1bda5e2a26a9543a638c858b835631100fc27afac7414faaae66609b6e28` |

## One same-Pool successor

One marker-qualified 64 KiB FUSE WRITE can now wait in a private adapter
slot while a predecessor owns the raw append position. The waiter retains
its reply, bytes, original handle and inode versions. It holds no member
range, receipt generation, or owner lock. After the predecessor succeeds,
the adapter rechecks the waiter before it asks the Pool to reserve again.
The two physical appends still run in order.

| Disposable Linux case | Observation |
| --- | --- |
| Predecessor held at its provider result | The second WRITE reached the queue, a guard read completed, and the member digest was unchanged. A third already-open writer received `EAGAIN`. |
| Release the exact predecessor result | The shared worker wrote the successor at byte 404,288, exactly where the first prefix's zero tail began. Both original syscalls returned 65,536 without application retry. After both fsyncs and owner loss, cold reopen returned both payloads byte for byte; the third file stayed empty. |
| Provider observation mismatch | Both requests received `EIO`. The worker saw no successor submission. Label export was withheld and cold reopen preserved the two empty files. |
| Interrupt the waiter before release | The original syscall returned `EINTR` while the first write was still held. The successor never reached the provider; after the first fsync, cold reopen returned just the first payload. |

The four earlier publication cuts also passed with this runtime. The Rocq
model checks that a full slot preserves its waiter and that a live request
can reserve only at an idle frontier; cancelled requests and fenced
frontiers cannot reserve. It does not model Linux dispatch or persistence.
No runtime was promoted. The trial does not qualify generic request shapes,
multiple waiting writes, or parallel member appends. The comparison
below measures what happens when the same narrow route accepts unmarked
application bytes.

| Item | Revision or SHA-256 |
| --- | --- |
| Private runtime | `0fcbe821394327511f85efe944102fdd9cababaf` |
| Private fixture | `875fb9b226cede43124d71894122041850a3c9e3` |
| Linux `tidefsctl` | `d41442518021aaee962fe7418b742e45498062064e0327d4ca90f62dc54d8078` |
| Linux provider | `2c9473fb88f4befd9f1ded3b37d4bf3b9fd857580d9fb5eb171d4fb0fd352799` |
| Retained log manifest | `fa8d5b41d32c0ac9824ad4ee5965662ffc4a1717ab711fe59fa0ad41cd31876f` |

## Unmarked write comparison

Removing the payload marker did not make the private provider the normal
write path. In separate traced runs, one of 16 FUSE WRITEs reached the
provider as an exact 66,393-byte prefix with one client. None did with
four clients. The native control had no provider member writes. The
four-client provider-enabled run still issued 118 member sync calls
from the owner during the timed file operations, compared with 131 in
the native control. These counts describe the traced runs only.

The untraced comparison used one fresh 512 MiB preallocated ext4-backed
member per run on Linux 6.8.0-147. Both TideFS arms ran the same executable.
Each arm wrote 16 precreated empty files with identical unmarked 64 KiB
payloads. The timer covered `open`, `write`, full file `fsync`, `close`,
and a final directory `fsync`. OpenZFS 2.2.2 used 64 KiB records,
`sync=standard`, BLAKE3, no compression, no dedup, no atime, and enabled
cache flushes. All 18 runs checked 1 MiB byte for byte twice after clean
export and read-only reimport. The warm-up file also matched.

| Clients | Mode | Median MiB/s | Median file p95 | Exact runs |
| ---: | --- | ---: | ---: | ---: |
| 1 | Provider enabled | 0.176 | 1,044 ms | 3/3 |
| 1 | Native TideFS | 0.232 | 491 ms | 3/3 |
| 1 | OpenZFS | 1.024 | 313 ms | 3/3 |
| 4 | Provider enabled | 0.461 | 840 ms | 3/3 |
| 4 | Native TideFS | 0.409 | 1,194 ms | 3/3 |
| 4 | OpenZFS | 13.299 | 24 ms | 3/3 |

The four-client medians do not establish a provider speedup: the traced
comparison saw no four-client provider writes, and median guest CPU steal
varied from 35% to 38% across the six groups. The prototype still uses the
clean dependency-barrier check to admit a body prefix, which requires an
empty Store commit group and a closed Store intent log. That comparison did not
count refusals by reason; the follow-up below does. Reducing the provider's
handoff copies cannot
address writes that never reach it. This is a timing miss, not a product
activation or an OpenZFS parity claim.

| Item | Revision or SHA-256 |
| --- | --- |
| Private runtime | `cf7f38ba90820071271da569ece296d3f44c66fa` |
| Private comparison | `ca6ebf2a387aa7b4b1a01fbb3c496833392075b6` |
| Linux `tidefsctl` | `81347f939d72bfa0560d690d4ba08f7d6ca70b835cdd144c3e19229ec289acc2` |
| Linux provider | `2c9473fb88f4befd9f1ded3b37d4bf3b9fd857580d9fb5eb171d4fb0fd352799` |
| Retained log and trace manifest | `f20393b913e16916dff238c29f044039b6d6927f72928c50587d952fa0b4d0a7` |

## Body admission with an open Store transaction

The old rule refused all 48 unmarked writes in the initial census (one
single-client and two four-client runs). All had already passed the raw
prefix checks. The first refusal was an open Store intent transaction and a
nonempty Store commit group. Two controls using the candidate binary with
the rule disabled reproduced that refusal on all 32 writes.

The private body-only rule keeps the original raw prefix checks and exact
reservation. It does not require the Store transaction to be closed. The
worker verifies the ordinary body and receipt but cannot certify, close,
or clear the Store transaction. The owner still runs the original file
`fsync` and root selection path. The Rocq model distinguishes the two
outcomes; it does not model Linux dispatch or persistence.

- **Single client:** both runs routed all 16 unmarked writes to the shared
  worker while the Store transaction was open. Both reopened exact. The
  traced runs were 0.239 and 0.301 MiB/s, not a performance bracket.
- **Recovery:** the fixture required an open Store transaction at admission.
  Owner loss before provider success or after buffered WRITE, and a forced
  provider readback mismatch, all reopened the exact predecessor at receipt
  birth 125. The successful `fsync` control selected 160 and reopened the
  exact successor. The read-only reopen left the stopped image unchanged
  in all four cases.
- **Four clients:** both attempts admitted provider work but failed on file
  `fsync` with `EIO`; there is no comparable durability timing. The current
  path invokes the ordinary FLUSH before the final file barrier. That
  FLUSH maps temporary frontier refusal to `EIO`. The logs show the failure
  while hosted reservations and a waiting write were active, but do not
  identify which internal call returned the first error.

This change is not a product candidate. The follow-up below tests a
waiting file `fsync` with the same body-only admission; it does not change
FLUSH into a durability operation.

| Item | Revision or SHA-256 |
| --- | --- |
| Private census-only runtime | `2c09cc6dcc843a9cf236df17723a510682df82b0` |
| Private body-only runtime | `aae391feaa968b7b69a807643f99dcae6c7ce814` |
| Private cut fixture | `18f5e5033020ef9b73ced2f7b982a03b3524e903` |
| Linux candidate `tidefsctl` | `91dea04af5547e1aad99307ca4b09a9d9d8b537a6127dac660e967aa72e676ff` |
| Linux candidate provider | `1141d4751b4437978ecf2695cb087afab9282e01dd9f54304e0dc711e2765f9e` |
| Retained log and trace manifest | `2f210125eba284ec8f57f9aebd48d5bd7fd72738c81b1943f3d8547f4e6b9684` |

## File fsync behind the append

The private FUSE adapter keeps the original file `fsync` request in the
same bounded queue as a waiting append: up to four file syncs and one
write. The queue retains the handle, request context, and sync flags, not
an owner lock or a member reservation. After the active append installs,
the adapter rechecks the handle and runs the normal file sync before
submitting any later queued write. No worker selects a root. The Rocq
model checks dequeue order and that a held or fenced frontier does not
resume file sync; it does not model kernel dispatch or persistence.

| Disposable Linux case | Observation |
| --- | --- |
| Hold a provider result, issue `fsync` on a dirty file, then issue a later write | The read of a disjoint guard completed. Both selector copies stayed unchanged while the requests waited. At the later provider write, both copies already showed the new selection. The original `fsync` succeeded without retry. After the remaining file syncs and owner loss, the three files reopened byte for byte. |
| Force a provider readback mismatch | The active write, waiting `fsync`, and later write returned `EIO`. The worker saw no successor submission. Label export was withheld; cold reopen returned the exact predecessor. |
| Interrupt the waiting `fsync` | It returned `EINTR` while the first write was still held. The later provider write still saw the old selector copies. Explicit subsequent syncs and cold reopen recovered the exact bytes. |

The unchanged unmarked comparison still failed with four clients: three
writable `open` calls returned `EAGAIN` in the same run. One client routed
16/16 writes and reopened exactly at 0.186 MiB/s in a traced run; that is
not a performance bracket. The follow-up below tests writable handle
registration against that reservation. This test does not qualify generic
concurrent writes or OpenZFS parity.

| Item | Revision or SHA-256 |
| --- | --- |
| Private runtime | `998ce662ca434c5eb3b6291affd86592e156f488` |
| Private fixture | `5d87fa5391261218576c068823e00e19d6bf6724` |
| Linux `tidefsctl` | `4ec3509e58f7141cccc2acb822d0c5e7332d1d34de6c1a6bb867398db02d4520` |
| Linux provider | `1141d4751b4437978ecf2695cb087afab9282e01dd9f54304e0dc711e2765f9e` |
| Retained log and trace manifest | `367a47683a33102d3064d9d560fc1c9542c27722a38a91c6399e72869083eee7` |

## Writable open while an append is held

The private VFS path now checks live owner authority before registering
an existing nontruncating writable handle. That registration does not
reserve member space or change the namespace. `O_TRUNC` and the later
WRITE still require mutation admission. The Rocq model distinguishes
registration from truncation while a reservation is held and refuses
both when the owner is fenced.

The disposable Linux test issued a fresh `O_RDWR` on a guard file while
the provider was held and read the guard exactly through that handle.
`O_RDWR | O_TRUNC` returned `EAGAIN`; neither operation changed the member
image. After a readback mismatch, a fresh `O_RDWR` returned `EIO`. The
file-sync ordering, cancellation, and exact cold-recovery checks also
passed on this build.

Both unchanged four-client runs still failed. Matching FUSE request IDs
to replies found no failed OPEN in either trace, but found two 64 KiB
WRITE requests refused with `EAGAIN` in the first run and one in the
second. The timeline put those refusals after a write had already taken
the one waiting-write slot. A single-client trace routed 16/16 writes and
reopened exactly. This is not a throughput comparison. The follow-up
below tests a deeper bounded queue without application retries or sync
overtaking. No runtime was promoted.

| Item | Revision or SHA-256 |
| --- | --- |
| Private runtime | `5813aaa89eae64fb84a1ea650d214cb880197a32` |
| Private fixture | `a18fd14d8c37fdbfda4c54e308f13fd54afb94f0` |
| Linux `tidefsctl` | `caad6e63172057fabee28b192de672c1039654f889a1ae3088a85e04ec1bc5a5` |
| Linux provider | `1141d4751b4437978ecf2695cb087afab9282e01dd9f54304e0dc711e2765f9e` |
| Retained log and trace manifest | `351bcdbc24d49653579334081a5aba7d2eb481be3e1704329d7ed8f5120d80ae` |

## Three waiting writes

The private adapter admits up to three distinct waiting writes and at most
192 KiB of waiting data, alongside the existing four file-sync slots. It
keeps one FIFO and one active ordinary append per member. Waiters hold no
member space, and the owner revalidates each handle and inode before
reservation. The Rocq model checks the count bound and excludes a second
waiter for the active inode.

The mounted saturation test held one provider write, parked an existing
dirty-file `fsync`, and filled all three write slots. A fourth waiter
received `EAGAIN` without touching the image. After release, the next
provider write observed both new selector copies, and subsequent writes
reached consecutive append positions in order. A cancelled middle waiter
received `EINTR` and never reached the provider. A forced provider readback
mismatch sent `EIO` to the active write, all three waiters, and the waiting
sync; export was withheld and no successor was submitted. All three
cases reopened with the expected exact bytes.

Both separate four-client traces of the unchanged unmarked workload routed
16/16 writes to the shared provider. Twelve and thirteen writes waited,
respectively; the same number of file syncs waited in each run. Both
reopened exactly. The traces counted 60 and 89 owner member sync calls
and 16 provider `fdatasync` calls each during the timed file operations.

The untraced comparison repeated the single-member 512 MiB Linux setup
and the same 16-by-64 KiB workload, including full file and directory
`fsync`. All 18 runs checked 1 MiB twice after export and read-only reimport.
The two TideFS arms ran the same executable.

| Clients | Mode | Median MiB/s | Median file p95 | Exact runs |
| ---: | --- | ---: | ---: | ---: |
| 1 | Hosted append | 0.212 | 665 ms | 3/3 |
| 1 | Native TideFS | 0.268 | 421 ms | 3/3 |
| 1 | OpenZFS | 1.790 | 147 ms | 3/3 |
| 4 | Hosted append | 0.651 | 895 ms | 3/3 |
| 4 | Native TideFS | 0.438 | 760 ms | 3/3 |
| 4 | OpenZFS | 13.284 | 25 ms | 3/3 |

The four-client hosted median was 1.49 times native throughput, but its
file p95 was higher. The single-client hosted arm was slower than native,
and OpenZFS was about 20 times faster than hosted TideFS with four clients.
Median guest CPU steal ranged from 30% to 38% across the groups. This small
workload does not establish a general speedup or OpenZFS parity. It does
show ordinary requests reaching the provider under the matched workload.
The [follow-up stack and FUSE trace](HOSTED-APPEND-OWNER-SYNC.md) separates
owner work from stable placement through acknowledgement. No runtime
was promoted.

| Item | Revision or SHA-256 |
| --- | --- |
| Private runtime and timing fixture | `98a66e826cac627f68093946546b5555eb838f68` |
| Private saturation and failure fixture | `6d91a0f7127a94fcd035479286e26e71cc48f253` |
| Linux `tidefsctl` | `26cf64a5d125228eedca263e8657e9d3bed9dc9e217ef6450500734c94af4701` |
| Linux provider | `1141d4751b4437978ecf2695cb087afab9282e01dd9f54304e0dc711e2765f9e` |
| Retained log and trace manifest | `e7484c842042a1b2debf6b6fcaf815bfb08118630effb6e242b9d436df7f7434` |
