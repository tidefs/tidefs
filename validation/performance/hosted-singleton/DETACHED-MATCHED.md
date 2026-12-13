# Detached singleton: first matched buffered workload

**Keep the runtime on the experiment branch.** The shared services let
independent operations progress in held-worker tests. They did not bring
this workload to OpenZFS parity. At two clients, hosted writes reached
13.97 MiB/s versus 55.19 MiB/s for OpenZFS; first reads reached 88.40 versus
428.22 MiB/s. The hosted arm also trailed the ordinary TideFS path in both
measurements. The small gain over synchronous detached writes does not
establish a speedup: run-to-run variation exceeds 5%.

## Workload

On the same disposable Linux VM, each run created a fresh 128 MiB sparse
regular-file member on the same backing filesystem. Each timed write pass
opened 16 existing empty files, wrote one distinct 128 KiB payload to each,
called `fsync`, and closed it. Throughput includes a final directory sync.
After export and writable reimport, the runner timed two buffered read
passes, including exact byte and EOF checks. A final read-only import
verified every file again outside the timed interval. All 32 measured runs
returned the same payload digest.

The TideFS arms used the same binary. `native` left the detached trial off;
`detached` used inline detached bodies; `hosted` enabled both shared
services at the client count and routed qualified writes at ingress. These
runs checked detached placement on disk; they did not count worker routing
or backing barriers in the timed interval. `first read` means the first
application read after reimport; it does not mean cold backing-device
cache. OpenZFS used a single file vdev, `ashift=12`, `recordsize=128K`,
`checksum=blake3`, `sync=standard`, and atime, compression, and dedup off.
Device cache flushes were enabled. Neither arm simulated loss of power.

| Clients | Arm | Write MiB/s / p95 ms | First read MiB/s / p95 ms | Repeat read MiB/s / p95 ms |
| ---: | --- | ---: | ---: | ---: |
| 1 | Ordinary TideFS | 12.74 / 10.859 | 119.75 / 1.633 | 126.05 / 1.051 |
| 1 | Inline detached | 9.35 / 15.832 | 107.90 / 1.635 | 115.52 / 1.455 |
| 1 | Hosted detached | 9.82 / 14.851 | 86.36 / 2.031 | 78.51 / 1.737 |
| 1 | OpenZFS | 37.45 / 10.623 | 301.27 / 0.702 | 1381.03 / 0.106 |
| 2 | Ordinary TideFS | 15.78 / 17.515 | 125.30 / 2.796 | 150.74 / 1.711 |
| 2 | Inline detached | 13.58 / 21.912 | 134.28 / 2.448 | 124.84 / 2.431 |
| 2 | Hosted detached | 13.97 / 19.238 | 88.40 / 3.537 | 95.28 / 2.743 |
| 2 | OpenZFS | 55.19 / 11.779 | 428.22 / 0.948 | 872.32 / 0.387 |

Each cell shows the median throughput and the median per-run p95. Write
latency includes open and close; the directory sync contributes only to
throughput. At two clients, hosted p95 was 10.35 ms for `write` and 11.36 ms
for `fsync` when each stage was measured separately. Inline detached had
2.28 ms and 20.01 ms. These are separate percentiles, not additive. Moving
the transfer earlier did not remove the cost of the full operation. Count
selector and member barriers in a separate run before choosing the next
runtime change. This workload does not qualify 4/8 clients, extraction,
pressure recovery, physical power loss, or xfstests performance.

## Reproduce

Run `detached_compare.py CLI WRITE_WORKER READ_WORKER SCRATCH ARM CLIENTS`
as root on a disposable Linux VM with no imported pools or FUSE mounts.
Give each invocation a private mount namespace and a fresh tmpfs at
`/run/tidefs`. Use the uninstrumented worker binaries. The default batch is
16 files. Repeat both client counts for the following arm orders:

1. `native detached hosted zfs`
2. `detached zfs native hosted`
3. `hosted native zfs detached`
4. `zfs hosted detached native`

Reverse the order of the client counts on alternate rounds. The existing
[held-worker runner](MOUNTED-ROOT-ALLOCATION-TRIAL.md) proves actual worker
custody independently of timing.

| Item | Revision or SHA-256 |
| --- | --- |
| TideFS runtime | `b0dd0ac0fdd57649c9ea6b642a2fd458b202ab9d` |
| CLI | `7a2e06a3e36e31d0ae95e9be0196130b368d436378b47e6d7a7e979b015385e6` |
| WRITE worker | `ddf19d79fa03626eed928f7ac1e6838b3e7449c79f67d595f79c0e81287c10fb` |
| READ worker | `65aaaa8534c6f70257441329e17cceb38d3ea35b2dd7d85adc2a68f1c94b5163` |
| Runner | `65b73ffb25210f5a9f579af46a913c9ee6758aee539b6647a31bba48b75dd698` |
| Runtime environment | Linux `7.0.0-44-generic`, 9 vCPUs, ZFS userspace `2.2.2-0ubuntu9.5`, ZFS module `2.4.1-1ubuntu5.1` |
| Exact payload | `bdb1f46e87683eb830dc416d872799fd7de95339203bc3738ee9765327f3b9bd` |
| Measured output | `4b26f22fca66c94bf966f688547c670d39169d0f96d92c7d214004ca9b1c260a` |

## Individual runs

Each value is MiB/s followed by p95 milliseconds, in round order.

| Clients | Arm | Write | First read | Repeat read |
| ---: | --- | --- | --- | --- |
| 1 | native | 13.74 / 9.691; 13.32 / 10.509; 11.06 / 12.676; 12.15 / 11.209 | 135.41 / 1.396; 128.09 / 1.534; 79.42 / 2.422; 111.41 / 1.733 | 136.81 / 0.970; 138.35 / 0.997; 95.79 / 1.526; 115.28 / 1.105 |
| 1 | detached | 10.66 / 13.026; 10.76 / 13.892; 8.04 / 17.773; 7.84 / 18.811 | 124.46 / 1.526; 108.07 / 1.576; 107.74 / 1.694; 80.26 / 2.174 | 120.36 / 1.918; 126.13 / 1.074; 110.68 / 1.198; 102.37 / 1.712 |
| 1 | hosted | 10.83 / 13.649; 10.39 / 13.852; 8.68 / 16.331; 9.26 / 15.850 | 94.90 / 1.904; 90.70 / 1.920; 82.01 / 2.142; 63.52 / 2.782 | 100.56 / 1.369; 87.21 / 1.497; 68.19 / 1.978; 69.81 / 2.148 |
| 1 | zfs | 41.74 / 9.741; 40.46 / 10.222; 34.44 / 11.024; 32.66 / 11.375 | 318.41 / 0.640; 316.18 / 0.650; 254.83 / 0.753; 286.36 / 0.758 | 1547.16 / 0.094; 1478.27 / 0.096; 1283.79 / 0.116; 929.84 / 0.163 |
| 2 | native | 19.23 / 13.581; 14.16 / 22.426; 13.99 / 20.034; 17.40 / 14.997 | 158.94 / 2.143; 105.09 / 3.438; 145.33 / 2.336; 105.27 / 3.256 | 171.67 / 1.512; 146.89 / 1.726; 154.59 / 1.697; 109.50 / 2.319 |
| 2 | detached | 12.17 / 28.038; 14.08 / 21.405; 13.07 / 22.420; 14.08 / 21.283 | 149.85 / 2.083; 145.82 / 2.220; 122.74 / 2.676; 92.33 / 3.591 | 156.95 / 1.658; 151.65 / 2.267; 98.03 / 4.017; 96.76 / 2.595 |
| 2 | hosted | 15.92 / 16.619; 13.45 / 19.913; 14.48 / 18.564; 12.34 / 22.475 | 140.24 / 2.162; 88.98 / 3.588; 82.96 / 3.802; 87.83 / 3.486 | 149.85 / 1.747; 95.19 / 2.793; 91.67 / 3.053; 95.38 / 2.693 |
| 2 | zfs | 58.89 / 10.427; 58.37 / 11.120; 52.01 / 12.525; 48.21 / 12.438 | 487.53 / 0.824; 431.67 / 0.928; 424.78 / 1.094; 389.64 / 0.969 | 1189.64 / 0.244; 813.86 / 0.357; 883.79 / 0.418; 860.85 / 0.474 |

## Member operations in a separate diagnostic run

Add `--trace` to the three TideFS arms to count successful member syscalls
and worker transfer bytes. Do not compare traced timings against OpenZFS.
Repeat both client counts for the arm orders `native detached hosted`,
`detached hosted native`, and `hosted native detached`. The counts were
identical in all three repetitions at each client count.

| Clients | Arm | Owner `fdatasync` | Selector writes | Hosted write bodies | Hosted first reads | Hosted repeat reads |
| ---: | --- | ---: | ---: | ---: | ---: | ---: |
| 1 | Ordinary TideFS | 64 | 32 | 0 | 0 | 0 |
| 1 | Inline detached | 96 | 32 | 0 | 0 | 0 |
| 1 | Hosted detached | 96 | 32 | 16 | 16 | 16 |
| 2 | Ordinary TideFS | 40 | 16 | 0 | 0 | 0 |
| 2 | Inline detached | 64 | 16 | 0 | 0 | 0 |
| 2 | Hosted detached | 64 | 16 | 16 | 8 | 8 |

The hosted write worker transferred all 16 bodies, yet the owner issued as
many member barriers as the inline detached path. The detached trial issued
24 more member barriers than ordinary TideFS at two clients. Moving transfer
alone cannot eliminate them. The buffered READ service moved only eight
bodies per pass at two clients, even with two workers. The traced result does
not assign a cause to each request that did not use the worker. This revision
admitted one hosted read at a time. The follow-up below changes mount
admission without creating a per-mount executor.

| Item | SHA-256 |
| --- | --- |
| Runner with member tracing | `3a7efcd0c04dcaf575db91030090fdc639ac42d39639626ff60b9284d9662bfc` |
| 18 diagnostic rows | `ffa784862e0e317da7732e084bf9d5eac58fdf65f8e24355148d392fd160bd16` |


## Two same-mount completions

The second completion slot let the shared READ service transfer all 16
bodies on each read pass at two clients, up from eight in the first
trace. Three separate diagnostic repeats per client count produced the
same worker totals. The WRITE worker still transferred 16 bodies, and
the owner still issued 64 member barriers at two clients. The WRITE path
did not change.

The untraced comparison repeated the four arm orders above. All 32 runs
passed readback after read-only import. Hosted first-read throughput was
118.67 MiB/s at two clients, compared with 136.32 MiB/s for ordinary TideFS
and 446.23 MiB/s for OpenZFS in the same rounds. The earlier one-slot run
measured 88.40 MiB/s on the hosted arm, but the two revisions were not
alternated against each other. Treat the routing gain as established and
the speedup over the one-slot revision as unqualified. The two-slot path
still misses the OpenZFS gate.

| Clients | Arm | Write MiB/s / p95 ms | First read MiB/s / p95 ms | Repeat read MiB/s / p95 ms |
| ---: | --- | ---: | ---: | ---: |
| 1 | native | 13.17 / 12.539 | 116.38 / 1.671 | 120.45 / 1.223 |
| 1 | detached | 10.34 / 14.379 | 112.19 / 1.636 | 117.53 / 1.146 |
| 1 | hosted | 10.24 / 14.247 | 87.20 / 1.960 | 95.71 / 1.401 |
| 1 | zfs | 39.76 / 9.452 | 304.98 / 0.660 | 1478.10 / 0.104 |
| 2 | native | 17.46 / 18.041 | 136.32 / 2.443 | 155.75 / 1.714 |
| 2 | detached | 14.02 / 20.273 | 134.33 / 2.456 | 126.40 / 2.390 |
| 2 | hosted | 15.02 / 18.569 | 118.67 / 2.620 | 129.06 / 2.012 |
| 2 | zfs | 54.86 / 10.854 | 446.23 / 0.806 | 1104.65 / 0.326 |

| Item | Revision or SHA-256 |
| --- | --- |
| Two-slot implementation | `2c4c7d6264a362c3aede65a6af99d31caea5b132` |
| Mounted worker-hold test | `2497e409288d193ccd6393b3632a2da665d8e6b1` |
| Independent read custody proof | `f39ec35983f7445bd1b708e539e73ee1767c3518` |
| CLI | `4138484d5cdde759a854e6ff61c1a5458b374723cd59ffa54e9e3f567337c9a2` |
| 32 untraced rows | `45216b997b707b164fe0bfefce25abec9ab6e3b630209beddc097b29a1cc30a2` |
| 18 diagnostic rows | `5653bda71e5b70d46c61d5ca26618f3bf561f152eb89e2db23593e259871a02c` |

## Share the detached body and parent barrier

The owner now joins the exact worker transfer and keeps its slot reserved
while staging the immutable parent on the same member. The parent's
existing barrier persists both writes. The owner still verifies the body
and parent independently before the Pool can select the file and allocation
root. An existing parent receipt cannot substitute for the barrier.

The mounted `parent-cut` test exits the owner after the barrier and before
readback. `parent-damage` changes one byte at that boundary, and the ongoing
write returns `EIO`. Both tests preserve the two selector copies as they
stood after B's completed `fsync`. Read-only import returns B's exact bytes
and A's empty predecessor. These are process and damage tests, not physical
power-loss tests. The previous width, interrupt, timeout, owner loss, and
scrub checks passed on the same runtime.

Each of three diagnostic repeats at each client count transferred all 16
hosted writes. The owner used one fewer `fdatasync` per write: 80 instead of
96 at one client and 48 instead of 64 at two. Selector writes stayed at 32
and 16 respectively. Ordinary TideFS still used fewer member barriers (64
and 40).

| Two-client median | Ordinary TideFS | Inline detached | Hosted detached | OpenZFS |
| --- | ---: | ---: | ---: | ---: |
| Durable writes, MiB/s | 18.07 | 14.76 | 16.91 | 52.51 |
| Durable writes, p95 ms | 15.832 | 19.184 | 15.968 | 11.377 |
| First buffered reads, MiB/s | 148.27 | 139.93 | 116.66 | 480.18 |
| First buffered reads, p95 ms | 2.219 | 2.223 | 2.783 | 0.804 |

All 32 untraced runs passed exact readback. The barrier reduction is a
measured operation count. The old and new implementations did not alternate
as benchmark arms, so the two batches do not establish a paired speedup.
The candidate still misses the OpenZFS target.

To reproduce the fault tests, compile `detached-parent-barrier-fault.c`
with `cc -Wall -Wextra -Werror -fPIC -shared ... -ldl`. Pass the absolute
path of that library as `--shim` to `mounted-detached-file-allocation.py`,
with `--write-ingress parent-cut` or `--write-ingress parent-damage` and
the instrumented WRITE provider used in the existing width test.

| Item | Revision or SHA-256 |
| --- | --- |
| Barrier implementation | `37d9fcb6ef9c2c933398107be53954362d5c8c1c` |
| CLI | `3c0b4e1a979731589c7a9ee5e1cac517ecd0b79b6164c7da7290784820db5f2a` |
| Mounted barrier faults | `bf11a4c45495ba14fa5030a2001cd5c38c70d2e40828d09b464e4f6611952c56` |
| 18 diagnostic rows | `d0b65b389a395763bb84810edb988874955b201c0bcd6212d2079c056470f31e` |
| 32 untraced rows | `34644cf5088e8c6356081e5f069e749b910ffa23a325197226290f98a1a5c7ed` |

## Route an ordinary buffered close through the shared WRITE service

An ordinary buffered write can return before the body is placed. For a new
file with one complete, untransformed leaf, the trial close holds the exact
dirty image while the shared WRITE worker transfers its body. The Pool
still verifies the member write and materializes the file. The close reply
still uses the close path for cache reconciliation and lock release. It
neither clears the adapter dirty tracker nor replaces an explicit sync.
The ordinary predecessor path remains in use for other file shapes.

Run the mounted fixture with `--held-close success`, `--held-close owner-loss`
or `--held-close timeout`, and the instrumented WRITE provider. In all three
cases, the 4 KiB write returned before the worker was held by `close(2)`.
The selector copies stayed unchanged during the held transfer. A second
file on the same mount returned exact bytes while close remained pending.
Success returned from close and then explicit sync; cold import verified
both files. Timeout returned `EIO` on close. After owner loss in the latter
two cases, a fresh import refused while the old worker held member custody;
after release it verified the guard and empty predecessor. The existing
hosted fsync and two-write ingress cases also passed on this binary.

The fixture used a RAM-backed, file-device singleton. It does not show
serial extraction throughput, independent close progress, physical power
loss, or a change to the default production mount. The offloaded write
still pays its worker round trip and the ordered owner seal. The fixed-slot
arena cannot sustain a stock source archive; qualifying that workload
requires scalable allocation and less work per close, not more slots in
this fixture.

| Item | Revision or SHA-256 |
| --- | --- |
| Runtime and model | `a4ebd2cbeb5afccd84e4d8d74f038ad2ea97a33e` |
| CLI | `e5e212d68902269f87e1432ccfd09a23e481a72bc65d898b1a7729cb7cbb1ccd` |
| Build and five mounted runs | `e5e5a4b3a968bdc0884be49a24547e6bf4e2b9ea28ceec5642bad315a86624dc` |
| Six closed Rocq theorems | `99a6704258822ca71cbc86001bd22c279bfa19b98dd2513510b2a59528c8e97f` |

## Recover a wider detached allocation directory

The Pool reserves one disjoint arena in the raw inventory. Its selected file
root identifies the exact physical slots and births in a bounded directory.
The allocator excludes selected and staged positions, read pins, and
outstanding transfers. Small arenas keep the existing 32-slot wire format.
Larger arenas use `TFSBFL03`; an older reader cannot interpret that directory.
This trial reserves one arena at creation. It does not grow the arena or
move a live allocation.

`mounted-detached-file-allocation.py --group-directory` used a 320-slot
arena and created 272 ordinary 4 KiB files. The mount kept slot 256 while a
snapshot referenced it. It then reused the exact slot at a new birth after
removing the snapshot. A process cut after explicit sync recovered all 274
expected files and exact bytes on read-only import. The 32-slot controls
also passed held close, timeout, owner loss, fsync, and ordinary WRITE ingress.

The fixture used a file member on tmpfs. The directory is still one
immutable object, and import still verifies all selected bodies. This
establishes wider addressability and exact reuse, not a production
allocation tree, physical power-loss durability, or a tar speedup.

| Item | Revision or SHA-256 |
| --- | --- |
| Runtime and model | `2e11f026c539a885b04e4dbf04568f35b1b50a5b` |
| CLI | `acfcba7f0c72ce327244ab73366a54d20f4e0767f010be7c53f35f78cd7575c2` |
| Build and six mounted cases | `31e74c1d7109f32dc3ce4934190c2ed3ff9cd6362c3087dcebc94f87849c98e7` |
| Twenty closed Rocq theorems | `9142003af0ddfc667b3be918398301beda2b58ef86b659f73c468d6f1ff51d73` |

## Stock tar and the buffered-close fallback

On the 2,994-path source fixture, stock and inline detached mounts
recovered all 2,483 files and 63,987,953 bytes after explicit file and
directory sync and an owner kill. The first hosted run extracted the
archive but returned `EBUSY` on `close(2)` during the later sync sweep.
This trial could return a busy result from a speculative owner lookup
before posting a transfer. The fix lets ordinary close decide the
result when either pre-post lookup is busy. It does not retry an error
from the provider or from a submitted transfer.

The follow-up used the same binary for all arms, one sparse 2 GiB tmpfs
member, and a 4,096-slot arena in the detached arms. Both hosted runs and
both controls passed explicit sync, owner kill, and exact read-only
reopen. The close fix addresses a false refusal; it does not speed up
serial tar. These are diagnostic runs, not a paired timing qualification
or a physical-media comparison with OpenZFS.

| Arm in run order | Extract, s | Owner CPU during extract, s | Later file and directory sync, s |
| --- | ---: | ---: | ---: |
| Hosted detached | 7.152 | 4.595 | 1.600 |
| Stock TideFS | 5.581 | 3.794 | 1.350 |
| Inline detached | 5.681 | 3.850 | 1.512 |
| Hosted detached | 6.533 | 4.388 | 1.602 |

| Item | Revision or SHA-256 |
| --- | --- |
| Initial run with hosted close refusal | `4d48c7489fe31f209223ce6113067910fe2ab6c1da3c467fcbab5951a403d36b` |
| Runtime with close fallback | `6649667b0943c0d92f98e2a50142ef458b6bfe86` |
| CLI with close fallback | `e8b92fda633e23a113d6f269676b5da3f85e78298dd46097bbaf62533aaa1f29` |
| Build and four archive runs | `411ef669670598e80f2cdb8b71312459c7c671ba55098cee943f1a5e9f22be5b` |

## Reuse a checked detached parent edge

The publisher can reuse an edge when the new authenticated manifest
names the same parent checksum and exact child birth, and the same live
owner still observes the checked receipt and payload records. The test
counted no new parent reads for an unrelated file or a snapshot of the
same version. Replacing the live file required one strict parent read.
Live and snapshot reads returned their distinct expected contents.

Four archive runs and six mounted cases passed on the candidate. The
archive reopened after explicit sync and an owner kill with all 2,483
files and the expected payload digest. The wide directory case reused
slot 256 after releasing its snapshot and recovered all 274 files. The
held close, timeout, owner loss, fsync, and ingress controls also passed.

The hosted arms still trailed stock TideFS: 6.585 and 6.330 s to extract,
versus 5.631 s on stock and 5.932 s inline. This experiment proves the
specific read elimination. It does not bound the number of tracked edges
the publisher visits, and it still writes the flat allocation directory.

| Item | Revision or SHA-256 |
| --- | --- |
| Implementation | `85f0f4b305790444dba37df1ee036a12efa29fc0` |
| CLI | `7306fd4675c0d9e49c5732768e29c56162e25cbdf121bee362de161e47435363` |
| Release build, archive, mounted and Rust tests | `555f3d59b99238ff1f9122abfa14b4f6391fd26482ea9c8578984dc7c9a16886` |
| Rocq, 21 closed theorems | `b41143a9215b0bec7c9871e15722bf31a8ebc2c6b5434851243ca7d07cc2eb7f` |

## Publish only changed allocation pages

The Pool selects one directory index. Each group page describes up to
32 slots, and an unchanged page retains its exact digest. The Pool puts
changed pages and the index in the same dependency batch. Import follows
the selected index and checks every referenced page and body. If the
owner loses a live receipt and payload identity, it checks that inherited
page again before publication. Retirement protects the selected index and
its child pages, including pages that appear in older roots.

The 320-slot mounted fixture released a snapshot that pinned one slot.
Of nine occupied groups, it observed a new record only for group 8.
A cut before selection preserved the snapshot and kept slot 256 from
reuse. A cut after selection released the snapshot and let the next file
reuse that slot at a new birth. Both runs recovered all 274 expected files.
With the selected group 0 unreadable, import refused to mount; restoring
the bytes let the same media reopen with the exact contents.

All four archive runs recovered the full tree after explicit sync and an
owner kill. Hosted extraction took 6.633 s in both runs versus 5.530 s on
stock TideFS and 5.681 s inline. The change limits page writes but still
compares the tracked rows and writes a directory index when its entries
change. These tmpfs runs do not establish a throughput gain or physical
media parity. Keep the wire format on the experiment branch.

| Item | Revision or SHA-256 |
| --- | --- |
| Implementation | `d3ed5189edb4c935800e096f107e9365a3e15aed` |
| Linux CLI | `e3736fdb85b053a0b99bd77a742cae0267867378fb037a485eedd79333aa91ec` |
| Release build, cuts, corruption, mounted controls and four archive runs | `b4b331140bb13a25d57414c12b1181aeb70be0e522a4706ead4aba0b545c7895` |
| Rocq, 24 closed theorems | `6b7b81e9e9e6411935565ab1c384e9fc7be3d37426a327e71ddd049a612bd5f5` |

## Apply live allocation edits without rebuilding all rows

The Pool binds this path to the exact snapshot-free predecessor selected
by the current owner. The filesystem compares signed parent and child
rows and includes every pending body. The Pool copies rows only for
changed groups, then applies the body edits after root selection. The
first publish after import and snapshot changes still use the full
projection. Manifest comparison and directory index work remain.

With 34 live bodies, an unrelated commit visited no allocation rows.
Removal and subsequent reuse each visited one, and read-only import
verified the replacement and an unchanged file. The mounted page
corruption, selector cuts, held-worker cases, and all four stock tar
reopens passed. The tar runs verified 2,483 files and 63,987,953 bytes
after explicit sync and owner loss. Keep the candidate off master.

| Arm | Extraction, s |
| --- | ---: |
| Hosted detached | 6.736, 7.138 |
| Stock TideFS | 7.390 |
| Inline detached | 7.844 |

These tmpfs timings used one run for each control. Both controls were
slower than in the previous trial. This is a recovery result and a
verified reduction in allocation visits, not a qualified speedup.

| Item | Revision or SHA-256 |
| --- | --- |
| Implementation | `3b8e376c67b483103d0670cff3baf5b1ef78e266` |
| Linux CLI | `4d381694e220857b0ea74184479c0b4a86053af18b4ba198c6883f0b8efeefbb` |
| Linux build, mounted recovery, archive, and focused Rust tests | `0215751f9bbbc70d8c210cc01c9ecb9357638f2f591487cd9dac9215dd28a883` |
| Rocq, 26 closed theorems | `ce2cd03e43cfa2a303cc35200b76da55fc24c690f86534806f3ec92b0bdf3608` |

## File sync can fall back before posting a transfer

The optional hosted file sync samples the Pool owner twice: to capture
its dirty image and to check that image before submitting the transfer.
If either try-lock is busy, the caller now uses the ordinary file sync
path. No provider has custody at either point. This does not retry or
mask any failure once a transfer has been posted.

The mounted regression takes the real owner lock at each site in turn.
On the previous build, the kernel returned `EBUSY`. After an owner
kill, a read-only mount found the last selected empty file. On the fixed
build, the same sync succeeded without a provider transfer. A new owner
read the exact acknowledged bytes. The uninstrumented fixed build
passed held-transfer success, timeout and owner-loss cases. The timeout
still returned `EIO`; import refused while the old worker had custody.
This reproduces two sources of `EBUSY`. The earlier archive failure had
no branch trace, so its precise source remains unconfirmed.

Use `instrument-fsync-admission.py` on a disposable source copy and
rebuild the CLI. Run `mounted-detached-file-allocation.py` with
`--fsync-contention capture` and `--fsync-contention post`. Add
`--expect-prepost-busy` for the previous CLI. Provide the separately
instrumented append worker used by the existing held-write tests.

| Item | Revision or SHA-256 |
| --- | --- |
| Runtime and model | `68bbabda544c93683c19926e521ee4ac99688563` |
| Mounted Linux comparison and held-transfer controls | `b8727c6179b68e3445eeb394ee3b8d0a52616479742ea2be03dc20d8a63cc94d` |
| Rocq assumptions | `e70ed2b02bbb05140ba7ad843b0286e87e58d01206b3dd29392066a9b0b9e012` |

## Reuse a slot after an interrupted write

Use `--write-ingress interrupt-reuse` with the instrumented append worker.
Hold A before its transfer, let B sync, interrupt A, then release the
worker. A returns `EINTR`. The physical slot contains A, but the live
file stays empty. Pause the new write to the same file at its transfer.
The slot must still contain A, both selector copies must stay unchanged,
and B must remain readable. After the new write and `fsync`, the same
slot must contain the replacement with a greater allocation birth.
Kill the owner without export. A read-only reopen must recover the
replacement, B and the unchanged guard.

Three runs passed on the dedicated SSD-backed Linux guest. In each, slot
129,757,184 held the discarded birth 4,100 and the replacement birth
4,115. The ordinary interrupt, timeout, owner loss and successful ingress
controls also passed. The owner-loss and timeout controls refuse import
while delegated work still holds custody. This qualifies the
experimental detached arena. It does not change ordinary close, prove
physical power-loss behavior, or show an archive speedup.

| Item | Revision or SHA-256 |
| --- | --- |
| Runtime source | `tidefs/tidefs@68bbabda` |
| Stock experimental CLI | `623859f14cbb049bf452b3200ec5d3e1681bc74db728ae239d3de2b9ee78bfab` |
| Instrumented append worker | `0db9afdb835bc74f49ad49d3eee0469978f6978d8d67be1b74a4df4dc718ff72` |
| Mounted Linux log | `6901865d321124f3bcd758df895af6331550c56bb2e988819654a2aec9841d36` |
| Rocq assumptions | `f0532d0e8a885018e887fe9f2fc1415078fabe8f12825919a931ee3c625a3996` |
