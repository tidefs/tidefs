# Complete overwrite loop comparison

This measures the mounted path at `544d12701`, before changing its handoff or
publication costs. Do not select among run lengths, latency boundaries,
filesystem properties, or client counts after seeing timed results.

- Use the existing disposable Linux VM and its exact `TIDEFSEVAL` ext4 scratch
  device, mounted `noatime`. Each arm starts from a fresh file member of
  69.25 MiB (`65 MiB + 32 × 128 KiB + 256 KiB`), with host allocation reserved
  by `posix_fallocate`. No loop device, direct backing mount or raw block device
  participates. Abort an arm that cannot provision on this geometry; do not
  enlarge just that arm.
- Initialize two 128 KiB files, `alpha` and `beta`, with the same exact A/B
  data. Retain the initial view. Arena uses its seeded retained view; the
  controls use filesystem snapshots. After export and fresh import, verify
  live files and retained bytes. Arena's retained verification checks both
  protected seed grains and the canonical cold import validates the graph.
- Test one and two simultaneous clients, one open file per client. Warm up
  each with eight checked writes. Time 192 aligned, unique 128 KiB overwrites
  per client; each `pwrite` is followed immediately by file `fsync`. No client
  retries or dropped failures. Time from dispatch of the first batch through
  the last `fsync`, including backpressure and foreground reclamation. Collect
  p95 of each `pwrite+fsync`, component timings, guest sectors written and
  flushes for diagnosis. Export, import and verification are reported outside
  this window. Repeat three times per client count with rotated order. Report
  individual results and medians. Accept only if throughput and p95 both meet
  the [repository policy](../../docs/TEST_SIGNAL_POLICY.md#performance-acceptance).
- Arena uses the optimized build and its separate three-worker READ and WRITE
  services (two slots per Pool and no affinity). The stock control is the
  archived optimized `tidefsctl` on the same VM, with 128 KiB content chunks.
  OpenZFS uses 128 KiB records, `ashift=12`, BLAKE3, and no compression, dedup,
  or atime. All arms use singleton media. Record the actual versions and
  settings, with no global cache or kernel tuning.

OpenZFS with `sync=standard` is the primary application-level comparator:
all rows require durability when `fsync` returns. It need not make an
ordinary `pwrite` durable on its own. Arena selects before `pwrite` returns.
Run `sync=always` as a separate OpenZFS control for a stronger write-return
contract; it does not replace the primary comparator. Logical contents,
client load, member length and backing media match. Allocator occupancy does
not: Arena's allocatable data window is 32 grains; OpenZFS and stock use
substantially different geometry and have more usable space. Do not claim
high-occupancy parity or a matched usable-capacity gate from this comparison.
A stock capacity failure is a result, not a basis to time only successful
calls. Neither a passing nor a failing narrow loop qualifies arbitrary POSIX
or clustered performance.

## Result: below target

The Arena completed the one-client loop at 24.98 MiB/s, about 54% of
OpenZFS `sync=standard`. Its p95 was 1.83× OpenZFS. It also trailed the
`sync=always` control on both metrics. In all three two-client Arena
runs, a client received `EAGAIN` at timed overwrite 7 (zero-based),
after the warmup. There is no two-client Arena throughput or latency row.
No runtime advances on this result.

| Clients | Arm | Median MiB/s | Median p95 (ms) | All runs completed |
| ---: | --- | ---: | ---: | --- |
| 1 | arena | 24.98 | 5.48 | Yes |
| 1 | stock | 6.05 | 50.24 | Yes |
| 1 | zfs | 46.38 | 2.99 | Yes |
| 1 | zfs-sync | 45.22 | 3.22 | Yes |
| 2 | arena | — | — | No: 0/3 |
| 2 | stock | 10.48 | 58.40 | Yes |
| 2 | zfs | 66.70 | 4.18 | Yes |
| 2 | zfs-sync | 63.81 | 6.36 | Yes |

Arena issued 740 guest-device flushes in each one-client window. Both
OpenZFS controls issued 200. This is a whole-device counter, not a count
of filesystem calls. Arena spent most measured p95 in `pwrite` (5.37 ms);
its separate `fsync` p95 was 0.15 ms. The current path selects one
retirement when space runs out, then selects the overwrite in another
transaction. The flush count is consistent with two barriers per selected
transaction. Trace the selected cuts before attributing the entire latency
gap to those barriers. Keep the existing crash tests as the durability
oracles when changing publication.

At zero free grains, the FUSE path can return `EAGAIN` while a separate
publication or the single retirement waiter is active. The repeated
failure near the 30-grain temporary write window is consistent with that
path. Prove the exact rejection branch, then make the bounded admission
state wait for verified credit. Do not retry in the benchmark client or
increase the member size to bypass reuse.

### Run record

| Item | Pin |
| --- | --- |
| Arena runtime | `544d12701d877af897ab23b7f8ce8a91697afa5d` |
| Final harness | `503e71afb192608fdcf8e18a27069732e2845ee9` |
| Guest | `snajpaqa148`, Linux `7.0.0-44-generic`, 9 visible CPUs |
| OpenZFS | Userspace `2.2.2-0ubuntu9.5`, module `2.4.1-1ubuntu5.1` |
| Stock `tidefsctl` | `0.421.0`, SHA-256 `d2234eed638c613d06c8822719aa4e33dcd1ab10cd3eccda2d684f382c09b0b9` |
| Final transcript SHA-256 | `434586530e28655b177219e746c73095da3baa499e47a9b6fe2cc97c89545edd` |

All completed rows passed fresh import and both live and retained byte
checks. OpenZFS verified its snapshot via an explicit read-only clone
after timing; the private namespace cannot automount `.zfs/snapshot`.
Early harness attempts with inaccessible backing paths or snapshot
mounts do not contribute timing samples. The final run verified that no
FUSE connections, loop mappings, or zpools remained.

| Clients | Arm | Round | MiB/s | p95 (ms) | Written sectors | Flushes |
| ---: | --- | ---: | ---: | ---: | ---: | ---: |
| 1 | arena | 1 | 25.49 | 5.45 | 73160 | 740 |
| 1 | stock | 1 | 6.16 | 49.84 | 93072 | 1257 |
| 1 | zfs | 1 | 46.73 | 2.99 | 59200 | 200 |
| 1 | zfs-sync | 1 | 45.22 | 3.22 | 59200 | 200 |
| 1 | stock | 2 | 6.05 | 50.36 | 93000 | 1257 |
| 1 | zfs | 2 | 44.45 | 3.57 | 59200 | 200 |
| 1 | zfs-sync | 2 | 45.37 | 3.01 | 59200 | 200 |
| 1 | arena | 2 | 24.78 | 5.48 | 73160 | 740 |
| 1 | zfs | 3 | 46.38 | 2.96 | 59200 | 200 |
| 1 | zfs-sync | 3 | 44.50 | 3.28 | 59200 | 200 |
| 1 | arena | 3 | 24.98 | 5.49 | 73160 | 740 |
| 1 | stock | 3 | 6.05 | 50.24 | 93008 | 1259 |
| 2 | arena | 1 | `EAGAIN` | — | — | — |
| 2 | stock | 1 | 10.18 | 59.16 | 148960 | 1415 |
| 2 | zfs | 1 | 58.38 | 5.96 | 110920 | 208 |
| 2 | zfs-sync | 1 | 63.81 | 6.30 | 111160 | 219 |
| 2 | stock | 2 | 10.48 | 58.40 | 147816 | 1367 |
| 2 | zfs | 2 | 68.47 | 3.89 | 110408 | 200 |
| 2 | zfs-sync | 2 | 60.37 | 6.69 | 111880 | 237 |
| 2 | arena | 2 | `EAGAIN` | — | — | — |
| 2 | zfs | 3 | 66.70 | 4.18 | 110648 | 206 |
| 2 | zfs-sync | 3 | 65.19 | 6.36 | 111320 | 223 |
| 2 | arena | 3 | `EAGAIN` | — | — | — |
| 2 | stock | 3 | 11.03 | 57.42 | 146912 | 1330 |

## Credit wait retest: completes, still below target

The FUSE owner now bounds waiting and posted writes with the same two-slot
budget. A disjoint write that arrives while the last grain is being selected
can wait for a verified retirement instead of getting `EAGAIN`. The mounted
regression holds the publisher at the witness with no free grains, observes
the blocked write, then verifies reuse of the exact retired grain and both
files' durable bytes after remount. The retained grains stay intact.

All 24 arms completed the unchanged workload with no client retries. The
Arena still misses both OpenZFS targets, with one and two clients. Some
individual runs had large timing swings; no small improvement qualifies.

| Clients | Arm | Median MiB/s | Median p95 (ms) | MiB/s by round | p95 (ms) by round |
| ---: | --- | ---: | ---: | --- | --- |
| 1 | arena | 22.55 | 6.12 | 24.21, 22.55, 12.94 | 5.61, 6.12, 14.00 |
| 1 | stock | 4.63 | 54.39 | 4.23, 5.46, 4.63 | 64.41, 54.39, 54.09 |
| 1 | zfs | 43.50 | 3.36 | 42.08, 44.07, 43.50 | 3.60, 3.08, 3.36 |
| 1 | zfs-sync | 41.56 | 4.27 | 44.10, 41.56, 5.55 | 3.12, 4.27, 84.95 |
| 2 | arena | 23.74 | 12.92 | 23.74, 20.91, 25.05 | 12.92, 16.67, 10.84 |
| 2 | stock | 7.38 | 84.33 | 6.78, 7.38, 9.24 | 116.46, 84.33, 70.76 |
| 2 | zfs | 45.01 | 7.80 | 45.01, 61.41, 37.95 | 7.80, 4.49, 12.32 |
| 2 | zfs-sync | 54.06 | 6.02 | 54.06, 42.33, 58.43 | 6.02, 11.56, 5.34 |

The Arena still incurred 740 and 1,540 guest-device flushes in the one-
and two-client windows. OpenZFS `sync=standard` incurred 200 and 202–274.
Next, trace the time and flushes by overwrite and retirement publication.
Any combined transaction must keep a predecessor's physical grain out of
admission until its retirement is durably selected. Do not waive exact
verification or acknowledge writes sooner to improve this score.

| Item | Pin |
| --- | --- |
| Credit-wait runtime | `38405b3b0` |
| Mounted regression | `db9190198bf67b2ddd96da5b1b539a17fc651298` |
| Mounted regression transcript SHA-256 | `036a494cd6fca5e4deb37701d4d401b8eb6cefa62d8254676ca61d74fc2aba92` |
| Retest transcript SHA-256 | `f387c226b51f809a1b9f7b710990786e9ea6d7fb162154e29d9701b1232ea4d8` |

## Folded retirement retest

The Pool can now fold one eligible retirement into an overwrite when it
has fewer than two free grains. The overwrite still uses a destination
that was free in the previous selected state. The retired grain becomes
available only after the owner collects the verified publication. The
standalone drain path still handles writes that cannot get a destination.
The [admission bound](../../docs/design/foreground-storage-redesign.md#size-the-first-supported-closure)
charges both edits without borrowing from the recovery floor.

The diagnostic interposer in [`barriers.c`](barriers.c) classifies each
publication by whether the logical-tree reference changes. It measures
the two actual `fdatasync` calls, from the witness and normal selector
copies, in a separate run. It excludes warm-up and uses the same mounted
workload. The table shows medians of the three traced runs. The wall-time
share is diagnostic: reads for classification and logging perturb the run,
and client work can overlap a barrier.

| Clients | Transaction | Count before | Count after | Barrier time before (ms) | Barrier time after (ms) |
| ---: | --- | ---: | ---: | ---: | ---: |
| 1 | Overwrite | 192 | 192 | 363.42 | 377.75 |
| 1 | Standalone retirement | 170 | 0 | 216.42 | 0 |
| 2 | Overwrite | 384 | 384 | 607.68 | 717.52 |
| 2 | Standalone retirement | 370 | 0 | 545.87 | 0 |

Standalone retirement barriers accounted for 22% and 33% of wall time
before the change. The guest-device flush counts dropped from 740 to 400
and from 1,540 to 800. The device window includes some activity outside
the narrower trace boundary. Neither count implies that OpenZFS uses the
same publication protocol.

All 24 uninstrumented arms completed with exact live and retained bytes
after reopen. The Arena improved but still missed the OpenZFS throughput
and latency targets at both loads. The same geometry and durability
caveats apply as in the earlier runs.

| Clients | Arm | Median MiB/s | Median p95 (ms) | MiB/s by round | p95 (ms) by round |
| ---: | --- | ---: | ---: | --- | --- |
| 1 | arena | 31.77 | 4.92 | 32.61, 31.77, 31.45 | 4.94, 4.92, 4.83 |
| 1 | stock | 5.44 | 53.17 | 5.57, 5.44, 5.33 | 53.17, 52.84, 55.39 |
| 1 | zfs | 42.21 | 3.38 | 42.21, 42.21, 43.43 | 3.43, 3.38, 3.25 |
| 1 | zfs-sync | 43.35 | 3.29 | 41.88, 43.35, 43.86 | 3.47, 3.29, 3.25 |
| 2 | arena | 39.91 | 7.31 | 41.28, 39.91, 39.64 | 6.87, 7.39, 7.31 |
| 2 | stock | 9.51 | 63.63 | 9.51, 10.31, 8.86 | 63.63, 59.12, 72.88 |
| 2 | zfs | 64.89 | 4.48 | 64.89, 66.11, 63.70 | 4.48, 4.50, 4.41 |
| 2 | zfs-sync | 59.24 | 5.99 | 42.70, 59.24, 65.02 | 8.58, 5.99, 4.09 |

The mounted crash tests cut the combined publication after its witness and
again after one normal copy. Reopen kept the old body and the old retired
row in the first case. It selected the new body and made the retired grain
free in the second. A separate held-witness test proved that the waiting
writer could not reuse that grain early. These tests cover process death,
not loss of power.

Keep this runtime off master. The next comparison should isolate the
remaining overwrite publication costs and assess a bounded group of
independently funded overwrites. Preserve both selector barriers and exact
recovery until another protocol has its own proof and fault tests.

| Item | Pin |
| --- | --- |
| Trace fixture | `2951c4920` |
| Folded runtime | `eb11364a5` |
| Exact candidate and mounted tests | `33e100f51b4b9f0730d676fd9b2c394dc0677f76` |
| Baseline trace SHA-256 | `dafb93301534cf00e30437294efabb610ddbafdb288206fafe07d684a1b32374` |
| Folded trace SHA-256 | `16b72124143994b89c9e4d8192f3015a1a4d21afb749a11b2753884568c6ff72` |
| Uninstrumented comparison SHA-256 | `d5a5f187d18ac3f9bf7fb38278d33a5dbcd5ddde654749533f7b2ea234edcf5f` |
| Mounted and component transcript SHA-256 | `5899f06082372a2172547a54bb285f0ab4da298cb26089b0d47adef39ce67163` |

## Ready-pair experiment: keep separate

Publishing two completed placements under one selector is possible. It
saved too few publications in this workload to justify changing the
working runtime. The experiment is on `experiment/arena-ready-pair`.

The owner grouped up to two independently funded overwrites only when it
had collected both host completions. It did not wait for another writer.
The publisher verified both bodies before advancing either normal selector
copy. The mounted test held the owner until both host completions were
ready, then killed it after the witness or after the first normal copy.
Reopen recovered neither overwrite after the witness cut and both after
the one-normal cut. These are process cuts, not power-loss tests.

In each of three diagnostic runs with two clients, 384 overwrites took
382 publications: only two publications contained a pair. With one client,
192 overwrites still took 192 publications. The diagnostic interposer
counts edits by comparing the before and after rows of the two-file logical
leaf. It performs extra reads; the uninstrumented two-client Arena runs
used 798, 770 and 764 device flushes, versus 800 before grouping. Device
flush counts show run-to-run variation and do not determine exact pair
counts in the uninstrumented runs.

All 24 uninstrumented arms completed and verified the live and retained
bytes. The experiment missed both OpenZFS targets, and the timing variation
does not support attributing a speedup or a regression to grouping.

| Clients | Arm | Median MiB/s | Median p95 (ms) | MiB/s by round | p95 (ms) by round |
| ---: | --- | ---: | ---: | --- | --- |
| 1 | arena | 32.16 | 4.84 | 33.81, 32.16, 31.91 | 4.73, 5.03, 4.84 |
| 1 | stock | 6.00 | 50.83 | 6.07, 6.00, 5.71 | 50.83, 50.55, 51.76 |
| 1 | zfs | 43.68 | 3.90 | 43.68, 45.69, 41.41 | 3.90, 3.02, 4.19 |
| 1 | zfs-sync | 44.33 | 3.11 | 45.65, 42.62, 44.33 | 2.98, 4.17, 3.11 |
| 2 | arena | 33.01 | 8.80 | 41.11, 33.01, 32.34 | 6.83, 8.80, 9.10 |
| 2 | stock | 8.40 | 70.99 | 9.87, 8.40, 7.49 | 62.12, 70.99, 82.50 |
| 2 | zfs | 53.45 | 5.93 | 66.26, 52.14, 53.45 | 4.19, 5.93, 6.14 |
| 2 | zfs-sync | 53.40 | 6.74 | 60.90, 49.04, 53.40 | 6.74, 7.49, 5.72 |

Do not add a coalescing delay to this path on the strength of the trial.
Keep the two-barrier selector and exact verification. First measure the
single-client time from FUSE ingress to host completion, then from publisher
submission through preparation, both barriers and the caller reply. The
current trace observes only the barriers and the interval between them.

| Item | Pin |
| --- | --- |
| Working runtime | `bc5455c80171f44cb3a8430721d2a7076141aa1c` |
| Ready-pair experiment and cut tests | `12e264b1cd2b99e3942808a086d1c47d18842e1e` |
| Benchmark mount binary SHA-256 | `344c5cba634e72df5ae7aa79dd22653b1d0ca4efe46064259d72b86b5cc7e638` |
| Focused Linux tests and mounted cuts SHA-256 | `1536b0ee0ee803efc2a10ff5f1efb25009296bb57eeea5a6679d4a5fafe09d83` |
| Diagnostic trace SHA-256 | `bbf55ee6200fe03e4b01ea5a686bcdb0fa811566ab2aa9d9598158faaa194dc4` |
| Uninstrumented comparison SHA-256 | `320f2271d2ea0c8d06e34c99a27778bc2fa07e423f0ab8a6bafeeed38a4dbc1b` |

## Single-client write phases

The witness and normal-selector barriers are the largest measured cost
on the folded-retirement baseline. The trip through the host WRITE
service is the next largest measured interval outside the publisher.
The clean `fsync` after a successful WRITE is much smaller in this fixture.

The diagnostic build records monotonic timestamps in the FUSE owner,
host WRITE service, and publisher. The reader joins events by placement
birth and checks that every timed write has a complete sequence. It joins
the barriers and following clean `fsync` by serial order; this is valid
only with one client and one outstanding write. Three runs covered 576
timed overwrites and verified exact live and retained bytes after reopen.
Log writes went to the guest's private `/run` tmpfs. Tracing adds overhead:
27 MiB/s and 6.02 ms p95 on this build are not new gate scores. Use the
uninstrumented folded-retirement comparison for the gate.

| Interval | Median (ms) | p95 (ms) |
| --- | ---: | ---: |
| FUSE owner ingress to WRITE reply preparation | 4.089 | 5.638 |
| Sealed buffer to collected host completion | 0.941 | 1.256 |
| Host worker execution within that round trip | 0.312 | 0.420 |
| Publication submission to start of the publisher | 0.066 | 0.091 |
| Publisher start through selector convergence | 2.589 | 3.833 |
| Both barriers combined, within publication | 2.013 | 3.195 |
| Witness barrier | 1.308 | 2.396 |
| Normal-selector barrier | 0.697 | 0.878 |
| Page preparation after predecessor verification | 0.160 | 0.270 |
| Staged-page and payload readback and verification | 0.148 | 0.242 |
| Publisher convergence to WRITE reply preparation | 0.104 | 0.147 |
| Clean `fsync` verification | 0.042 | 0.074 |

Each column is the median of the three per-run statistics. The intervals
overlap and their percentiles do not add. Host worker execution includes
member checks, sealed-buffer read, digest verification, and the positioned
write. The trace does not isolate those operations or separate CPU time
from scheduling. In particular, the host round trip is not a measurement
of any single `sendmsg`, copy, or custody check.

Keep both selector barriers on this runtime. Dropping the witness barrier
could let a normal selector become durable before its root or data;
recovery currently fails on a bad selected closure rather than trying an
older one. Dropping the normal barrier could acknowledge an overwrite
whose normals are lost after power failure. Any alternative needs an
explicit persistence contract, formal ordering and crash oracles before
benchmarking, including lost and reordered writes. In parallel, isolate
host admission and handoff costs without weakening owner authentication
or releasing placement custody early. Neither a faster clean `fsync` nor
ready-pair publication addresses the largest single-client interval.

| Item | Pin |
| --- | --- |
| Uninstrumented runtime | `c6b837443e2dd114e19c836a22712d60c16ccb6a` |
| Diagnostic source | `2f4b24846f62d5df014ad2c8d1d9853bc60966a2` |
| Diagnostic mount SHA-256 | `19450c790a9793342b48c780e9ec9e76821cd64fed75654b03a86eb3e1d4a7f6` |
| Diagnostic comparison SHA-256 | `afacc0e84fd52da09826e85bdb19d11cf54cb16f0a04bd01799393cd378fd655` |

## Host admission and accept-time receive

The finer single-client trace found no single removable check that
accounts for most of the host WRITE round trip. It measured three runs of
192 timed writes each and verified the live and retained bytes after
reopen. The values below are medians of the three per-run statistics.
The intervals overlap and include scheduling and tracing overhead.

| Interval | Median (ms) | p95 (ms) |
| --- | ---: | ---: |
| Sealed buffer to collected host completion | 0.946 | 1.170 |
| Sealed buffer to received packet | 0.132 | 0.168 |
| Received packet to validated import custody | 0.146 | 0.261 |
| Worker execution | 0.316 | 0.492 |
| Member reopen and descriptor checks, within worker execution | 0.049 | 0.076 |
| Label and geometry checks, within worker execution | 0.063 | 0.103 |
| Worker completion to owner collection | 0.202 | 0.276 |

The accept-time receive experiment tries one nonblocking receive on a new
socket. If the packet is not ready, the service uses its existing bounded
poll queue. Both paths use the same peer, import-record, custody, and
member checks. The experiment passed the focused Linux tests, the
privileged two-Pool capacity and owner-death custody test, and the mounted
recovery tests. It did not improve steady mounted throughput or p95.

| Clients | Folded baseline MiB/s | Accept-time receive MiB/s | Baseline p95 (ms) | Accept-time receive p95 (ms) |
| ---: | ---: | ---: | ---: | ---: |
| 1 | 33.41 | 33.12 | 4.640 | 4.707 |
| 2 | 41.79 | 41.16 | 6.849 | 6.852 |

The uninstrumented comparison alternated two exact builds for three
rounds at each client count. All 12 arms checked the live and retained
bytes after reopen. Both builds recorded 400 device flushes with one
client and 800 with two. This comparison isolated the transport change;
it did not rerun the OpenZFS gate. Keep the change on its experiment
branch. The trace does not establish a case for persistent authentication
sessions or cached member identity.

| Item | Pin |
| --- | --- |
| Detailed trace source | `1c0ccfb5523dc419226a53ec47eb15b8b22b1cfd` |
| Detailed trace SHA-256 | `30c91905a50d3245afd0f2dd2a82c54e9b35ee5b5fb4193d8fcdcbaab6a831ce` |
| Transport experiment and alternating runner | `4428637ab1f7b5050a783fdae44e2522c2c600bf` |
| Paired comparison SHA-256 | `209960387cdfba5ee8d40a0c6df3fb801bd3cce7af0dbe1490c85ff39b5c375f` |
| Focused Linux tests and mounted cuts SHA-256 | `de973bf898fde6f68e994efe7a80e20134c3a84000ef5d7fe56d2b7c522fb36d` |

## Persisted selector subsets

Keep both barriers in the present selector. A normal copy can name a
valid successor whose root or logical page never persisted. Recovery
chooses that successor before verifying its metadata. It refuses to open
the invalid winner even though the predecessor still exists. Issuing the
normal writes only after the preparation barrier excludes that cut under
the current storage contract. The normal barrier makes those writes
durable before the application receives success.

The Linux test captures both generations from a real arena overwrite.
It then reopens 32 file-backed images that vary which normal copies,
witness, successor root, and successor logical page reach the member.
Without a successor normal, the test recovers the predecessor. With a
successor normal, it recovers the exact successor mapping if its metadata
is present and otherwise observes a refusal. These images do not tear
selector frames, omit the body, or simulate a physical power cut. The
separate [Rocq model](../../proofs/local-root/ArenaPublicationCuts.v) also
models incomplete bodies and lost normals. Its two indistinguishable
images expose a limit: a digest mismatch alone cannot distinguish an
uncommitted write reordered by the device from later damage to an
acknowledged write. Do not silently roll back the latter to tolerate the
former.

| Item | Pin |
| --- | --- |
| Persisted-subset test and model | `783d55d33a08282f87ea5745a12ea6c5ddb9808e` |
| Focused Linux test transcript SHA-256 | `7b47f4abf0ee66d4cf603d4c29b2301da34f78339b54e9a588683ad4b39da854` |
| Rocq compilation and check SHA-256 | `ac9d8b8db98a8a9708167448eaef4ee262511d0f235a8f3174ebbe5e1bd03158` |

### Torn copies and missing data

The expanded Linux oracle checks 216 materialized states from the same
real overwrite. Each selector contains the authenticated predecessor, the
authenticated successor, or a mixed frame with the successor fields and
the predecessor tag. The fixture varies the successor root, logical page,
and full data grain independently. It opens each state read-only.

| Observation | States |
| --- | ---: |
| No authenticated selector; open refuses | 8 |
| Successor selected with missing metadata; open refuses | 96 |
| Predecessor selected with exact live and retained digests | 80 |
| Successor selected with exact data and retained digest | 16 |
| Successor metadata opens; selected data fails its digest check | 16 |

A newer witness is authoritative only when neither normal authenticates.
A surviving predecessor normal still wins over a newer witness alone.
The last row asserts the selected locator and checks its body digest after
metadata open. It is not a claim that import scrubs data or a mounted
read test. The fixtures construct byte images; they do not simulate device
tear probabilities, actual power loss, or loss of the retained grain.
There is no selector or mount behavior change.

| Item | Pin |
| --- | --- |
| Expanded cold oracle | `4c1bb959731723303d51a9d723e6cb9e73f799f2` |
| Linux transcript, 209 library tests passed | `fd55980234c085aa538509c9295860d43133cf28b10997a85adbe30db6fcb777` |

## Ordinary WRITE can precede publication

This opt-in experiment makes a completed host placement visible under the
Pool owner before the two-barrier selector runs. The placement stays charged
and immutable through collection of the exact publication. Reads use the
existing host READ lane and verify the full placed or selected grain. The
owner uses the same inode timestamp for live visibility and publication.
It does not release the grant on close, or add another selector authority.

The Linux fixture held the publisher before any selector write. An ordinary
`pwrite` returned and another already-open handle read the exact new bytes.
A pre-selection owner kill recovered the predecessor. An owner kill after
`fsync` and dirty close recovered the new bytes and timestamp. An injected
witness-write error reached both `fsync` and a duplicate-handle close as
`EIO`; the owner fenced live access and reopen recovered the predecessor.
`O_SYNC` and per-call `RWF_DSYNC` writes did not return under the hold.
Each case checked the disjoint file and both retained grains after import.
The separate read-pin test checked stale-reply refusal, delayed reuse,
and a read that retained the same locator across selection.

The default mounted suite passed 13 checks and the five WRITE/close wire
cases still passed. These were process cuts and error injection, not
power-loss tests. The new mode has not qualified saturation across Pools,
clean explicit sync while an unrelated publication is stopped, or sustained
matched performance. It starts publication as soon as work is ready and
still permits only one outstanding write per inode. Moving time away from
`pwrite` need not improve throughput through close or sync. Keep this arm
off `master` until the full workload comparison and remaining gates pass.

| Evidence | SHA-256 |
| --- | --- |
| Candidate optimized mount binary | `4d30683000b009d792c605ad173ceac75547f9e06c3146306af7a774a057d48f` |
| Linux 7.0.0-44-generic, five opt-in mounted cases | `e72507d8146fcf6008a6394fd451959558a43f7a480ada6ed8ecf1df7ff3d5c9` |
| Default mounted regression; WRITE/close wire regression | `7934e4cbfc9a78108fcf01632852ab5a08c365c31e5c3de7e395a68b5435684f`; `37333767059b0aac3225e48a879f92b7e9b24aba250fe5d401135ef4f01c6dac` |
| Focused Linux library tests, 210 passed and 2 ignored | `2932f8e4e716eba0edf0d902dcf492d00579164ae30c44a2c8a9a8f0c1568f2d` |
| Matched hashes of all changed code and fixture files, host and guest | `76989be2e19fd9f723f1d16a81137c4a84131072e62a1f35e4d7f9c372e934df` |

## Measure the full early-WRITE loop

Use `compare.py --compare-live-write` with the same uninstrumented arena
binary on both arms. Only `arena-live` enables the early reply. Keep the
same 32-grain arena and equal-length OpenZFS file members on the pinned
scratch disk. Record actual data-grain use and OpenZFS pool/dataset usage.
This comparison can identify a shifted wait; it cannot qualify occupancy
parity across allocators.

| Workload | Included in each timed iteration | OpenZFS comparator |
| --- | --- | --- |
| `sync` | Overwrite and `fsync` on a held descriptor | `sync=standard`; separately, `sync=always` |
| `close-sync` | Open, overwrite, `fsync` and close | `sync=standard` |
| `dirty-close` | Open, overwrite and close, no explicit sync | `sync=always` (stronger WRITE-return guarantee than early-WRITE) |

Use eight warmups and 192 unique 128 KiB overwrites per client, one or two
clients, and three rotating runs per arm. Do not retry failed operations or
exclude failed arms. Check exact final and retained bytes after reimport.
Count device-issued flushes, sectors and arena generation advance, including
the warmups in those counts. The timed window excludes warmup and import.
Score full-window throughput and the p95 of the complete operation; report
component p95 values for attribution only. The previous qualification
supplies the process-cut and injected-failure controls; clean reimport in
the timing runner is not a new crash test.

### The wait moved to sync or close

All 60 arms completed and verified exact live and retained bytes after
reimport. The early reply did not reduce the number of publications or
flushes. Both arena arms performed 200 publications and 400 guest flushes
with one client, or 400 publications and 800 flushes with two. These counts
include the warmups. Every timed call succeeded without a retry.

For dirty close, the full-loop throughput changed by less than 2% at both
client counts. With two clients, `pwrite` p95 fell from 5.98 to 1.51 ms and
close p95 rose from 0.13 to 4.59 ms. The two-client explicit-sync medians
favored the early reply in both runs, but it still missed the OpenZFS
throughput target. The first run also showed wide device-time variation.
The one-client median through explicit sync did not improve consistently.
Keep the early reply as experimental visibility behavior. It does not
remove publication work or meet the product performance target.

Both arena arms started with 2 live and 30 free grains. They ended with
2 live, 28 retired and 2 free grains out of 32. The OpenZFS datasets had
about 31.2 MiB available initially and 30.9–31.1 MiB after `zpool sync`
outside the timing window. The member lengths and guest disk matched.
Usable occupancy did not. The `sync=always` dirty-close arm also promises
more at WRITE return than the early-reply arm. These results do not
qualify matched-capacity performance or a power-loss contract.

Values are medians across the three rotating runs. The last two columns
retain each run's full-loop results. A dash means the operation was not
part of that timing window.

| Workload | Clients | Arm | MiB/s | Full p95 (ms) | WRITE p95 (ms) | Sync p95 (ms) | Close p95 (ms) | Runs MiB/s | Runs full p95 (ms) |
| --- | ---: | --- | ---: | ---: | ---: | ---: | ---: | --- | --- |
| sync | 1 | arena | 30.05 | 5.28 | 5.16 | 0.18 | — | 29.75, 30.05, 30.64 | 5.28, 5.34, 5.15 |
| sync | 1 | arena-live | 30.41 | 5.17 | 1.55 | 3.82 | — | 29.60, 30.41, 32.59 | 5.49, 5.17, 4.91 |
| sync | 1 | zfs | 40.05 | 3.56 | 0.07 | 3.49 | — | 37.57, 40.05, 42.60 | 4.85, 3.56, 3.22 |
| sync | 1 | zfs-sync | 38.16 | 4.03 | 4.02 | 0.02 | — | 36.89, 38.16, 39.96 | 4.79, 4.03, 3.64 |
| sync | 2 | arena | 37.78 | 7.69 | 7.22 | 2.49 | — | 34.67, 37.78, 38.17 | 8.60, 7.64, 7.69 |
| sync | 2 | arena-live | 42.85 | 6.61 | 1.67 | 5.27 | — | 42.85, 41.98, 47.67 | 6.61, 6.94, 5.96 |
| sync | 2 | zfs | 57.76 | 5.00 | 0.15 | 4.92 | — | 57.76, 62.67, 56.16 | 5.00, 4.57, 6.15 |
| sync | 2 | zfs-sync | 57.22 | 7.19 | 4.67 | 3.27 | — | 50.78, 57.22, 59.47 | 7.74, 7.19, 6.81 |
| close-sync | 1 | arena | 27.78 | 5.50 | 4.85 | 0.17 | 0.13 | 27.78, 27.37, 29.16 | 5.57, 5.50, 5.28 |
| close-sync | 1 | arena-live | 27.74 | 5.44 | 1.47 | 3.58 | 0.13 | 27.74, 27.58, 29.57 | 5.44, 5.74, 5.02 |
| close-sync | 1 | zfs | 38.20 | 4.28 | 0.08 | 4.21 | 0.01 | 37.31, 38.20, 38.70 | 4.92, 4.28, 3.88 |
| close-sync | 2 | arena | 37.46 | 7.88 | 6.71 | 2.35 | 0.15 | 37.46, 37.39, 37.86 | 8.11, 7.52, 7.88 |
| close-sync | 2 | arena-live | 46.39 | 6.28 | 1.41 | 4.76 | 0.12 | 38.39, 46.39, 47.70 | 11.25, 6.28, 6.08 |
| close-sync | 2 | zfs | 60.82 | 5.00 | 0.13 | 4.84 | 0.12 | 60.82, 62.92, 60.34 | 5.24, 4.61, 5.00 |
| dirty-close | 1 | arena | 29.84 | 5.08 | 4.60 | — | 0.13 | 29.84, 29.99, 27.85 | 5.08, 4.96, 5.49 |
| dirty-close | 1 | arena-live | 30.01 | 5.23 | 1.40 | — | 3.52 | 30.66, 30.01, 28.43 | 4.86, 5.23, 5.56 |
| dirty-close | 1 | zfs-sync | 39.89 | 3.98 | 3.94 | — | 0.01 | 39.89, 41.68, 38.05 | 4.33, 3.57, 3.98 |
| dirty-close | 2 | arena | 46.64 | 6.50 | 5.98 | — | 0.13 | 44.95, 46.64, 46.80 | 6.68, 6.42, 6.50 |
| dirty-close | 2 | arena-live | 47.13 | 6.20 | 1.51 | — | 4.59 | 47.33, 47.13, 47.02 | 6.20, 6.20, 6.28 |
| dirty-close | 2 | zfs-sync | 59.79 | 5.33 | 5.22 | — | 0.12 | 63.80, 59.19, 59.79 | 4.49, 5.76, 5.33 |

| Evidence | Revision or SHA-256 |
| --- | --- |
| Runner and corrected physical-grain census | `7f93aa75b4af60f3554ebd54eac27c9594a029fa` |
| 60-arm rerun, Linux `7.0.0-44-generic`, OpenZFS kernel `2.4.1-1ubuntu5.1` and CLI `2.2.2-0ubuntu9.5` | `a11f4888ba37e6257f81c9d16dfae76a100eb14c9d519f8f3773ac498235dabd` |
| First run, with only the occupancy census superseded | `80d3ee56dcaee220111d5a2e53e2c5fcb9813d594daac30747b1ac1fd06deb69` |
| Same optimized mount binary in both arena arms | `4d30683000b009d792c605ad173ceac75547f9e06c3146306af7a774a057d48f` |

## Bound the headroom comparison

Use `compare.py --compare-headroom` to test the held-descriptor WRITE +
explicit `fsync` loop with the default arena, early-reply arena, OpenZFS
`sync=standard`, and the separately reported OpenZFS `sync=always` control.
Keep the same 69.25 MiB file and backing for each arm. Give each of one or
two clients 32 warmup writes and 192 timed 128 KiB overwrites. Rotate arms
for three runs. Start timing after warmup and the headroom census. Keep
publication and filesystem backpressure in that window. Count device
flushes and arena publications across only the timed window in this mode.

Set the target to 28 grains (3.5 MiB), with a tolerance of two grains at
the start and end. For the arena, count selected free grains and retired
grains eligible under the retained generation, separately. A retired grain
still requires an authenticated free transition. The client calls are
drained at each census, so there is no outstanding read pin to count.
Expect two immediately free grains after warmup. Require actual reuse at
new births through the timed window. Keep the existing retirement and
control-page limits; do not make metadata capacity fungible with data headroom.

For OpenZFS, write deterministic incompressible filler after warmup and
outside the snapshot. Sync it and use the exact dataset `available`
value. Verify the filler, live files and retained bytes after reimport.
Do not set a quota or tune the guest. Keep any tolerance breach or failed
operation in the result. OpenZFS `available` and the arena's effective
headroom are proxies: matching them does not equalize immediate placement,
metadata reserve, occupancy fraction or allocation work. This pressure
control does not establish full product or close-contract parity.

### Low headroom changed the comparison

All 24 arms succeeded, including exact live, retained and filler bytes
on reimport. At both quiescent boundaries the default and early-reply
arena had two free grains. With one client, one retired grain was
retained and 27 were reclaimable. With two clients, two were retained and
26 were reclaimable. Effective headroom was 3.625 and 3.5 MiB,
respectively. Both arms reused physical addresses with newer births.
Each performed one publication and two guest flushes per timed overwrite.

The filled OpenZFS datasets had 3.56–3.66 MiB available across the
start and end censuses. This required about 27.3 MiB of committed filler;
about 35.6 MiB of pool-level space still reported free. Both arena arms
were faster than these filled OpenZFS arms. The early reply did not
reduce durable work. For one client the two arena arms had nearly the
same median throughput. For two clients the early-reply arm ran faster
in all three rotations.

The last two columns report each run's result. The first table uses
median throughput and median per-run p95. Flushes exclude warmups, fill,
export and the confirmation drain after timing.

| Clients | Arm | MiB/s | p95 (ms) | Runs MiB/s | Runs p95 (ms) | Guest flushes |
| ---: | --- | ---: | ---: | --- | --- | --- |
| 1 | arena | 20.36 | 8.32 | 17.60, 20.36, 32.57 | 11.07, 8.32, 4.27 | 384, 384, 384 |
| 1 | arena-live | 20.28 | 8.04 | 20.28, 19.58, 32.02 | 8.04, 9.02, 4.26 | 384, 384, 384 |
| 1 | OpenZFS standard, filled | 12.41 | 12.79 | 12.41, 9.00, 13.78 | 12.79, 18.36, 11.42 | 574, 574, 574 |
| 1 | OpenZFS always, filled | 10.05 | 16.12 | 10.05, 8.63, 14.56 | 16.12, 18.51, 10.79 | 574, 574, 574 |
| 2 | arena | 39.42 | 7.00 | 39.42, 38.40, 41.16 | 7.04, 7.00, 6.70 | 768, 768, 768 |
| 2 | arena-live | 47.45 | 5.82 | 47.45, 47.17, 49.93 | 5.82, 5.98, 5.57 | 768, 768, 768 |
| 2 | OpenZFS standard, filled | 20.18 | 18.07 | 22.48, 20.18, 19.73 | 17.09, 18.52, 18.07 | 748, 835, 831 |
| 2 | OpenZFS always, filled | 20.08 | 17.23 | 18.60, 20.08, 21.88 | 20.90, 17.23, 16.90 | 782, 836, 797 |

### Isolate the fill on OpenZFS

Run `compare.py --compare-zfs-fill` separately. Alternate two OpenZFS
`sync=standard` arms, one with the same filler and one without it. Keep
all other settings and the drained timing boundary. Require at least
eight times the 3.5 MiB target in the roomy arm, and the same two-grain
tolerance in the filled arm. The verification checks all 12 results.

| Clients | Arm | MiB/s | p95 (ms) | Runs MiB/s | Runs p95 (ms) | Guest flushes |
| ---: | --- | ---: | ---: | --- | --- | --- |
| 1 | OpenZFS standard, filled | 11.43 | 14.12 | 11.80, 11.43, 8.19 | 14.12, 14.08, 45.41 | 574, 574, 574 |
| 1 | OpenZFS standard, roomy | 34.32 | 4.81 | 36.52, 34.32, 28.65 | 4.49, 4.81, 6.93 | 192, 192, 192 |
| 2 | OpenZFS standard, filled | 17.63 | 19.95 | 17.63, 18.88, 17.23 | 19.73, 19.95, 22.50 | 784, 762, 793 |
| 2 | OpenZFS standard, roomy | 58.26 | 5.37 | 59.34, 54.09, 58.26 | 4.94, 5.85, 5.37 | 192, 192, 192 |

At two clients the fill changed median throughput from 58.26 to
17.63 MiB/s, and flush count rose from 192 to 762–793. At one client
throughput fell from 34.32 to 11.43 MiB/s. The added flushes occurred
inside the overwrite window after the setup drain. The control isolates
the filler intervention, not the OpenZFS code path responsible for its
cost. Matching a scalar headroom proxy with extra OpenZFS data does not
match retained content, tree occupancy, physical allocation, or the
pressure at which each filesystem must do additional work. Keep both
results. Use this fixture as a pressure control and require equal
logical fill and a capacity series before claiming comparative parity.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Pressure runner and predeclared conditions | `d1bfa97e2ce6dbb6f3958cc6ef4f32e80f8be83a` |
| OpenZFS fill control runner | `319fa625405a6a70f1a9ab0e24aa45c81c7b54e7` |
| 24 pressure arms on Linux `7.0.0-44-generic` | `154817445503517baa38baa13daf2ae23db317164a2c4ab51bc7f962e5560197` |
| 12 filled and roomy OpenZFS arms, same Linux and OpenZFS binaries | `4aeb234457c54ad30c18d870f6b95ed7c3a4c3f5945ba22b624f0488527c052b` |

## Sweep equal content across member capacities

Use `compare.py --compare-capacity` on 32, 64 and 256 arena grains.
At each point, give all arms the same file-member length and the same two
128 KiB live files and their retained predecessors. Do not write filler.
Compare the default arena, early-reply arena, and OpenZFS `sync=standard`.
The two arena arms share the same mount and host binaries. Compare one
and two clients across three rotated runs. Use 32 successful warmups then
192 timed writes and explicit file syncs per client. Record available
space, retained and reclaimable births, actual reuse, and device flushes
at the same quiescent boundaries. Reimport to verify exact bytes.

This selects no new publication or retirement policy. The 256-grain
case can encounter the 128-row retirement ceiling while free grains
remain: the existing writer folds retirement when the free-grain pool
is low. Preserve a refusal as a failed arm and report the quiescent
selected state where available. Do not score the successful prefix or
retry a refused request. Equal contents and member length still do not
imply equal allocator headroom; report the latter at every point.

### Retirement rows ran out before data grains

The first run completed every 32- and 64-grain arm. At 256 grains, all
12 arena arms refused an overwrite with `EAGAIN` after 128 successful
writes, including warmup. The selected graph still had 126 free grains
and 128 retired rows. The OpenZFS arms completed. There is no throughput
result for the refused arms.

The writer admitted for both data and retirement rows but folded an
eligible retirement only when free grains were scarce. The candidate
also folds at 126 selected retired rows, leaving two slots for pending
placements. This uses the existing verified retirement path. The fold
still cannot reclaim a retained or read-pinned birth, and a write cannot
use the grain retired by its own publication. The two selector barriers
and metadata charge stay unchanged.

The rerun completed all 54 arms with exact live and retained bytes after
reimport. At 256 grains, both arena modes ended with 128 free grains and
126 retired rows. The arena reused addresses under later births. This
fix prevents exhaustion on qualifying workloads; it does not yet recover
progress on a Pool that imports at the hard row limit with free grains,
or establish progress when no retirement is eligible.

The tables report medians across the three rotations and the individual
runs. Each completed arena overwrite still used one publication and two
guest flushes. Treat the noisy one-client results as diagnostic. In the
two-client largest row, OpenZFS still led at 46.04 MiB/s and 6.53 ms p95.
The default arena reached 27.69 MiB/s at 15.49 ms p95; early reply reached
36.12 MiB/s at 9.30 ms p95. End headroom was 31.5 MiB on the arena and
about 39 MiB on OpenZFS. Equal member length and content narrowed the
comparison without matching allocator geometry or device behavior.

| Grains | Clients | Arm | MiB/s | p95 (ms) | Runs MiB/s | Runs p95 (ms) | Guest flushes |
| ---: | ---: | --- | ---: | ---: | --- | --- | --- |
| 32 | 1 | arena | 15.40 | 13.88 | 8.90, 15.40, 19.72 | 35.89, 13.88, 8.45 | 384, 384, 384 |
| 32 | 1 | arena-live | 12.11 | 17.53 | 12.11, 6.25, 20.03 | 17.53, 53.20, 9.09 | 384, 384, 384 |
| 32 | 1 | OpenZFS standard | 18.52 | 10.80 | 16.12, 18.52, 24.00 | 15.07, 10.80, 7.09 | 192, 192, 192 |
| 32 | 2 | arena | 26.68 | 12.18 | 21.87, 28.87, 26.68 | 18.98, 10.49, 12.18 | 768, 768, 768 |
| 32 | 2 | arena-live | 35.40 | 8.97 | 33.48, 36.95, 35.40 | 10.16, 8.97, 8.86 | 768, 768, 768 |
| 32 | 2 | OpenZFS standard | 49.12 | 6.70 | 46.11, 54.65, 49.12 | 7.31, 5.43, 6.70 | 326, 192, 287 |
| 64 | 1 | arena | 18.34 | 10.08 | 15.99, 18.34, 19.09 | 12.75, 10.08, 9.21 | 384, 384, 384 |
| 64 | 1 | arena-live | 21.58 | 7.98 | 15.31, 21.85, 21.58 | 14.11, 7.87, 7.98 | 384, 384, 384 |
| 64 | 1 | OpenZFS standard | 22.10 | 10.08 | 23.99, 22.10, 19.13 | 8.64, 10.82, 10.08 | 192, 193, 192 |
| 64 | 2 | arena | 25.33 | 12.11 | 25.09, 25.33, 27.80 | 12.23, 12.11, 10.66 | 768, 768, 768 |
| 64 | 2 | arena-live | 30.88 | 9.80 | 30.88, 34.75, 27.31 | 9.80, 8.82, 14.77 | 768, 768, 768 |
| 64 | 2 | OpenZFS standard | 41.07 | 10.03 | 37.27, 49.65, 41.07 | 10.56, 6.62, 10.03 | 323, 316, 350 |
| 256 | 1 | arena | 9.22 | 32.75 | 12.20, 3.54, 9.22 | 16.92, 94.84, 32.75 | 384, 384, 384 |
| 256 | 1 | arena-live | 13.15 | 27.47 | 13.15, 5.18, 20.71 | 27.47, 84.48, 8.64 | 384, 384, 384 |
| 256 | 1 | OpenZFS standard | 3.95 | 95.92 | 20.24, 3.36, 3.95 | 9.48, 148.24, 95.92 | 192, 193, 198 |
| 256 | 2 | arena | 27.69 | 15.49 | 30.18, 21.95, 27.69 | 9.30, 15.49, 15.98 | 768, 768, 768 |
| 256 | 2 | arena-live | 36.12 | 9.30 | 36.12, 36.80, 35.97 | 9.21, 9.30, 9.74 | 768, 768, 768 |
| 256 | 2 | OpenZFS standard | 46.04 | 6.53 | 40.99, 57.26, 46.04 | 10.03, 4.89, 6.53 | 262, 192, 192 |

A focused regression writes through the row threshold, verifies exact
newer births and retained seed bytes, and reopens the same member. The
Rocq model checks that the pressure test can trigger with free grains and
that an eligible fold preserves two vacant row credits. It assumes an
eligible fold; it does not prove selection or protect an uncollected read
pin. Existing mounted pin, corruption, and process-cut cases cover the
unchanged authority paths.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Equal-content runner before row-pressure fix | `283b2ef6f2b37db0ef6b168b8108d6b83a05fc28` |
| Row-pressure fix | `a989668c1eab26234f0c81607db8f58f3419e926` |
| Mounted Linux baseline: 42 completed, 12 refused | `c77aef631ae2ef1964d46ad99f52363fdc66579294d6980706170884c431b812` |
| Mounted Linux rerun: all 54 completed | `2dd579165945a8b41f06bea4ced33d4f1b9dd81b8c192b23e9347364490f59a3` |
| 211 focused Rust checks passed, two ignored | `b0d2168745e027845424f279f8d21e772b74f9e8ffcbab585e46759dbab8d3da` |
| Rocq compile and kernel check; 14 closed results | `59c23790f64fd4e8dbbd1c6a8801a48f582933679e259fd935894ed47cdd8a60` |
| Default mounted regression; opt-in mounted regression | `7934e4cbfc9a78108fcf01632852ab5a08c365c31e5c3de7e395a68b5435684f`; `e72507d8146fcf6008a6394fd451959558a43f7a480ada6ed8ecf1df7ff3d5c9` |

### Reopen at the hard retirement-row limit

A fully populated retirement index used to block the first WRITE after
reopen even when data space remained. The owner now returns the waiting
buffer and the admission constraint together. The mount keeps that
buffer in its existing bounded queue. If retirement can open a row or
free a grain, the same publisher selects that exact retirement before
admitting the request. Data and row pressure can trigger this work;
metadata pressure alone cannot. A failed drain fences the owner and
returns `EIO` to the blocked writer. The same-inode and host-service
backpressure contracts are unchanged.

The fixture used the old FUSE owner to create four 256-grain members with
128 retired rows and 126 free grains. The previous row-fold candidate
still failed its first request with `EAGAIN`. With the fix, the request
stayed pending at the held retirement barrier. A disjoint read on the
same mount and a read and write on a second Pool completed while the
drain was held. On release the writer reused the selected-freed grain.
A witness-write failure returned `EIO` and recovery kept all 128 rows.
At a witness-only process cut, the old row survived. At the first normal
selector cut, the retirement survived but the waiting write did not.
Each reopen verified exact live and retained bytes.

All 54 arms in the equal-content rerun completed. The arena still
published once per timed overwrite on the ordinary path. At 256 grains
and two clients, the default arena reached 35.89 MiB/s at 8.91 ms p95;
early reply reached 39.33 MiB/s at 8.51 ms; OpenZFS standard reached
57.93 MiB/s at 5.13 ms. This rerun checks regressions in the ordinary
path; it does not qualify performance parity or a power-loss cut.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Admission and mount change | `2c03460623a9ca119d1efa82c7716012acc59513` |
| Prior-build failure | `89ae22c54785a4b828cb0ee6692ff6295e7f64b186c7bce3c546f4013896ce4b` |
| Four full-row mounted cases on Linux `7.0.0-44-generic` | `b49e5d01fd1af43d5c85ef6ad08728f787bfe18f64760acdc17bf3f7f5d87f88` |
| Default and early-reply mounted regressions | `7934e4cbfc9a78108fcf01632852ab5a08c365c31e5c3de7e395a68b5435684f`; `e72507d8146fcf6008a6394fd451959558a43f7a480ada6ed8ecf1df7ff3d5c9` |
| 211 focused Rust checks passed, two ignored | `ab567b87d39a1425ba7feda643bbea9e4eb26a84229897d55be938aad0ed3c44` |
| Equal-content 54-arm rerun | `9944ac8109d97c1e0fee69221736adbe980f7435159560590b4b0db43b7361e1` |

## Attribute ordered publication across capacities

Run `compare.py --trace-publication /absolute/path/publication.so` on the
same 32-, 64-, and 256-grain grids as the equal-content sweep. Build the
interposer with `cc -O2 -Wall -Wextra -Werror -shared -fPIC -o publication.so publication.c -ldl`.
The interposer times the existing mount binary's `arena-publish` thread
and logs to a private `/run` tmpfs. It adds neither member I/O nor a new
thread. It records from the publisher's first positioned read through
the final selector read. The parser accepts consecutive, non-overlapping
selected generations wholly inside the workload window and checks the
exact number of writes. It checks that each publication reads back every
staged page and one payload grain. The existing reimport oracle checks
live and retained bytes. Cold import, sync verification on the owner,
worker admission, and request-to-publisher handoff are outside this trace.

All 36 mounted arms completed and checked exact bytes. The two member
`fdatasync` calls dominated the measured publisher interval at every
capacity. The medians below are medians of the three per-run medians.
Each time is in milliseconds. Phase percentiles and medians are not
additive. The interposer perturbs timing; use the uninstrumented
comparison for throughput and latency gates.

| Grains | Clients | Arm | Publisher | Both barriers | Before first barrier | Between barriers | After second barrier | Prior metadata reads | Staged pages |
| ---: | ---: | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 32 | 1 | arena | 3.176 | 2.423 | 0.385 | 0.332 | 0.042 | 6 | 5 |
| 32 | 1 | arena-live | 3.176 | 2.446 | 0.384 | 0.327 | 0.042 | 6 | 5 |
| 32 | 2 | arena | 2.725 | 2.178 | 0.275 | 0.228 | 0.031 | 6 | 5 |
| 32 | 2 | arena-live | 2.633 | 2.033 | 0.287 | 0.256 | 0.031 | 6 | 5 |
| 64 | 1 | arena | 2.552 | 1.937 | 0.336 | 0.214 | 0.028 | 10 | 7 |
| 64 | 1 | arena-live | 2.538 | 1.884 | 0.331 | 0.213 | 0.028 | 10 | 7 |
| 64 | 2 | arena | 2.598 | 1.853 | 0.360 | 0.212 | 0.028 | 11 | 7 |
| 64 | 2 | arena-live | 2.542 | 1.888 | 0.363 | 0.220 | 0.028 | 11 | 7 |
| 256 | 1 | arena | 3.128 | 2.307 | 0.366 | 0.221 | 0.028 | 15 | 7 |
| 256 | 1 | arena-live | 3.171 | 2.491 | 0.366 | 0.211 | 0.028 | 15 | 7 |
| 256 | 2 | arena | 2.602 | 1.832 | 0.397 | 0.209 | 0.028 | 15 | 7 |
| 256 | 2 | arena-live | 2.551 | 1.877 | 0.391 | 0.209 | 0.028 | 15 | 7 |

At 256 grains and two clients, the default arm's publisher median was
2.602 ms. Its two barriers took 1.832 ms. Preparation through the first
barrier entry took 0.397 ms. The interval between barriers took 0.209 ms,
including staged-page and payload readback, verification, and the normal
selector writes. Final selector rereads took another 0.028 ms. The
skipped-barrier and ready-pair experiments already establish why neither
removing a barrier nor waiting for a second independently completed
request is the next default change. Broader commits need real work that
the caller already submitted, not a gather timer.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Unchanged runtime | `2c03460623a9ca119d1efa82c7716012acc59513` |
| Mount binary | `f7d7331d10a48f59dd4884b7d5ebba170e9c4c4c90a493f6bc973c28cd5f64a8` |
| Interposer binary | `720e1f03fec5241037aa19d7a60cb73031357796d1b82a36a4931c6ddbf832cc` |
| 36-arm phase transcript, Linux `7.0.0-44-generic` | `5525757ba1b2747d9ae1f662990867ac63d4d99843914a1e7c12a3041f302e13` |

## Check the aligned two-grain request on the FUSE wire

Linux `7.0.0-44-generic` on 4 KiB pages sent one 256 KiB FUSE WRITE for
both an aligned `pwrite` and an aligned `pwritev` with two 128 KiB vectors.
The private mount returned FUSE ABI 7.31, `FUSE_MAX_PAGES`,
`max_write=262144`, and `max_pages=64` in the actual INIT reply. The
128 KiB control returned `max_pages=32` and split each submission at
128 KiB, at offsets 0 and 131072. The wire log checks the request length,
payload length and offset. The memory mappings are page-aligned and
both calls use the existing FUSE direct-I/O path.

The wider negotiation probe still returns `EOPNOTSUPP` for a 256 KiB
request. The fixture checks unchanged selector copies, exact live data,
and exact retained predecessor bytes after reimport. The narrow control
successfully overwrites both halves of the same initialized file, then
calls `fsync` and verifies the exact new bytes after reimport. The
ordinary 128 KiB wire contract and default and early-reply mounted
regressions passed. No placement, sync, or publisher behavior changed.
This verifies request sizing for these aligned calls and this kernel;
it is not a two-grain commit or performance result.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Linux wide and narrow request transcript | `f25ccb06ada46ba1b52dc74280141552b40cd33d8dcdabed67048622e3e91e44` |
| Exact optimized QA mount binary | `e266eb2d15e86b1e86153d260490173e0f977edf852cabc04155b73b6ff0f735` |
| Exact optimized QA seed binary | `12a4665b26c31100884709afba242830c80b866055834f4bdeb79a7c23780945` |
| Focused Linux tests, 211 passed and two ignored | `0888d0ae5110c0406929b01f145a87c4ecfbe2e7e19b08bbd9a8d5d08a95d8db` |
| Default and early-reply mounted regressions | `7934e4cbfc9a78108fcf01632852ab5a08c365c31e5c3de7e395a68b5435684f`; `e72507d8146fcf6008a6394fd451959558a43f7a480ada6ed8ecf1df7ff3d5c9` |

## Publish both grains from one wide request

The opt-in arena funds two adjacent placements from one initialized file
under the existing two-slot limit. Both go through the host WRITE service.
The owner does not publish a prefix or expose a completed grain early. It
updates the inode version and timestamp once, verifies both placed grains,
and acknowledges the single request after both selector barriers. The
worst-case publisher work is 118 metadata pages: one inode edit, four edits
per grain, two edits per eligible fold, and one root. The two reservations
cover 128 pages and leave the existing 20-page control floor. Up to two
eligible folds repay two new retirement rows under pressure; a selected-free
destination never comes from its own fold.

Six mounted cases hold the publisher or second host write, cut the owner
at the witness or first normal copy, inject a short second write followed
by `EIO`, or corrupt the second body before verification. A witness-only
cut recovers both old grains. The first normal-copy cut recovers both new
grains. A short second write returns an error without advancing the selector;
a new request can reuse the released slots. Damage before verification
returns `EIO` and recovery keeps the old view. Disjoint reads and a second
Pool read and write progress while the first is held, using the same two host
services. The focused library test also holds an exact old read pin, checks
stale or split receipts, and verifies the inode revision after reopen.
These are process cuts, not power-loss tests.

### Complete 256 KiB write plus fsync

Use one client, 32 warmups, 192 aligned submissions, and three rotating
runs at each capacity. The narrow and wide arms use the same arena mount
binary and start with the same live and retained files as OpenZFS. The
application uses one 256 KiB `pwrite` and then `fsync` in every arm. The
narrow mount receives two separate FUSE requests. All 18 runs verified
exact live and retained bytes after reimport. Device flushes are counted
inside the timed workload. Arena selected generations are counted between
quiescent boundaries.

| Grains | Arm | Median MiB/s | Median p95 (ms) | Runs MiB/s | Runs p95 (ms) | Publications | Guest flushes |
| ---: | --- | ---: | ---: | --- | --- | ---: | ---: |
| 64 | Arena, fragmented | 28.95 | 10.35 | 28.95, 27.07, 31.86 | 10.35, 10.67, 8.82 | 384 | 768 |
| 64 | Arena, two grains | 44.23 | 6.51 | 44.23, 40.79, 50.11 | 6.51, 6.73, 5.67 | 192 | 384 |
| 64 | OpenZFS standard | 65.83 | 4.55 | 63.59, 65.83, 69.69 | 4.47, 4.67, 4.55 | — | 192 |
| 256 | Arena, fragmented | 21.48 | 14.50 | 21.33, 21.48, 28.08 | 14.50, 16.84, 10.87 | 384 | 768 |
| 256 | Arena, two grains | 36.01 | 8.89 | 15.06, 36.01, 44.53 | 46.51, 8.89, 6.31 | 192 | 384 |
| 256 | OpenZFS standard | 54.58 | 6.97 | 54.58, 43.12, 67.04 | 6.97, 8.54, 4.56 | — | 192 |

The candidate halves publications and device flushes relative to narrow
FUSE. It improves throughput and median p95 at both capacities, but it
still trails OpenZFS. The largest arena row had 31.375 MiB effective
headroom; the comparable OpenZFS datasets had about 39 MiB available.
That is closer than the small-grid arms, not equal geometry. The large
wide arm also varied from 15.06 to 44.53 MiB/s. Keep the candidate off
`master`; neither this workload nor the earlier per-grain sync workload
qualifies parity. The current carrier admits one wide write per Pool at
a time. The fixture verifies cross-Pool progress but does not measure
wide-write fairness or sustained multi-client throughput.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Exact optimized QA mount binary | `8b01968ec11d32276191fa99decabb3ad14a66690b153018a5240e35b777d22c` |
| Six mounted wide-write cases | `03380643f3b2558f37c5fa86f4a2e98d62f983ebab814241fa067e9ce2313ecb` |
| 18 comparison runs | `4bf927c719005fe8f799abfb3a87ee7188b349b340331cd153779737115a9c64` |
| Focused Linux tests, 212 passed and two ignored | `358a51cb5a298be486f97588f7857d3c468985c0def2ae6fbfe7d2fae0085b0c` |
| Rocq compile and kernel check; 17 closed results | `50a42f93a901ca30c1167e2e22f36739f962dc64ac817384ead7c2ae5cc11f2f` |

## Separate waiting bytes from active WRITE grants

The shared-budget carrier returned `EAGAIN` for the second WRITE in both
arrival orders, even though the files did not overlap. The separate-budget
experiment lets the Pool owner retain up to two waiting grain buffers
(256 KiB) without a media grant. It retains the existing two active
placement slots. Only the head of the queue may take the next slots;
a wide head takes both together. This does not add a per-mount executor
or change the host lanes, publisher or barriers. A full waiting budget
still returns `EAGAIN` rather than joining an unbounded queue.

The mounted test holds the first write before the witness. It confirms
that Linux sends the second WRITE to the owner, but the second payload
has not reached the member. Another Pool's READ and WRITE complete on
the same host services before the first Pool is released. After release,
both same-Pool writes succeed without retries and select exact bytes in
two publications. The baseline selects only the first write. Both arms
check retained bytes and a cold reimport, in both arrival orders.

The throughput test uses two same-Pool clients. One writes 256 KiB to
`alpha`; the other writes 128 KiB to `beta`. Each issues `pwrite` and
`fsync` for 32 warmups and 192 timed iterations. The comparison rotates
the admission-disabled baseline, candidate and OpenZFS for three runs
at each member capacity. All six disabled runs reported `EAGAIN` in
warmup; neither enabled arm retried. All twelve completed candidate and
OpenZFS runs verified exact bytes on reimport.

| Grains | Arm | Median MiB/s | p95 wide (ms) | p95 narrow (ms) | Publications | Guest flushes |
| ---: | --- | ---: | ---: | ---: | ---: | ---: |
| 64 | Arena, waiting budget | 41.68 | 10.00 | 10.15 | 384 | 768 |
| 64 | OpenZFS standard | 81.13 | 7.03 | 7.25 | — | 334–354 |
| 256 | Arena, waiting budget | 39.03 | 11.20 | 11.18 | 384 | 768 |
| 256 | OpenZFS standard | 77.17 | 5.54 | 5.90 | — | 202–330 |

Member lengths and file contents matched. Usable headroom differed:
31.25 MiB effective in the largest arena versus about 38.7 MiB available
in OpenZFS. Do not treat this as equal-headroom parity. The waiting
budget improves admission, not durable work per request. It does not
make same-Pool placement overlap while a pair uses both slots. Keep the
prototype off `master`. The next gate needs exact host credit and
custody for a two-grain submission when the second host post is busy,
unsent or uncertain. Local queue order is not host fairness.

| Evidence | SHA-256 |
| --- | --- |
| Optimized Linux mount binary | `2a4f788c72fcea6bbfe4a5570a1c596a69064a48e16ed9e340926ce28ef0defb` |
| Baseline and candidate mounted transcripts | `9861274108417511f24c76452424bbf6e229ea16234a2231be24233836ffd2e7`; `9e846f0377892feed9016f0ed2a12995b16ecbb763e78651c05ea2657cacd849` |
| Comparison transcript | `2df251c3d315c242a7c30db295b78e48a763c3144852cc8685dcbab45f994a54` |

## Fail between the two host WRITE posts

The Pool owner can reserve two placements without the host accepting
both. The host checks its own capacity on each packet. The mounted
fixture holds the first worker so the second post cannot pass by racing
its release. The test only interposes the named disposable processes.

| Second half | How the fixture establishes the outcome | Selected result |
| --- | --- | --- |
| Busy at the Pool cap | Two host WRITE workers, cap one; the first job holds the Pool's slot. The second receives a native Busy reply. Another Pool's WRITE still runs. | `EAGAIN` after the first job drains. The selector and live bytes stay old. |
| Busy at the host cap | Three host WRITE workers, cap two. Two other Pools each hold one job; the first half takes the last worker. The second receives a native Busy reply. | `EAGAIN` after the first job drains. The selector and live bytes stay old. A new wide write works once the jobs release their slots. |
| Definitely unsent | The test fails the second packet before the send syscall, after the first host job starts. | `EPIPE` after the first job drains. A new wide write can reuse the credits. |
| Uncertain result | The second job reaches the worker; the test drops the owner's result reception while both workers still hold custody. | `EIO` and owner fencing. Takeover fails with both jobs held and again after the first drains. After both drain, reimport sees the old view and both destinations as free. |

Both Busy cases leave the separate READ service available to the first
Pool and another Pool. All cases check exact live and retained bytes,
selector copies, and recovery. No case publishes a prefix, even when
both unselected bodies reach the member after the owner dies. The test
measures correctness, not fairness, host throughput, or power loss.
The focused build uses a libc-routed socket client so the test can
inject or observe exact packet outcomes. The host dispatcher and its
actual worker and custody code are unchanged. The six wide publication
and two mixed-admission mounted checks also pass with the ordinary mount
binary.

| Evidence | SHA-256 |
| --- | --- |
| Optimized instrumented mount binary | `8178475aebad0e503d690ba9f697594d4ada6091a4216c5f4f9ce4c0aa780243` |
| Ordinary host service binary | `2cc108cfd8d643aeda177526be1220be3e73df96f5492f71b8b41ae7b44e273c` |
| Four-case transcript, repeated byte-for-byte | `395927a33ae41c6bb79830bff48bbc9580dd08106aa0ecd04a2ba2caebb5c3df` |

## Admit the whole WRITE at the host

One packet carries two exact destination tickets and one sealed 256 KiB
buffer. The existing WRITE service charges one job and two grain credits.
The host and per-Pool WRITE byte limits each allow one extra grain above
their job caps. READ limits are unchanged. The worker verifies both
destinations and digests before touching the member, then places both
bodies sequentially under one import claim. The owner still verifies
both bodies and runs both barriers before acknowledging the write.

With two host workers and a per-Pool job cap of one, the pair completed
while another Pool held the other worker. With both workers held, the
request returned `EAGAIN` and neither destination changed. Killing the
owner after the first body reached the member prevented takeover until
the worker released custody; reimport then found the old view even
though both unselected bodies reached disk. The witness and first-normal
selector cuts, short second placement, damaged second body, and exact
retained bytes also passed. A focused test checks that a mismatched
second digest or invalid second destination leaves both locations intact.

The comparison used the same binary for the split and whole arms. Both
kept the same waiting budget, 32 warmups, and 192 timed `pwrite` plus
`fsync` calls per client. The first client writes 256 KiB; the optional
second writes 128 KiB to a different file. All 36 rotating runs passed
exact reimport checks. Member lengths and contents matched across arms;
usable headroom did not.

| Grains | Clients | Split MiB/s | Whole MiB/s | OpenZFS MiB/s | Split p95 (ms) | Whole p95 (ms) | OpenZFS p95 (ms) |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 64 | 1 | 54.32 | 51.92 | 77.00 | 5.04 | 5.22 | 3.86 |
| 64 | 2 | 48.00 | 46.51 | 94.97 | 8.78 | 8.82 | 6.01 |
| 256 | 1 | 46.64 | 46.33 | 69.70 | 6.36 | 6.73 | 4.79 |
| 256 | 2 | 44.21 | 43.60 | 81.23 | 10.06 | 10.23 | 5.94 |

Both TideFS arms performed two guest flushes per timed write. Whole
admission avoided partly admitted work under saturation but did not
improve steady throughput. These aggregate timings do not isolate the
cost of sequential body placement. Keep the candidate off `master`.
The mounted takeover case kills the owner; it does not simulate loss
of a whole-job terminal packet while the owner remains alive, or power loss.

| Evidence | SHA-256 |
| --- | --- |
| Optimized mount and host binaries | `fee775cf3c975094d21c6c75a7c6eac6fa4925ef8f7bf334941a33225af8b39e`; `c5f96ee43cf528478404a0d24185ee3587e8a34cd205fab6befac951bb39f1c9` |
| Nine mounted whole-request cases | `0cccf552797da1ff8c70f7598f7f8ac64897969b3171493c7b0b0fdd66b11220` |
| Focused Linux tests, 213 passed and two ignored | `9c196b3e5975538ccae7dc91458362dfe2b0e2f52a9639643bb473cbbe1c12b6` |
| Rocq compile and kernel check; 19 closed results | `81f586bfbd3f35f05ac2932a6cd4ef157b02ce0c30264f58f2f74067791cf9bf` |
| 36 paired runs | `06708c2b4faacd64cb2418ae6a4ac2700ce9a76be87fec28e39140c7e33cd32d` |

## Measure the cost of host body placement

The owner, the WRITE service, and the publisher record monotonic times
against the exact Pool and birth. The parser rejects missing, duplicate,
misordered, or wrong-Pool records. It groups the two births by their
shared publication. A separate interposer measures both durability
barriers. Neither diagnostic changes the worker count or durability
contract. Trace appends and clock reads add overhead, so these runs
attribute time; they are not a performance qualification.

All 24 runs completed and verified exact live and retained bytes on
reimport. There were 4,608 timed wide publications and 2,304 narrow
publications. Only 49 of 2,304 split wide publications overlapped at the
positioned body writes. The two calls in the whole job do not overlap.

At 256 grains and two clients, these values are medians of the three
run medians of wide requests, in milliseconds:

| Phase | Split posts | Whole job |
| --- | ---: | ---: |
| Owner hash, summed over host jobs | 0.200 | 0.182 |
| Owner memfd allocation, copy, and seal | 0.171 | 0.140 |
| Owner socket setup | 0.085 | 0.043 |
| Maximum packet-to-admission wait | 0.241 | 0.220 |
| Maximum admission-to-worker wait | 0.065 | 0.065 |
| First worker entry to first body write | 0.251 | 0.337 |
| First body write entry to last body write return | 0.294 | 0.058 |
| First send entry to last terminal result collection | 0.979 | 0.880 |
| Publisher interval | 3.131 | 3.092 |

These intervals overlap and should not be added. In the whole arm, the
median of the run means for the two barriers together was 2.098 ms per
publication, including the narrow client. Serial body placement is not
large enough in this fixture to justify requiring a second worker.
Keep the one-worker saturation advantage. Further work must reduce
shared durable work per application write rather than count worker
threads or compare these instrumented throughput numbers.

| Evidence | SHA-256 |
| --- | --- |
| Optimized instrumented mount and host binaries | `37c42cb5006e5b5ca4a053843965e13958880fda542d58e836cd11011125218b`; `962fde4b739209f5b1c50c4b3a61b10d13da8812e1d68fea0d1efb3d585d8603` |
| 24 run summaries with trace digests | `8329997911354567b3eb35af1fe940a92b0f32dd5495ac963beb31b3ae5726a8` |
| Focused Linux tests, 213 passed and two ignored | `6a0b6e424c0f2ad145e2109fb2bde00489c29f51c09842a81099ec638e557177` |

## Count wide and narrow writes that are already ready

The two-grant owner cannot hold a complete wide and narrow operation at
once. The probe allows one extra grant only for their combination. It
charges metadata, a retirement row, and a distinct data birth for each
grain, and folds retirement before the larger placement budget runs
short. The host worker count, waiting-byte budget, and two barriers stay
unchanged. The publisher still commits one application write at a time.
It never waits for a partner.

The trace counts an opportunity only when the publisher is idle and the
owner already has terminal receipts for both writes. The parser checks
that each counted event falls between terminal collection and the two
separate publications. Two clients repeatedly wrote 256 KiB and 128 KiB
to distinct inodes and called `fsync`. All 12 final arms completed and
checked exact live and retained bytes on reimport.

| Grains | Opportunities by probe run | Probe overwrite publications | Additional probe retirements |
| ---: | --- | ---: | ---: |
| 64 | 0, 10, 0 | 1,152 | 0 |
| 256 | 0, 9, 3 | 1,152 | 2 |

The control had no opportunities and 1,152 overwrite publications at
each capacity. Replacing two publications with one at every observed
opportunity would remove 22 of 2,304 overwrite publications, or 0.95%,
before pricing the grouped edit. This is a count for the recorded
schedules, not a bound for other clients or for an implementation that
changes the schedule. The probe changed placement overlap, so any
throughput difference between these instrumented runs is not a batching
result. The first probe revision retained the two-grant retirement
threshold; its six arms did not qualify. Only the corrected probe is
counted here. Do not implement mixed ready grouping for this workload.

| Evidence | SHA-256 |
| --- | --- |
| Optimized probe mount | `739a7e685af393b3125b31576539381fcd476917c5a33e220289d379cdc2d939` |
| 12 corrected run summaries | `b9f81d0808edf2025978488b42265e14ce994b9e23ce0c26f994586af659a6eb` |
| Focused Linux tests, 213 passed and two ignored | `503d22ab02d5abbdf098bd27267ee03c5fd224dc8e2c4c59ff44dbdf5fd2a08d` |
