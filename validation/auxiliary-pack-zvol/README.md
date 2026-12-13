# Warm auxiliary-pack reads against a zvol

Run in a disposable Linux QA guest with ublk, OpenZFS, Python 3, loop
devices, and ext4 backing. Use a pinned CLI and a new scratch directory
on that backing. Do not run alongside another ublk workload.

```sh
TIDEFS_TEST_ISOLATED_UBLK=1 unshare --mount --propagation private \
  python3 -I -u validation/auxiliary-pack-zvol/run.py \
  /absolute/path/to/tidefsctl CLI_SHA256 /absolute/path/to/new-scratch
```

The runner compares canonical ublk with packs, the same member without
packs, and a single-device zvol with 4 KiB volume blocks and compression
off. It writes and syncs identical seeded bytes before timing, warms the
entire 512 KiB working set before each batch, and verifies all 256 aligned
`O_DIRECT` reads at each of 4 KiB and 128 KiB. It rotates arm order over
three rounds. The pack arms must show at least the expected hits and zero
fallbacks after drain. Throughput includes data comparison; p95 measures
`preadv` only. The runner exports its own zpool and detaches its loop
device. Logs and scratch files remain in the supplied directory.

## Sustained comparison and pack lifecycle

Add `--samples 8192` to the comparison command to use longer batches.
The runner reports the time to attach, the time after attach until all
pack names appear, and the time to detach. Pack names can appear before
verification completes. The runner keeps a separate 500 ms settling
wait and verifies pack use by counting hits and checking for fallbacks
on detach. None of these lifecycle intervals is included in warm IOPS
or read p95.

Linux `7.0.0-44-generic`, six shared vCPUs, OpenZFS userspace `2.2.2`
and kernel module `2.4.1`; optimized Cargo CLI from `tidefs/tidefs@0842ae0af`
(SHA-256 `5f1aa140aa7a10b4e6a33ab18da462dd804c71cf5f2d51b9f383b29e5e085ac8`).
Three rotated trials checked 8,192 reads per arm and size, for 147,456
exact timed reads. Each pack arm reported 291,202 frame hits including
warm-up, with no fallbacks.

| Arm | Read | Trial IOPS | Trial p95 (ms) | Median IOPS / p95 (ms) |
| --- | ---: | --- | --- | ---: |
| zvol | 4 KiB | 7,710 / 12,344 / 7,803 | 0.159 / 0.092 / 0.146 | 7,803 / 0.146 |
| member | 4 KiB | 4,144 / 5,812 / 4,161 | 0.277 / 0.212 / 0.285 | 4,161 / 0.277 |
| pack | 4 KiB | 5,096 / 4,928 / 3,310 | 0.242 / 0.259 / 0.352 | 4,928 / 0.259 |
| zvol | 128 KiB | 4,577 / 6,370 / 4,514 | 0.202 / 0.148 / 0.191 | 4,577 / 0.191 |
| member | 128 KiB | 1,630 / 1,534 / 1,517 | 0.673 / 0.707 / 0.678 | 1,534 / 0.678 |
| pack | 128 KiB | 2,117 / 2,120 / 1,605 | 0.591 / 0.608 / 0.689 | 2,117 / 0.608 |

The pack reached 63% and 46% of zvol median throughput at 4 KiB and
128 KiB, respectively, with 1.78× and 3.18× its p95. The reference's
worst deviations from the median were 58% and 39% for throughput and
37% and 23% for p95. Guest CPU steal ranged from 0.9% to 14.6%.
This did not meet the 5% noise allowance or show OpenZFS parity.

The runner first observed all pack names 224–267 ms after attach.
Command-to-detach time was 165 ms rounded on both ublk arms; this
includes device teardown, not only pack retirement. A separate trace
with `--expect-root-pairs --expect-binding-pair` confirmed that at
128 KiB, packs lowered member preads from 38–39 to five and added
eight or nine pack preads. Both arms still checked the member root
pairs, catalog, and map. Damage in either binding sector fenced the
attachment before pack I/O; a fresh attachment after restoration read
exact bytes. These observations do not measure physical NVMe, cold
read performance, or lifecycle payback.

### Measure fresh-pack payback from attachment

A fresh auxiliary pack reduced caller wait in only one of four matched
pairs, even though each pack arm reported more than 62,000 frame hits
and zero pack fallbacks. Keep member service as the default. These runs
do not justify automatically building a pack for this workload.

On an isolated Linux QA guest, use the same pinned CLI and ext4 scratch
requirements as the warm comparison:

```sh
TIDEFS_TEST_ISOLATED_UBLK=1 unshare --mount --propagation private \
  python3 -I -B -u validation/auxiliary-pack-zvol/payback.py \
  /absolute/path/to/tidefsctl CLI_SHA256 /absolute/path/to/new-scratch
```

Each pair seeds and syncs an identical 512 KiB working set. Both arms
receive the same 2,048 aligned 128 KiB direct reads, scheduled 1.5 ms
apart from carrier readiness. The packed arm starts with an empty
auxiliary directory; neither arm deliberately warms the read path or
waits for the pack. The order alternates. The runner checks each read,
then measures clean detach and checks that no pack files remain. A
member-only reopen verifies the entire seeded working set after each pair.

| Pair | Caller wait saved by pack, windows 1 / 2 (ms) | Member p95, windows 1 / 2 (µs) | Pack p95, windows 1 / 2 (µs) | Attach-to-detach time saved (ms) |
| ---: | ---: | ---: | ---: | ---: |
| 1 | −37.91 / −66.12 | 578 / 563 | 680 / 671 | +0.17 |
| 2 | −21.98 / −17.77 | 679 / 632 | 672 / 662 | −20.57 |
| 3 | +59.42 / +40.00 | 696 / 675 | 596 / 613 | −0.06 |
| 4 | −46.93 / −30.57 | 583 / 605 | 641 / 638 | −0.04 |

Negative savings mean the pack added wait. Caller wait sums each read's
planned slot to completion; p95 uses the same interval. Only pair 3 had
lower wait and no p95 regression in both 1,024-request windows, even
before applying a positive margin or charging costs outside this reader.
All 16,384 timed reads returned exact bytes within their slots. The
pack arms each retired nine packs on clean detach, and guest CPU steal
was 0–0.16% over the measured lifecycle. Attach-to-detach time includes
the fixed offered schedule and is not added to the sum of caller wait.

The Linux `7.0.0-44-generic` runs used the optimized CLI built from
`tidefs/tidefs@9dced56f8` (SHA-256
`367e07937fd108a50e2a1a39b0448d2f49e3d94d208a70b3ec98ac2c8bf63eab`).
The raw response times remain in each arm's JSON. The summary SHA-256 is
`897ad671d1e76924cad50e73fc07a7598d1e6489ab02dfc6f7f8de264590eda7`.
Fresh packs are not proof of cold media: these runs do not reset the guest
page cache, identify the first request served from a pack, or measure
cost imposed on a competing reader or repair operation. They compare two
routes on the same TideFS build, not a durable tier move or a matched
OpenZFS or Ceph run.

#### Compare fresh packs with a reopened zvol

The fresh pack did not improve sustained reads over member-only ublk or
meet the OpenZFS gate on this 512 KiB working set. To reproduce, use the
same isolated Linux guest and ext4 scratch as the warm comparison:

```sh
TIDEFS_TEST_ISOLATED_UBLK=1 unshare --mount --propagation private \
  python3 -IBu validation/auxiliary-pack-zvol/fresh-zvol.py \
  /absolute/path/to/tidefsctl CLI_SHA256 /absolute/path/to/new-scratch
```

Each trial reads the same synced data in three ways: member-only ublk,
ublk with an empty pack directory, and a freshly imported OpenZFS zvol.
All six arm orders run once. Starting at device readiness, each arm
receives 2,048 aligned 128 KiB direct reads 1.5 ms apart, without an
explicit warm-up or a wait for pack creation. A separate sustained
phase measures 8,192 reads after the same warm-up pass; the pack arm
waits for its pack files before this phase. The runner records attach or
import time and detach or export time separately. It checks all read
bytes and independently reopens both carriers after timing.

Linux `7.0.0-44-generic`, four guest vCPUs and 4 GiB RAM, OpenZFS tools
`2.2.2-0ubuntu9.5` and module `2.4.1-1ubuntu5.1`. All three arms used the
same ext4 scratch disk: the canonical member and packs were regular
files; the zvol used a loop vdev with 4 KiB volume blocks, checksums on,
compression off and normal sync. The optimized CLI came from
`tidefs/tidefs@9b0822b2a`, SHA-256
`720d0c4d6f1f2e5c001414496d3524d882c989b20aa88d81c0944a0244c6780c`.

| Arm | Sustained IOPS by trial | Sustained read p95 by trial (ms) | Median IOPS / p95 | Median paced caller wait (ms, summed over all 2,048 reads) |
| --- | --- | --- | --- | ---: |
| Member only | 1,714 / 1,693 / 1,575 / 1,677 / 1,578 / 1,664 | 0.639 / 0.639 / 0.800 / 0.681 / 0.838 / 0.669 | 1,671 / 0.675 ms | 1,741 |
| Fresh pack | 1,609 / 1,641 / 1,630 / 1,575 / 1,671 / 1,658 | 0.683 / 0.654 / 0.675 / 0.728 / 0.684 / 0.694 | 1,636 / 0.683 ms | 1,821 |
| Reopened zvol | 3,821 / 3,795 / 3,813 / 3,466 / 3,832 / 3,581 | 0.314 / 0.307 / 0.326 / 0.356 / 0.351 / 0.369 | 3,804 / 0.338 ms | 1,126 |

All 184,320 measured reads were exact. The pack arms recorded more than
335,000 frame hits each and no pack fallbacks. Only one of six trials
with a pack lowered both caller wait and p95 in both paced windows
versus the member-only arm. The pack reached 43% of zvol sustained
throughput at 2.02× its p95. The reference deviated up to 8.9% in
throughput and 9.2% in p95, above the 5% allowance, despite guest CPU
steal staying below 0.12%. The zvol import alone took a median 3.246 s;
that time is not included in caller wait or throughput. These results
do not justify automatic pack creation or establish physical NVMe,
cold-media, or Ceph performance. Full console SHA-256:
`1e20c7ffe2a793d46d58f376720757a627d006b691f39001d11dc956dea43420`.

#### Attribute the I/O a fresh pack leaves on the read path

The fresh-pack trace cut serving-thread positioned reads from about 38.5
to 13.5 per 128 KiB request. It did not remove the root and metadata
reads, and the total bytes returned by member and pack reads rose from
166 to 178 KiB per request. This is a separate syscall trace, not a
latency result or a count of physical media reads.

To reproduce, use the same pinned CLI and isolated Linux setup as the
[untraced trial](#measure-fresh-pack-payback-from-attachment):

```sh
TIDEFS_TEST_ISOLATED_UBLK=1 unshare --mount --propagation private \
  python3 -I -B -u validation/auxiliary-pack-zvol/payback-io.py \
  /absolute/path/to/tidefsctl CLI_SHA256 /absolute/path/to/new-scratch
```

Two pairs with opposite arm order completed 8,192 exact requests at the
same 1.5 ms offered spacing. The runner did not deliberately warm either
arm or wait for packs. In both packed arms, the first serving-thread
read from a pack occurred on request 54; requests 1–53 read no pack.
The carrier reported zero pack fallbacks in both runs. A read served
from the member before the pack is ready is not a recorded fallback.

| Mean per request, last 1,024 requests of each arm | Member only | Pack |
| --- | ---: | ---: |
| Member root reads | 2 | 2 |
| Member arena reads | 36.50 | 3 |
| Pack reads starting at offset zero | 0 | 3 |
| Other pack reads | 0 | 5.49–5.53 |
| Total read bytes (KiB) | 166.00–166.02 | 178.00–178.02 |

A read starting at zero can include both the pack header and first body
frame. Across each complete packed attachment, the builder thread read
131 member frames, wrote and reread 560 KiB of pack data and headers,
and synced nine anonymous pack files. The trace also recorded normal
member writes and syncs outside request intervals; these were not
counted as read-path I/O. It does not account for directory syncs,
physical writes, or work on unclassified descriptors.

The existing binding-fault fixture confirmed that the three later
member arena calls include one combined binding read. Damage to either
binding sector fenced the attachment before pack I/O; after restoration,
a fresh attachment read exact bytes. This supports preserving the root
and binding checks, not treating a pack hit as authority. Focus any
follow-up on removing repeated work while still checking the current
root and exact referenced bytes. Do not spend copy or placement credit
based on the lower syscall count alone.

Linux `7.0.0-44-generic`, `strace` 6.8, CLI from `tidefs/tidefs@9dced56f8`
with the same digest as the untraced trial. The trace summary SHA-256 is
`1df714131c1a7d8e896203273be5ad061351d1e4382d7501149729d5246c41e4`;
the separate binding-fault control is
`3f06609de35c004139c680b7cfe805eedb99854c815b0ede98e0b5f523c2adaf`.
Timing and CPU payback remain unqualified by these traced runs.

### Compare bounded member body reads

Reading adjacent canonical member frames together improved warm 128 KiB
reads in every matched pair, but did not meet the OpenZFS target. Keep
this candidate on `experiment/canonical-member-body-span` at
`tidefs/tidefs@8d590a71e`; it is not on `master`.

The candidate is limited to the member-only append-only ublk path. It
reads three to eight consecutive, named frames into at most 32 KiB of
request-local scratch. It checks the current root and binding before using
the map, then verifies each frame against its own reference. Gaps end a
span. A short read, I/O error, or failed frame check discards the span and
uses exact single-frame reads. No pack routing or replayable member
behavior changed.

A traced 128 KiB request dropped from 38 to 10 member reads, with the
same 167,936 bytes read. The 4 KiB sample stayed at six reads and 36,864
bytes. Injected short and `EIO` spans still returned exact bytes. Both
builds refused a damaged interior frame and stayed fenced after it was
restored. A fresh attachment recovered exact data. The focused member
suite passed 53 tests, and Rocq checked the span bound, frame verification,
and exact fallback in `proofs/live-packs/MemberBodySpan.v`.

On Linux `7.0.0-44-generic`, the runner rotated the two TideFS builds and
an OpenZFS zvol through three rounds. Each batch verified 4,096 aligned
`O_DIRECT` reads at each request size, for 73,728 exact timed reads. Both
carriers used the same synced 512 KiB working set and warmed it before
measurement. The zvol used 4 KiB volume blocks, checksums on, compression
off, and `sync=standard` (OpenZFS userspace `2.2.2-0ubuntu9.5`, module
`2.4.1-1ubuntu5.1`). Each cell gives IOPS and p95 in milliseconds. Use
these results for this warm, single-device read workload only.

| Request | Arm | Round 1 | Round 2 | Round 3 | Median |
| --- | --- | ---: | ---: | ---: | ---: |
| 4 KiB | Control | 6,247 / 0.1779 | 6,298 / 0.1796 | 6,535 / 0.1653 | 6,298 / 0.1779 |
| 4 KiB | Span | 6,339 / 0.1797 | 6,438 / 0.1720 | 6,596 / 0.1639 | 6,438 / 0.1720 |
| 4 KiB | zvol | 13,535 / 0.0847 | 14,098 / 0.0778 | 14,690 / 0.0701 | 14,098 / 0.0778 |
| 128 KiB | Control | 2,250 / 0.4710 | 2,187 / 0.4676 | 2,236 / 0.4604 | 2,236 / 0.4676 |
| 128 KiB | Span | 2,907 / 0.3361 | 2,666 / 0.4204 | 2,884 / 0.3370 | 2,884 / 0.3370 |
| 128 KiB | zvol | 6,956 / 0.1219 | 6,689 / 0.1365 | 7,122 / 0.1162 | 6,956 / 0.1219 |

At 128 KiB the candidate improved median throughput by 29% and reduced
p95 by 28% against the unchanged TideFS control. It still reached only
41% of zvol throughput at 2.76× its p95. Zvol p95 spread exceeded the 5%
noise allowance at both sizes (9.9% and 12.0%); the gap was substantially
larger than the spread. The small 4 KiB differences do not establish an
improvement. This does not qualify a larger cache, tier movement, or a
write-path change.

To reproduce, build the candidate and its control
`tidefs/tidefs@cbe458a75` with Cargo release profile and `tidefsctl`'s
`block-volume` feature. Compile `member-span.c` from the experiment
branch as a shared library. Run on a disposable Linux guest with idle
ublk, OpenZFS, and ext4 scratch, using the existing fixture requirements:

```sh
cc -O2 -Wall -Wextra -Werror -fPIC -shared member-span.c -ldl -o fault.so
TIDEFS_TEST_ISOLATED_UBLK=1 unshare --mount --propagation private \
  python3 -I -B -u member-span.py \
  /absolute/path/to/control /absolute/path/to/candidate \
  /absolute/path/to/fault.so /absolute/path/to/new-scratch
```

| Artifact | SHA-256 |
| --- | --- |
| Control CLI | `4233feb03c723ce9c3b7d74715d7584b4649b6b3ffe45193e2e62fa059d950e1` |
| Candidate CLI | `c6f544caeb62b725bd910c71ba56a089b9c003e2ea6da59b6ad50858d5e4d1c1` |
| Matched run | `5534b24792cef4059b2fe4fe873ec7c50238f0554ba2cf206dcc250ac8de7d9e` |

#### Separate backend time after batching member reads

Batching shortened the backend call in all three pairs. The span build
still spent about 115 µs per request outside the backend, while the
number of frame-verifier calls stayed unchanged. The trace does not
establish how much uninstrumented CPU time verification takes.

The runner uses the two TideFS binaries from the bounded-read comparison.
It traces the client syscall and the server's backend entry and exit in
a private Linux tracefs instance. A separate pass also brackets each
call to `tidefs_canonical_frame::verify`. The two traced passes alternate
order, and each has an untraced batch before and after it. Use a disposable
Linux guest with idle ublk, ext4 scratch, and tracefs with syscall events
and uprobes. The executables need their symbols and matching virtual and
file offsets in executable segments. Run as root in a private mount
namespace:

```sh
TIDEFS_TEST_ISOLATED_UBLK=1 unshare --mount --propagation private \
  python3 -I -B -u validation/auxiliary-pack-zvol/span-phases.py \
  /absolute/path/to/control /absolute/path/to/candidate \
  /absolute/path/to/new-scratch --samples 1024 --trials 3
```

On Linux `7.0.0-44-generic`, the runner checked 36,864 warm 128 KiB direct
reads, including 12,288 traced requests, with exact bytes in every reply.
Each traced request made one backend call. The table shows medians of the
three batch means in µs per request. Column medians need not sum to the
median total.

| Backend-only probe | Client syscall | Before backend | Inside backend | After backend | Outside backend total |
| --- | ---: | ---: | ---: | ---: | ---: |
| Unchanged member | 405.9 | 49.8 | 247.5 | 102.0 | 151.8 |
| Bounded span | 318.4 | 47.7 | 203.7 | 67.0 | 114.7 |

Across the pairs, the span saved 74–104 µs of client syscall time and
35–71 µs inside the backend. Before and after the backend include kernel
work, scheduling, and handoff; the trace does not isolate those costs.
There was no observed server switch-out inside the backend in these six
backend-only batches. That does not measure guest steal or time outside
the backend. The backend-only probe reduced throughput by 4–12% versus
its untraced neighbors.

Both builds averaged 37.487 calls to the named verifier per request in the
separate pass. Those calls include metadata and data; root-sector checks
and any verifier work outside the named function are not counted. Adding
per-call probes reduced throughput by 30–38%. Do not subtract these
instrumented times from the backend-only measurement or use them to
justify a wider span or cached verification. Use a low-overhead CPU
sample to rank verifier work and a separate carrier probe to split the
remaining dispatch and completion time. The runtime and cache policy
remain unchanged. This is not a new zvol comparison.

The summary SHA-256 is
`dc1ca8af32d47d3feb2346546e9d12ce97a554be8ff5794847864a42b4310e6a`.

#### Split the carrier time around the backend

In the saved span build, the kernel-slot write took about 15 µs of the
126 µs outside the backend. The two larger intervals were client entry
to the fetch completion (45 µs) and commit submission to client return
(43 µs). Eliminating the slot-write syscall alone would not remove either
interval. Keep the existing payload and completion checks.

This separate run uses the same member-only TideFS binaries and warm
128 KiB workload as the [backend trace](#separate-backend-time-after-batching-member-reads).
It joins the exact data-queue descriptor and slot offset to the queue tag,
then matches that tag and ring to the request's fetch completion and
`COMMIT_AND_FETCH_REQ` submission. The completion event marks the fetch
that supplies this request, not completion of this request's read. The
runner requires one complete slot write, an ordered trace, and exact
client bytes. It does not instrument the verifier. On an isolated Linux
QA guest with ublk and tracefs, run:

```sh
TIDEFS_TEST_ISOLATED_UBLK=1 unshare --mount --propagation private \
  python3 -I -B -u validation/auxiliary-pack-zvol/span-carrier.py \
  /absolute/path/to/control /absolute/path/to/candidate \
  /absolute/path/to/new-scratch --samples 1024 --trials 3
```

On Linux `7.0.0-44-generic`, six batches checked 6,144 exact traced
requests and another 12,288 untraced reads before and after the probes.
These are medians of batch means in µs per request. Column medians need
not sum to the median total.

| Interval | Unchanged member | Bounded span |
| --- | ---: | ---: |
| Client entry to fetch completion event | 44.2 | 45.1 |
| Fetch completion event to backend entry | 6.4 | 6.6 |
| Backend | 249.3 | 207.2 |
| Backend exit to slot-write entry | 15.9 | 13.0 |
| Slot-write syscall | 17.9 | 15.3 |
| Slot-write return to commit submission | 3.1 | 3.1 |
| Commit submission to client return | 63.2 | 43.2 |
| Total outside the backend | 150.4 | 125.7 |

Across three pairs, the span saved 41–45 µs inside the backend. The
commit-to-return window was 14–20 µs shorter even though the span did
not change the carrier. Do not assign that difference to faster kernel
completion: the window includes submission processing, scheduling,
completion, and client return. The probe reduced throughput by 4–11%
versus its untraced neighbors. These numbers do not separate kernel CPU
from wakeup delay, compare with a zvol, or qualify a carrier change.

For this workload, prioritize a matched handoff comparison or
low-overhead backend CPU sampling before moving to a new slot-transfer
mechanism. The evidence does not justify removing verification or
increasing the span. No runtime or cache policy changed. The summary
SHA-256 is `0c8d7cc28ad9d0e55eebf5f0a1e49e10672541715ad5fd03ac724bf51a03fe0b`.

#### Share one guest CPU for the serial span handoff

Sharing a guest vCPU improved untraced throughput by 11–28% across eight
matched pairs on the saved span build. Most of the time saved in the
separate trace fell outside the backend. This is a serial, warm read
result, not a default affinity policy.

Use the [saved span binary](#compare-bounded-member-body-reads) and the
same isolated tracefs setup as the [carrier trace](#split-the-carrier-time-around-the-backend).
Pass two allowed CPUs on different guest cores:

```sh
TIDEFS_TEST_ISOLATED_UBLK=1 unshare --mount --propagation private \
  python3 -I -B -u validation/auxiliary-pack-zvol/span-affinity.py \
  /absolute/path/to/candidate \
  c6f544caeb62b725bd910c71ba56a089b9c003e2ea6da59b6ad50858d5e4d1c1 \
  /absolute/path/to/new-scratch --cpus 2 4 --samples 2048
```

The runner keeps the carrier CPU fixed within each pair. It switches
only the client's affinity and alternates both the carrier CPU and the
order of the placements. A separate traced batch sits between two
untraced batches at each placement. The runner checks the client and
carrier task masks and verifies exact bytes. It does not set kernel-worker
or host affinity.

On Linux `7.0.0-44-generic`, the two CPU pairs completed 98,304 exact
warm 128 KiB reads, of which 32,768 were traced. Untraced columns show
medians of batch IOPS and p95. Trace columns show medians of batch mean
intervals, in µs per request.

| Guest vCPUs | Placement | Untraced IOPS | Untraced p95 (ms) | Entry to fetch | Backend | Commit to return | Total outside backend |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 2/4 | Same | 3,151 | 0.315 | 22.4 | 209.0 | 16.6 | 81.4 |
| 2/4 | Split | 2,606 | 0.508 | 47.0 | 228.8 | 47.1 | 134.5 |
| 1/3 | Same | 3,155 | 0.319 | 22.4 | 210.1 | 16.6 | 82.5 |
| 1/3 | Split | 2,650 | 0.379 | 46.6 | 210.3 | 43.4 | 128.9 |

Same-vCPU placement saved 33–57 µs outside the backend in each traced
pair. Backend time ranged from 8 µs slower to 33 µs faster; the other
intervals explain most of the measured difference in every pair. The
probe changed throughput by −13% to +4% versus the mean of its untraced
neighbors. The guest-wide steal counter reached 0.3%; neither it nor the
trace distinguishes wakeups, locality, and hypervisor effects.

Do not adopt pinning from this measurement alone. It does not test
competing ready requests, aggregate worker capacity, physical CPU
topology, or a matched OpenZFS zvol. No runtime, authority, or cache
policy changed. The summary SHA-256 is
`a35bfae64b657afe975af09371e679c9d1bc85b36cee648f818b7d4cfe1c94be`.

#### Share one guest CPU under independent read load

With a continuously ready peer, sharing the carrier vCPU reduced the
foreground reader's p95 by 2–17% across eight matched pairs, but reduced
aggregate bandwidth by 0.5–9.8% in every pair. Keep the affinity default
unchanged: the two placements favor different workloads.

Use the [saved span binary](#compare-bounded-member-body-reads) on an
isolated Linux ublk guest with ext4 scratch. The runner attaches two
separate canonical members. Both carriers and the peer client stay on
one vCPU. Only the foreground client moves between that vCPU and a
second guest core. The foreground offers one 4 KiB read every 500 µs;
the busy peer issues serial 128 KiB reads without pacing. Both working
sets are warm. In the idle control, both devices stay attached but only
the foreground has work. Repeat with `--cpus 1 3` for the other pair:

```sh
TIDEFS_TEST_ISOLATED_UBLK=1 unshare --mount --propagation private \
  python3 -I -B -u validation/auxiliary-pack-zvol/span-busy-affinity.py \
  /absolute/path/to/candidate \
  c6f544caeb62b725bd910c71ba56a089b9c003e2ea6da59b6ad50858d5e4d1c1 \
  /absolute/path/to/new-scratch --cpus 2 4 --slots 4096
```

On Linux `7.0.0-44-generic`, all 131,072 foreground reads and 96,224
peer reads returned exact bytes. The peer ran before, during, and after
the foreground offer window. Aggregate bandwidth counts exact replies
from both readers during that same fixed window, not setup or drain.
Each foreground batch completed all 4,096 reads within the window, but
some reads took longer than their own 500 µs slot. The table shows
medians across four batches per case. Foreground p95 measures the time
from the scheduled offer to completion, including client dispatch.

| Guest vCPUs | Peer | Foreground client | Foreground p95 (ms) | Late reads per 4,096 | Aggregate MiB/s |
| --- | --- | --- | ---: | ---: | ---: |
| 2/4 | Idle | Same | 0.245 | 0 | 7.8 |
| 2/4 | Idle | Split | 0.270 | 0 | 7.8 |
| 2/4 | Busy | Same | 0.471 | 127.5 | 277.2 |
| 2/4 | Busy | Split | 0.546 | 342.5 | 294.8 |
| 1/3 | Idle | Same | 0.246 | 0.5 | 7.8 |
| 1/3 | Idle | Split | 0.270 | 3 | 7.8 |
| 1/3 | Busy | Same | 0.470 | 123.5 | 280.4 |
| 1/3 | Busy | Split | 0.531 | 336.5 | 292.2 |

Same-vCPU placement still missed individual deadlines under load, and
one pair had more misses despite a lower p95. Use both a foreground
latency objective and a background throughput floor to judge a shared
worker policy. This test does not compare OpenZFS or Ceph, characterize
physical CPUs, or establish that a different worker assignment would
meet either objective. The summary SHA-256 is
`f7fd8d725e77c625673b865153d79d8c17cf98ac4903d19c004540aa6ba1a1f4`.

## Sample warm server CPU

On isolated Linux ublk QA, use this diagnostic with `bpftrace`, `readelf`,
`addr2line` and a pinned, unstripped CLI. It samples the canonical ublk
server's main thread. The pack worker and other threads are counted
separately. Use a fresh scratch directory on ext4.

```sh
TIDEFS_TEST_ISOLATED_UBLK=1 unshare --mount --propagation private \
  python3 -I -B -u validation/auxiliary-pack-zvol/profile.py \
  /absolute/path/to/tidefsctl CLI_SHA256 /absolute/path/to/new-scratch
```

The runner seeds one member and reattaches it for each arm. It alternates
member-only and packed reads, with and without sampling. It checks every
reply and requires the packed runs to hit on every expected frame. It keeps
raw samples and resolves CLI addresses against the sampled process's
executable mapping. Unresolved samples stay in the denominator.

On Linux `7.0.0-44-generic`, the optimized CLI from `tidefs/tidefs@7a0f41c75`
completed 262,144 exact timed reads in two trials. These are counts of
main-thread userspace samples across both trials, not elapsed times:

| Request | Arm | Userspace samples | BLAKE3 | Named pack functions |
| ---: | --- | ---: | ---: | ---: |
| 4 KiB | Member only | 1,195 | 612 (51%) | 0 |
| 4 KiB | Packed | 1,702 | 805 (47%) | 78 (5%) |
| 128 KiB | Member only | 6,003 | 3,484 (58%) | 0 |
| 128 KiB | Packed | 4,459 | 2,809 (63%) | 207 (5%) |

BLAKE3 was the largest named userspace cost in both arms. The profile does
not split hash samples by caller: hashes invoked by pack code can also
appear there. It does not measure off-CPU wait or physical I/O. CPU steal
varied from 3% to 27%, so use the samples to choose where to investigate,
not to compare throughput or claim OpenZFS parity.

## Count hashes by input on warm reads

Run the diagnostic below on isolated x86-64 Linux ublk QA with `bpftrace`,
`nm` and the unstripped CLI from `tidefs/tidefs@7a0f41c75`. The probe uses
the Rust calling convention of that ELF. Before using a different build,
check that the input slice still arrives in the same registers.

```sh
TIDEFS_TEST_ISOLATED_UBLK=1 unshare --mount --propagation private \
  python3 -I -B -u validation/auxiliary-pack-zvol/hash-calls.py \
  /absolute/path/to/tidefsctl \
  32ea3ab349c59c85b5d4a0644b2cd6395ff51d74f523e64769e8ad2e48ebaa1c \
  /absolute/path/to/new-scratch
```

The probe counts calls to `blake3::hash` on the carrier's main thread. It
classifies each input by size and wire tag, not by where a sample lands
inside BLAKE3. It also checks for calls to `Hasher::finalize`, which would
indicate separate streaming work that these counts don't cover. The runner
verifies every reply and checks that each expected packed frame was a hit.

On Linux `7.0.0-44-generic` and `bpftrace` 0.20.2, all 192 measured reads
returned exact bytes. No unclassified inputs or streaming finalizations
were observed. Counts are per request over the three sampled offsets:

| Request | Arm | Root sectors | Topology | Catalog | Volume index and map | Data frames | Pack headers |
| ---: | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 4 KiB | Member only | 4 | 4 | 1 | 2 | 2 | 0 |
| 4 KiB | Packed | 4 | 4 | 1 | 2 | 2 | 1 |
| 128 KiB | Member only | 4 | 4 | 1 | 3 | 33–34 | 0 |
| 128 KiB | Packed | 4 | 4 | 1 | 3 | 33–34 | 3 |

The four topology hashes each cover 65 bytes derived from the same held
member identity. They are separate from the four 4,064-byte root-sector
hashes. The frame counts explain why fewer member reads do not imply less
hashing: packed data still has to match its authenticated frame reference.
This diagnostic counts hash inputs, not time spent hashing. It does not
measure latency or qualify cache policy.

### Topology digest reuse did not improve both read sizes

The experiment at `tidefs/tidefs@8ec0ad8f1` derives the expected
topology digest from the held identity once for an append-only root scan.
It does not reuse any root-sector checksum. The Linux ublk probe recorded
192 exact reads per build, with and without packs. The candidate reduced
topology hashes from four to one per request, without changing any other
hash count. Both builds refused a sector with an altered topology field
and a valid checksum before reading bindings or packs. Restoring the
sector did not revive the fenced attachment; a new attachment returned
exact bytes. A short combined root read also fell back to exact sector
reads on the candidate.

The optimized candidate (`tidefs/tidefs@4b0fc738f`) and control
(`tidefs/tidefs@98825692b`) used the same `run.py --control` fixture
on Linux `7.0.0-44-generic`. Four rotating trials per arm and size
completed 8,192 exact warm reads per batch. All packed arms had the
expected 291,202 frame hits per trial including warmup, with no fallbacks.
Guest CPU steal ranged from 2.8% to 9.3%.

| Request | Arm | Trial IOPS | Trial p95 (ms) | Median IOPS / p95 (ms) |
| ---: | --- | --- | --- | --- |
| 4 KiB | Control pack | 4407 / 3653 / 3872 / 3676 | 0.279 / 0.329 / 0.311 / 0.328 | 3774 / 0.319 |
| 4 KiB | Candidate pack | 4449 / 3619 / 3876 / 3552 | 0.281 / 0.334 / 0.316 / 0.334 | 3748 / 0.325 |
| 4 KiB | Candidate member | 4633 / 4421 / 4686 / 4373 | 0.269 / 0.271 / 0.266 / 0.271 | 4527 / 0.270 |
| 4 KiB | OpenZFS zvol | 10573 / 9091 / 9814 / 9184 | 0.109 / 0.129 / 0.121 / 0.137 | 9499 / 0.125 |
| 128 KiB | Control pack | 1970 / 1707 / 1683 / 1745 | 0.625 / 0.692 / 0.702 / 0.691 | 1726 / 0.692 |
| 128 KiB | Candidate pack | 1904 / 1791 / 1712 / 1776 | 0.646 / 0.689 / 0.699 / 0.688 | 1783 / 0.689 |
| 128 KiB | Candidate member | 1797 / 1853 / 1797 / 1771 | 0.667 / 0.653 / 0.654 / 0.669 | 1797 / 0.660 |
| 128 KiB | OpenZFS zvol | 5491 / 4869 / 5161 / 4736 | 0.178 / 0.199 / 0.182 / 0.203 | 5015 / 0.190 |

The small packed median differences did not establish a repeatable gain.
The runtime patch remains on `experiment/canonical-root-topology-once`,
not `master`. The OpenZFS gate remains unmet.

### Compare exact-image verification

The experiment at `tidefs/tidefs@a0dff93cd` keeps up to 256 verified
4 KiB frame images per attachment. It still reads the current pack and checks
the root, live map, and pinned pack header. It skips a body hash only when
the complete fresh frame and its expected reference match a verified image.
It does not serve data from the image. Both builds fell back to the member
for exactly one damaged frame inside a pack span.

Four rotated trials on Linux `7.0.0-44-generic` used `--samples 8192`
with `--control` and completed 262,144 exact direct reads. Each packed trial
reported 291,202 frame hits including warm-up and zero fallbacks. The
candidate matched 291,071 images and retained 131 frame images (524 KiB of
frame bytes), excluding bookkeeping. The fixture's working set fits in
the image table.

| Arm | 4 KiB median IOPS / p95 | 128 KiB median IOPS / p95 |
| --- | ---: | ---: |
| Unchanged pack reader | 4,330 / 0.291 ms | 1,907 / 0.628 ms |
| Exact-image check | 4,787 / 0.266 ms | 2,151 / 0.544 ms |
| OpenZFS zvol | 10,467 / 0.112 ms | 5,613 / 0.175 ms |

The candidate was faster in three of four 4 KiB pairs and all four 128 KiB
pairs. At both sizes, the candidate remained below half of zvol throughput,
and the reference varied by more than the 5% allowance. No runtime change
landed. This does not qualify RAM admission or cold-tier performance.

| Artifact | SHA-256 |
| --- | --- |
| Candidate CLI | `d7780977a51beb244cbf213da06c77d429d8bfcfb8cb1c392d6fc471ea42b3d0` |
| Control CLI | `ffae82552f3efcda53e5a4044c985ae5a8baa81acf79d82a5612ad7dfe65dba9` |
| Matched run | `e66349d0a2759ab9b0e1236a95c1869f9775c8dbf8ee9d9be95e46698dbf2ffb` |

### Compare warm packs with warm and cold members

Run the page-residency probe as root in a private mount namespace on a
disposable Linux guest with idle ublk and ext4 scratch space:

```sh
TIDEFS_TEST_ISOLATED_UBLK=1 unshare --mount --propagation private \
  python3 -I -B validation/auxiliary-pack-zvol/page-residency.py \
  "$cli" "$cli_sha256" "$new_work_dir" --samples 512
```

The probe uses a 512 KiB canonical volume with random data and checks
every read through `O_DIRECT` on the ublk device. Before each timed read,
it uses `mincore` to check the member payload pages and, with packs
enabled, the matching pack headers and payload pages. The cold cases
evict pages for the fixture member only, which also cools its metadata.
Timing excludes this setup and the byte comparison. The probe rotates
the four cases and reports per-run latency and guest CPU steal time.

Two complete runs on Linux `7.0.0-44-generic` used the same optimized CLI
from `tidefs/tidefs@95d276e8f` and completed 32,768 exact reads. Every pack
trial recorded 18,073 hits and zero fallbacks. Each cell below shows the
median of four trial p50/p95 values in milliseconds.

| Route and member state | First run, 4 KiB | Repeat, 4 KiB | First run, 128 KiB | Repeat, 128 KiB |
| --- | ---: | ---: | ---: | ---: |
| Member, warm | 0.261 / 0.743 | 0.223 / 0.301 | 0.542 / 1.832 | 0.543 / 0.674 |
| Warm pack, warm member | 0.303 / 0.476 | 0.274 / 0.354 | 0.621 / 1.105 | 0.606 / 0.744 |
| Member, cold | 1.422 / 1.664 | 1.633 / 1.877 | 2.503 / 3.795 | 2.736 / 3.194 |
| Warm pack, cold member | 1.369 / 2.804 | 1.249 / 1.491 | 1.999 / 4.975 | 1.841 / 2.178 |

On warm members, 4 KiB p50 rose with packs in every matched trial. On
cold members, the pack reduced p50 in the repeat run, but its p95 did
not improve consistently across both runs. Guest steal time reached
26% in the first run. The member and packs were on one virtual disk;
this comparison does not establish physical-media behavior, sustained
throughput, or OpenZFS parity.

### Measure full-frame verification apart from the carrier

`frame-cost.rs` calls the canonical verifier on warm in-memory frames
encoded from the same deterministic 512 KiB payload as the ublk fixture.
It checks that the verifier rejects a changed payload and a misplaced
frame. The separate byte-comparison arm compares each full frame against
an exact in-memory copy. That arm measures comparison cost, **not** a
read path or an alternative authority check.

To reproduce the diagnostic, use the same Rust toolchain and optimized
`tidefs-canonical-frame` build as the CLI. Set `DEPS` to that build's
dependency directory and `FRAME_RLIB` to its exact canonical-frame rlib.
On Linux, build the benchmark and run it with the fixture's seed:

```sh
rustc --edition 2021 -C opt-level=2 -L "dependency=$DEPS" \
  --extern "tidefs_canonical_frame=$FRAME_RLIB" \
  validation/auxiliary-pack-zvol/frame-cost.rs -o "$SCRATCH/frame-cost"
python3 -c 'from random import Random; from sys import stdout; stdout.buffer.write(Random(20261209).randbytes(512 * 1024))' \
  > "$SCRATCH/seed.raw"
"$SCRATCH/frame-cost" < "$SCRATCH/seed.raw"
```

On Linux `7.0.0-44-generic`, the diagnostic alternated six batches of
8,192 ranges per size and per arm. The table shows the range of median
thread CPU times across three runs: unpinned and pinned to one vCPU in
each of two runs. Individual batches varied widely.

| Request | Canonical frame verification (µs/request) | Exact byte comparison (µs/request) | Member / pack gap to zvol (µs/request) |
| ---: | ---: | ---: | ---: |
| 4 KiB | 9.6–11.3 | 0.6–0.7 | 86 / 147 |
| 128 KiB | 162.6–230.5 | 12.2–13.9 | 289 / 387 |

The gap uses the difference in reciprocal median IOPS, not p95 or
measured verifier time inside the carrier. On the same guest, the
optimized control CLI (`tidefs/tidefs@98825692b`) ran three rotating
`run.py --samples 8192` trials at both sizes: 147,456 exact direct device
reads in all, with every expected pack hit and zero fallbacks. At
4 KiB the member, pack, and zvol medians were 5,036, 3,861, and 8,918
IOPS; at 128 KiB they were 1,965, 1,646, and 4,539 IOPS. Guest CPU steal
was 1.7–13.6%; throughput spread exceeded the 5% gate cap.

The 4 KiB measurements argue against pursuing a RAM tier solely to avoid
frame hashing on this path. At 128 KiB, full-frame checks are a larger
cost, but their isolated medians still do not account for the full gap.
These are different measurements, not an additive latency model or a
bound on a future tier that might also remove I/O. No checks, cache
admission, or residency changed in the carrier.

### Separate backend time from the rest of the ublk read

Run the phase probe on isolated Linux ublk QA with `bpftrace`, `nm`, and
the unstripped CLI from `tidefs/tidefs@98825692b`:

```sh
TIDEFS_TEST_ISOLATED_UBLK=1 unshare --mount --propagation private \
  python3 -I -B -u validation/auxiliary-pack-zvol/phases.py \
  /absolute/path/to/tidefsctl \
  d67f1e890cb6425a536f2515f5a8b770c28d625c1855cfe72ceeb8604f39b05a \
  /absolute/path/to/new-scratch --samples 2048 --trials 3
```

The probe brackets the canonical backend calls inside each serial client
`preadv`. It accounts separately for time before, within, between, and
after backend calls, so a client request split into several backend calls
does not get counted as several client requests. Backing `pread64` time
and logged switch-out time overlap the backend interval; do not add them
to it. The runner compares exact bytes and brackets every traced batch
with the same requests untraced.

On Linux `7.0.0-44-generic` and `bpftrace` 0.20.2, all 73,728 measured
requests returned exact bytes, including 24,576 traced requests. Each
traced request in this run made one backend call. All packed trials
reported 218,552 frame hits including warmup, with zero fallbacks. The
table gives medians of the three traced batch means in microseconds per
client request. Independently computed medians need not sum to the
median total.

| Request | Arm | Client total | Before backend | In backend | After backend | Backing preads within backend |
| ---: | --- | ---: | ---: | ---: | ---: | ---: |
| 4 KiB | Member | 263 | 62 | 128 | 68 | 22 |
| 4 KiB | Pack | 330 | 81 | 170 | 75 | 25 |
| 128 KiB | Member | 623 | 77 | 437 | 109 | 99 |
| 128 KiB | Pack | 641 | 85 | 450 | 111 | 70 |

Across the trials, 44–57% of traced 4 KiB request time and 28–32% of
traced 128 KiB time fell outside the backend. At 128 KiB, packs lowered
backing preads from about 38.5 to 13.5 per request, but did not lower
median backend time. Backend-thread switch-out time averaged less than
0.1 µs per request in every batch. That does not measure guest steal or
the time spent waiting for dispatch or completion outside the backend.

Tracing reduced batch throughput by 5–24% against the average of its
untraced neighbors. Use these intervals to select the next measurement,
not as uninstrumented latency or as a breakdown of the gap to OpenZFS.
The before and after intervals still combine kernel work, queuing, and
wakeups. No runtime or cache policy changed.

### Compare client and carrier placement without tracing

Run the placement comparison in isolated Linux ublk QA on an ext4-backed
scratch directory. Choose two allowed vCPUs on different guest cores:

```sh
TIDEFS_TEST_ISOLATED_UBLK=1 unshare --mount --propagation private \
  python3 -I -B -u validation/auxiliary-pack-zvol/placement.py \
  /absolute/path/to/tidefsctl \
  d67f1e890cb6425a536f2515f5a8b770c28d625c1855cfe72ceeb8604f39b05a \
  /absolute/path/to/new-scratch --cpus 2 4 --samples 8192
```

The runner rotates all six orders of default affinity, same-vCPU
placement, and split-vCPU placement. Pinned trials swap the two vCPUs
between client and carrier assignments. The runner checks the carrier's
live task masks before and after each batch pair, reads the same offsets
serially, and checks every reply. It does not change host or kernel-worker
affinity. Keep the two guest placements distinct from physical CPU topology.

On Linux `7.0.0-44-generic`, the optimized CLI at `tidefs/tidefs@98825692b`
completed 1,179,648 exact warm reads across two six-trial runs with
vCPU pairs 2/4 and 1/3. Each packed attachment logged the expected
291,202 frame hits including warmup and zero fallbacks. Each cell below
shows median IOPS and median batch p95 in milliseconds for six trials.

| vCPU pair | Read | Source | Default | Same vCPU | Split vCPUs |
| --- | ---: | --- | ---: | ---: | ---: |
| 2/4 | 4 KiB | Member | 4,920 / 0.248 | 7,338 / 0.168 | 4,914 / 0.253 |
| 2/4 | 4 KiB | Pack | 4,462 / 0.282 | 6,010 / 0.221 | 4,319 / 0.287 |
| 2/4 | 128 KiB | Member | 1,819 / 0.657 | 2,568 / 0.513 | 1,983 / 0.628 |
| 2/4 | 128 KiB | Pack | 1,994 / 0.629 | 2,420 / 0.530 | 1,979 / 0.635 |
| 1/3 | 4 KiB | Member | 5,670 / 0.215 | 7,544 / 0.153 | 6,026 / 0.204 |
| 1/3 | 4 KiB | Pack | 4,757 / 0.265 | 6,333 / 0.180 | 4,804 / 0.262 |
| 1/3 | 128 KiB | Member | 2,251 / 0.560 | 2,729 / 0.362 | 2,257 / 0.584 |
| 1/3 | 128 KiB | Pack | 2,101 / 0.627 | 2,549 / 0.390 | 2,133 / 0.560 |

Same-vCPU placement raised throughput in 47 of 48 matched batches and
lowered p95 in all 48. Split-vCPU placement did not reproduce the gain.
Guest-wide CPU steal ranged from 0% to 7.9% across batches. The test
shows that placement matters on this serial guest workload, but does
not isolate wakeup, cache locality, or host scheduling costs. It has no
matched pinned OpenZFS arm or concurrent-client test. Do not turn the
result into a default pinning policy or a cache qualification.

### Check a paced reader alongside a busy peer

Run the peer comparison with the same CLI and isolated Linux setup as
the placement test:

```sh
TIDEFS_TEST_ISOLATED_UBLK=1 unshare --mount --propagation private \
  python3 -I -B -u validation/auxiliary-pack-zvol/neighbors.py \
  /absolute/path/to/tidefsctl \
  d67f1e890cb6425a536f2515f5a8b770c28d625c1855cfe72ceeb8604f39b05a \
  /absolute/path/to/new-scratch --cpus 2 4 --slots 4096
```

Use independent canonical pools, each with a separate carrier, or two
independent OpenZFS pools with one zvol each. All use files on the same
guest ext4 filesystem. Each reader is serial and checks every reply
against its own seeded bytes. The foreground reader offers 4 KiB every
500 µs; the busy peer offers 128 KiB every 1 ms. The peer attachment
stays open and warm in the idle control. For TideFS, each client shares
a vCPU with its own carrier. Compare putting both pairs on one vCPU with
giving each pair a separate vCPU. For OpenZFS, pin only the clients; the
fixture does not control kernel-worker affinity.

On Linux `7.0.0-44-generic`, the pinned CLI at `tidefs/tidefs@98825692b`
and OpenZFS (userspace `2.2.2`, module `2.4.1`) completed 368,640 exact
measured reads across vCPU pairs 2/4 and 1/3. Every packed run met the
frame-hit minimum with zero fallbacks. Guest CPU steal was 0.07–3.34%.
The table gives median foreground p95, in milliseconds from the planned
request slot to completion, across three batches per cell. Each pair of
numbers is idle peer → busy peer.

| vCPU pair | Source | One shared vCPU | Separate vCPUs |
| --- | --- | ---: | ---: |
| 2/4 | TideFS member | 0.260 → 0.687 | 0.265 → 0.279 |
| 2/4 | TideFS pack | 0.296 → 0.706 | 0.263 → 0.303 |
| 2/4 | OpenZFS zvol | 0.203 → 0.202 | 0.213 → 0.191 |
| 1/3 | TideFS member | 0.319 → 0.667 | 0.316 → 0.296 |
| 1/3 | TideFS pack | 0.370 → 7.549 | 0.327 → 0.374 |
| 1/3 | OpenZFS zvol | 0.268 → 0.243 | 0.246 → 0.243 |

The packed foreground on shared vCPU 1 had 7.067 ms median dispatch
p95 and 0.736 ms service p95 with the peer running. Median missed
500 µs slots rose from 17 to 2,106 of 4,096. On shared vCPU 2 the
corresponding count rose from 8 to 2,030, though offered p95 was much
lower. Dispatch here includes both scheduler delay and backlog from a
prior overrun; separate p95 values do not add to the offered p95.

Serial co-location gains do not justify putting two busy attachments on
one vCPU. Separate vCPUs limited the foreground slowdown in this test
but did not establish OpenZFS parity. This tests warm reads across
independent pools, not shared Pool allocation, tenant quota enforcement,
physical-media isolation, or cluster admission. No runtime policy changed.

### Check a durable writer beside a paced reader

Run the writer comparison on an isolated Linux guest with ublk and OpenZFS:

```sh
TIDEFS_TEST_ISOLATED_UBLK=1 unshare --mount --propagation private \
  python3 -I -B -u validation/auxiliary-pack-zvol/durable-neighbor.py \
  /absolute/path/to/tidefsctl \
  c3de44237d8c9599a7601d85decf45569e3861ca8e605891d5575c978c87828c \
  /absolute/path/to/new-scratch --cpus 2 4
```

Each batch rewrites 128 direct 4 KiB blocks in a fixed shuffled order,
calling `fdatasync` after each write. The writer and reader use independent
Pools on the same guest ext4 backing. The reader stays attached and warm
in the idle control. In the busy arm it offers one direct 128 KiB read per
millisecond and skips missed slots. The clients use separate guest cores.
Each TideFS carrier shares its client's core; the test does not pin
OpenZFS kernel workers. The runner alternates order across three rotations
and verifies every read and every writer's contents after reopening.

On Linux `7.0.0-44-generic`, TideFS `tidefs/tidefs@2e3e437df` and OpenZFS
(userspace `2.2.2`, module `2.4.1`) completed 2,304 synced writes and
10,691 measured peer reads. The packed runs recorded the exact number of
frame hits with zero fallbacks. Each cell below shows the three results
in rotation order, then their median in parentheses.

| Reader source | State | Writer writes/s | Writer p95 (ms) | Peer reads/s |
| --- | --- | --- | --- | --- |
| OpenZFS zvol | Idle | 307.0 / 165.8 / 252.0 (252.0) | 5.66 / 13.22 / 11.58 (11.58) | — |
| OpenZFS zvol | Busy | 212.0 / 215.2 / 276.3 (215.2) | 8.41 / 9.50 / 7.30 (8.41) | 801 / 761 / 879 (801) |
| TideFS member | Idle | 89.6 / 81.8 / 82.3 (82.3) | 16.49 / 20.20 / 23.86 (20.20) | — |
| TideFS member | Busy | 63.8 / 66.6 / 60.9 (63.8) | 24.25 / 27.86 / 28.11 (27.86) | 713 / 745 / 773 (745) |
| TideFS pack | Idle | 75.3 / 85.4 / 69.4 (75.3) | 22.78 / 23.22 / 28.05 (23.22) | — |
| TideFS pack | Busy | 49.8 / 68.9 / 62.3 (62.3) | 42.64 / 26.67 / 30.81 (30.81) | 679 / 800 / 741 (741) |

With a busy reader, TideFS's median `pwritev` p95 was 23.99 ms for
member reads and 27.08 ms for pack reads. The separate `fdatasync`
calls measured 2.95 and 3.48 ms. These component percentiles do not
add to the overall p95. The timing identifies the write call as the
larger component but does not locate the cause inside the carrier.

Guest CPU steal ranged from 7.2% to 22.7%, and OpenZFS throughput and p95
spread exceeded the 5% acceptance limit. The busy arms also completed
different read rates at the same offered rate. This run does not show a
repeatable writer benefit from pack hits, establish parity, or qualify a
cache policy change. Log SHA-256:
`7c64dce14f0b36d8b8645feee550520596597c5d37602229fa624586aac738bd`.

### Compare the replayable writer under packed read load

Add `--replayable-writer` to the durable writer command above. This
replaces the unpacked reader case with a replayable writer beside the
same append-only packed reader. The append-only writer syncs its staged
frames, then syncs and reads back the backup and primary root descriptors
in order. The replayable writer can acknowledge an aligned 4 KiB write
after it syncs and verifies both intent copies. It folds the bounded
intent window into a checkpoint at rotation or clean close.

The client still calls `fdatasync` after every write. In this Linux run,
the append-only device reported `write back` and completed 128 kernel
`FLUSH` requests per batch. The replayable device reported `write through`
and received none during the batch. Both completed the final backend
flush and reopened with exact bytes. This is a comparison of the existing
profiles, including their different Linux cache modes, not a test of
removing a sync from the append-only protocol.

On Linux `7.0.0-44-generic`, using `tidefs/tidefs@2e3e437df` and the
OpenZFS versions above, 2,304 synced writes and 5,739 measured peer reads
completed. Both packed arms matched their exact expected frame-hit counts
with zero fallbacks. Each cell shows the three results in rotation order,
then the median in parentheses.

| Writer | Reader | Writes/s | p95 (ms) |
| --- | --- | --- | --- |
| Append-only | Idle | 38.3 / 116.0 / 124.8 (116.0) | 60.73 / 10.15 / 9.62 (10.15) |
| Append-only | Busy | 71.6 / 68.0 / 124.3 (71.6) | 22.73 / 24.88 / 9.68 (22.73) |
| Replayable | Idle | 262.0 / 529.9 / 468.4 (468.4) | 14.04 / 2.33 / 2.89 (2.89) |
| Replayable | Busy | 339.8 / 481.9 / 527.9 (481.9) | 7.26 / 2.63 / 2.55 (2.63) |
| OpenZFS zvol | Idle | 156.6 / 512.7 / 454.2 (454.2) | 14.03 / 2.40 / 2.51 (2.51) |
| OpenZFS zvol | Busy | 253.0 / 524.3 / 534.8 (524.3) | 7.05 / 2.12 / 2.15 (2.15) |

Replayable was faster than append-only in every rotation, but its busy
median still trailed OpenZFS in throughput and p95. Guest CPU steal ranged
from 0% to 22.8%. OpenZFS run-to-run spread exceeded the 5% allowance, and
the readers achieved different rates at the same offered rate. This did
not pass the performance gate. Clean reopen does not replace the existing
[replayable power-cut tests](../pack-power/README.md). No runtime or
default changed. Log SHA-256:
`d44ce2d698bbe009b13a4d293290b426a96faca87b6ea4507acdc6bbcb080634`.

### Attribute time inside the canonical write backend

Run the write phase probe with `bpftrace`, `nm`, and the same unstripped
CLI on isolated Linux x86-64 QA:

```sh
TIDEFS_TEST_ISOLATED_UBLK=1 unshare --mount --propagation private \
  python3 -I -B -u validation/auxiliary-pack-zvol/write-phases.py \
  /absolute/path/to/tidefsctl \
  c3de44237d8c9599a7601d85decf45569e3861ca8e605891d5575c978c87828c \
  /absolute/path/to/new-scratch --cpus 2 4 --trials 3
```

The probe brackets the server's canonical write backend inside each client
`pwritev`. It times edit preparation (`begin_edit`), edit publication
(`publish_volume_edit`), and the rest of the backend separately. It counts
positioned reads, positioned writes, and syncs on the held member file
descriptor. It uses raw syscall events for `pwrite64`: the named tracepoint
missed those calls on the tested kernel. Syscall intervals overlap the
backend phases and are not additive with them. The probe does not count
physical device I/O or time the later `fdatasync` internally.

On Linux `7.0.0-44-generic` with `bpftrace` 0.20.2 and TideFS
`tidefs/tidefs@2e3e437df`, six batches of 128 traced writes had one backend
call per `pwritev`. An untraced batch ran before and after each traced
batch on the same attachment. All 2,304 synced writes completed and all
six writers reopened with the final exact bytes. The packed reader served
8,050 measured reads, and the runner checked exact frame-hit counts with
no fallbacks. Guest CPU steal was 0–0.43%.

The table gives medians of batch means in milliseconds per `pwritev`.
Medians of separate phases need not sum to the median total.

| Packed reader | Client call | In backend | Prepare edit | Publish edit | Member `fsync` within backend |
| --- | ---: | ---: | ---: | ---: | ---: |
| Idle | 5.81 | 5.74 | 1.38 | 4.25 | 3.94 |
| Busy | 5.97 | 5.90 | 1.48 | 4.33 | 4.00 |

More than 98% of mean `pwritev` time fell inside the backend in every
batch, including when measured only over the slowest tenth of calls.
Every 128-write batch issued 21,250 member reads (88,088,576 bytes),
1,026 positioned member writes (4,202,496 bytes), and 384 member `fsync`
calls before returning the writes. The untraced `pwritev` p95 ranged
from 5.61 to 6.60 ms, compared with 6.23 to 7.25 ms with tracing. This
locates the write cost but does not show which barriers can be reused,
establish a peer penalty, or supersede the OpenZFS comparison. No runtime
behavior changed. Log SHA-256:
`9a7710ee2f070c1b6abd18d4342b4937d5a92f9d45e560382aa98d809e8348a8`.

### Share one device between the paced readers

Run the same workload on two disjoint halves of one 512 KiB volume:

```sh
TIDEFS_TEST_ISOLATED_UBLK=1 unshare --mount --propagation private \
  python3 -I -B -u validation/auxiliary-pack-zvol/shared-queue.py \
  /absolute/path/to/tidefsctl \
  cad46b86d1fd1e79c46ab23bfa8593dbcc6a040cadc470e659463ba3d72b6541 \
  /absolute/path/to/new-scratch --cpus 2 4 --slots 4096
```

The foreground client offers a 4 KiB read every 500 µs. The busy peer
offers a 128 KiB read every 1 ms. The two clients run on different guest
vCPUs, with the single TideFS carrier pinned to the foreground vCPU.
The zvol runs with the same client placement; its kernel workers are
not pinned by the test. The idle and busy batches share one warm device.
Five trials rotate the order of the member and pack arms at ublk queue
depths one and eight, and the zvol arm. The runner checks every reply,
compares the packed arm's exact frame-hit count, and verifies a fresh
read-only TideFS attachment after the runs.

On Linux `7.0.0-44-generic`, TideFS at `tidefs/tidefs@921b93f6f` and
OpenZFS (userspace `2.2.2`, module `2.4.1`) returned 512,000 exact
measured reads over two vCPU pairs. All 20 packed attachments recorded
85,197 frame hits each, including warmup, with no fallbacks. Median
foreground p95 in milliseconds from the planned slot to completion:

| Source | Queue depth | vCPUs 2/4, idle → busy | vCPUs 1/3, idle → busy |
| --- | ---: | ---: | ---: |
| OpenZFS zvol | unchanged | 0.211 → 0.208 | 0.258 → 0.257 |
| TideFS member | 1 | 0.303 → 0.582 | 0.324 → 12.731 |
| TideFS member | 8 | 0.299 → 0.554 | 0.301 → 0.963 |
| TideFS pack | 1 | 0.327 → 0.848 | 0.338 → 55.687 |
| TideFS pack | 8 | 0.302 → 0.583 | 0.348 → 5.609 |

With a busy peer, depth eight had lower foreground p95 than depth one
in nine of ten member trials and eight of ten packed trials. On vCPUs
1/3 at depth one, the packed arm's median dispatch p95 was 55.206 ms
and median service p95 was 0.848 ms. Dispatch includes catch-up time
after a missed slot; it does not isolate a kernel queue wait. All arms
completed near the capped 2,000 foreground reads/s, which does not
measure maximum throughput. Guest-wide CPU steal was 0.08–4.14%, but
zvol p95 spread exceeded 5% on both pairs. This shows interference on
warm, file-backed devices, not physical-media latency, dataset quota
isolation, or evidence for a new default queue depth.

Log SHA-256: `4a3e61d1697de14f264d8c1e8cc09b3a94c48d2df6ef141e161701890c650581`
for vCPUs 2/4 and `ebbadbcbc7c947486e5c965beb96d667a7bf5db02d3c477e286fbb8eb7399bce`
for vCPUs 1/3.

### Send the verified read payload without staging

The candidate at `tidefs/tidefs@be027a6bb` sends the backend's verified
payload to the ublk slot without first copying it into userspace scratch.
It still requires the exact backend length and a complete kernel slot
transfer before reporting success. The control is `tidefs/tidefs@c973f4184`.

On Linux `7.0.0-44-generic`, both builds passed the separate binding
trace (`run.py --trace-reads --expect-binding-pair`): damage to either
binding sector fenced the attachment before pack I/O, and reopening
after restoration returned exact bytes. The focused worker test refused
completion when the transfer failed.

The serial comparison (`run.py --control CONTROL_CLI CONTROL_SHA256
--samples 8192`) checked 262,144 exact direct reads across four rotations.
Each cell gives median IOPS and median run p95 in milliseconds.

| Request | Control pack | Candidate pack | OpenZFS zvol |
| --- | ---: | ---: | ---: |
| 4 KiB | 4,660 / 0.275 | 4,150 / 0.308 | 11,019 / 0.104 |
| 128 KiB | 1,894 / 0.680 | 1,914 / 0.665 | 5,359 / 0.183 |

The same-device runner (`shared-queue.py --cpus 2 4 --slots 4096`)
checked another 512,000 exact reads across the two runs, with zero pack
fallbacks. The packed busy foreground p95 changed from 2.595 to 28.016 ms
at depth one and from 3.450 to 0.588 ms at depth eight. The runs used
separate five-trial batches, and guest-wide steal peaked at 28% in the
candidate batch. Neither this contrast nor the serial reference (which
exceeded the 5% noise allowance) establishes a gain. No runtime change
landed.

Evidence SHA-256:

| Artifact | SHA-256 |
| --- | --- |
| Control CLI | `b31977107daa084e977b6292c9853d87e65f42f111c0a4e9acf1d5ce7fbe1ff2` |
| Candidate CLI | `2756e1c7c530b192ad1c97a58e37769191dd2a7bbf9fab0c8bca5f35b7336fac` |
| Serial comparison | `6a417eb9cf7028aeaa22aa55a3079e933ab60fffd74376de5e65caa6093d2ba0` |
| Same-device control | `a44a61025eae549722ed969e112907cfe8a2735d012227fc6c3ce39ef509c801` |
| Same-device candidate | `66fa23b5c30da274f9d547a206a5a6a0c8cb078d65f82e5dba921898c132bd01` |

## First measurement

Linux `7.0.0-44-generic`, six vCPUs, OpenZFS userspace `2.2.2` and kernel
module `2.4.1`; optimized Cargo CLI from `d15f19c6e` (SHA-256
`9b2ae6ac14a6e205050b6593381c6e06f2a419cf39d4cf8f18a4a0fb1a22375b`).
Numbers below are in trial order; all pack arms counted exactly 9,490
frame hits, including warm-up, and zero fallbacks.

| Device | Read | Trial IOPS | Trial p95 (ms) |
| --- | ---: | --- | --- |
| OpenZFS zvol | 4 KiB | 556 / 1,294 / 2,046 | 8.76 / 3.36 / 3.05 |
| TideFS member | 4 KiB | 461 / 1,142 / 511 | 4.12 / 3.77 / 12.35 |
| TideFS pack | 4 KiB | 513 / 536 / 1,429 | 10.13 / 3.99 / 3.40 |
| OpenZFS zvol | 128 KiB | 581 / 670 / 846 | 3.95 / 3.97 / 3.94 |
| TideFS member | 128 KiB | 631 / 417 / 334 | 4.21 / 7.38 / 4.36 |
| TideFS pack | 128 KiB | 365 / 407 / 340 | 4.64 / 8.89 / 4.92 |

TideFS missed the median throughput and p95 targets at both sizes. Guest
CPU steal ranged from 17% to 38%, and these were warm file-backed reads,
not an installed-package, cold-cache, physical NVMe, or durability
comparison. Do not use this run to qualify new admission policy.

## Count backing reads

Add `--trace-reads` to the same command to skip the zvol and count the
successful `pread64` calls of the canonical ublk process for three exact,
warmed requests at each size, with and without packs. This mode requires
`strace` and starts it before the carrier. It classifies calls within each
client read interval by file and offset. Add `--replayable` to create a
fresh replayable member; the default is append-only. Tracing is not a
latency or physical media measurement.

For the 512 KiB fixture, append-only requests made four root-header reads
and replayable requests made six. The other reads were identical across
profiles:

| Request | Member-only arena | Packed: member arena | Pack headers | Pack body |
| --- | ---: | ---: | ---: | ---: |
| 4 KiB | 5 | 3 | 1 | 2 |
| 128 KiB | 37–38 | 4 | 3 | 33–34 |

All calls in that baseline were 4 KiB. The pack removes member payload reads, but
not the per-request member authority reads. Both replayable builds, with
and without the mirrored redo decode candidate, had the same counts.

## Count frame-sized allocations

On Linux with glibc, build the test-only allocation probe:

```sh
cc -Wall -Wextra -Werror -fPIC -shared -o /tmp/frame-alloc.so \
  validation/auxiliary-pack-zvol/frame-alloc.c
```

Run the same trace with `--expect-spans --frame-alloc-probe /tmp/frame-alloc.so`.
Run the control and candidate with distinct scratch directories. The runner
reports calls to `malloc(4032)` during each exact direct read; it also checks
that a damaged frame inside a pack span falls back to the member. Use a
control that records the expected frame allocations before interpreting a
zero count. This reports matching allocation sizes, not all allocations,
memory traffic, or latency.

## Count flat-map allocations

Build the probe for a 600-byte manifest (24-byte header and eight
72-byte rows):

```sh
cc -Wall -Wextra -Werror -fPIC -shared -DTIDEFS_PROBE_BYTES=600 \
  -DTIDEFS_COUNT_REALLOC -DTIDEFS_COUNT_CALLOC -o /tmp/flat-alloc.so \
  validation/auxiliary-pack-zvol/frame-alloc.c
```

Run `--trace-reads --flat-map-alloc-probe /tmp/flat-alloc.so` for both
builds with separate scratch directories. The runner seeds 28 KiB in a
512 KiB volume. It checks two packed reads and one hole, counts matching
allocation sizes, and confirms that TideFS still reads both root pairs
and the combined catalog and manifest. Damage in the last placement row,
outside the requested hole, must fail the read before any pack I/O. A
fresh attachment after restoration must return the original bytes and
the hole.

On Linux `7.0.0-44-generic`, optimized builds `0c5fe1e3e` and `7057cf20a`
made the same backing reads. The control recorded one 600-byte allocation
in each request; the candidate recorded none. Both refused the damage
and passed the reopen check. This does not measure latency.

## First auxiliary frame

Add `--expect-combined` to `--trace-reads` to require combined 8 KiB
reads for opens at pack slot zero. The test also damages the header and
the first body frame separately and verifies exact member fallback.
The trace reports each combined call as `pack_first`.

On Linux `7.0.0-44-generic`, the append-only candidate `b659cb609`
used two pack calls instead of three at 4 KiB offset zero; the other two
4 KiB offsets were unchanged. At the three 128 KiB offsets, pack calls
fell from 36/37/36 to 33/35/34. Member calls and exact bytes were unchanged.

The untraced candidate still missed the zvol gate. Each pack round had
9,490 hits and no fallbacks. At 4 KiB the pack and zvol medians were
389 vs. 754 IOPS and 6.09 vs. 2.99 ms p95. At 128 KiB they were
143 vs. 200 IOPS and 35.33 vs. 5.63 ms p95. Guest CPU steal varied;
this comparison does not establish a latency benefit from coalescing.

To exercise the exact-sector retry, build `short-root.c` as described below
and run `--trace-reads --fail-first-pack-pair /absolute/path/to/short-root.so`.
The test injects `EIO` only on the combined header and first-frame read.
The two sectors still read separately on the same pack. A damaged header
or body must fall back to verified member bytes. A separate member-only
reopen checks the same data. The test does not measure latency.

## Rejected auxiliary pack headers

Run the append-only trace with `--rejected-header-attempts 1` to check a
damaged pack header in two 4 KiB requests: one starts at the pack's first
slot, the other at a later slot. The test restores the header on the same
attachment, then damages a body frame and checks that its neighbor still
reads from the pack. A read-only reopen checks the authoritative member.

On Linux `7.0.0-44-generic`, `tidefs/tidefs@706c8e714` issued one header
read per damaged-header request. The control `tidefs/tidefs@c2cfa135b`
issued two (`--rejected-header-attempts 2`). Both returned exact bytes,
with two member frame reads per damaged header and one for the bad body
frame. Clean and restored requests used the same pack I/O in both builds.
This counts backing reads; it does not measure latency.

## Unreadable auxiliary pack headers

Build `short-root.c` as described below, then run `--header-io /path/to/short-root.so 1`
in the isolated ublk guest. Use `15` for the control build. The fixture
injects `EIO` into one pack's exact header reads and reads across that pack
and a healthy neighbor on the same open device. The combined header and
first-frame read still gets one exact-header retry. Each new request
checks the header again; clearing the fault restores pack reads without
reattaching the device.

The fixture separately fails the first body sector after a good header.
Only that frame falls back to the member. The neighbor uses the same
checked header. A read-only reopen verifies the member after both faults.
These are backing call counts, not latency measurements.

## Missing auxiliary pack names

Run the append-only `--trace-reads` test with `--missing-pack-opens 1`.
The test renames one pack out of the directory, then reads 28 KiB twice on
the same open device. Each request must make one failed open and verify
eight member frames. After the test restores the original name, the next
request must read from the pack. A read-only reopen checks the member bytes.
Use `--missing-pack-opens 8` with a control build that retries every frame.

## Adjacent member root reads

Add `--expect-root-pairs` to the append-only `--trace-reads` run to
require two 8 KiB root calls instead of four 4 KiB calls. The candidate
`267a632d6` did so at every sampled 4 KiB and 128 KiB offset, with and
without packs. All arena and pack call counts matched the control.

To exercise fallback in a separate run, compile the fault shim on the QA
guest and pass its absolute path as `--short-root-read` instead of
`--expect-root-pairs`:

```sh
cc -Wall -Wextra -Werror -fPIC -shared -o /tmp/short-root.so \
  validation/auxiliary-pack-zvol/short-root.c -ldl
```

The shim shortens only the 8 KiB backup read on the fixture member. The
trace showed one complete combined read, the shortened backup read and
four individual retries per request. All requests returned exact bytes.

The untraced candidate still missed the zvol gate. Each pack round had
9,490 hits and no fallbacks. At 4 KiB, median pack and zvol results were
597 vs. 1,253 IOPS and 3.99 vs. 3.76 ms p95. At 128 KiB, they were
784 vs. 1,363 IOPS and 4.05 vs. 3.39 ms p95. These runs do not establish
an end-to-end latency benefit from reducing the number of root calls.

## Bounded auxiliary-pack spans

Run the append-only trace with `--expect-root-pairs --expect-spans`. The
reader acquires up to eight adjacent, currently authorized sectors at a
time, in one checked pack and one read request. It verifies each frame
against its own reference before returning bytes. `pack_span` counts
successful multi-sector body calls; `span_frames` counts their sectors.

On Linux `7.0.0-44-generic` in a disposable guest with bcache discovery
disabled for ublk devices, optimized Cargo builds `9ea0f8ec3` (control)
and `2bc01460a` (candidate) returned exact bytes at all sampled offsets.
These are successful pack `pread64` calls, including header reads:

| Request | Control at the three offsets | Candidate at the three offsets |
| --- | --- | --- |
| 4 KiB | 2 / 3 / 3 | 2 / 3 / 3 |
| 128 KiB | 33 / 35 / 34 | 9 / 8 / 8 |

The 128 KiB pack arm still issued two member root reads and four member
arena reads. Damage inside a span added exactly one member arena read
and still returned exact bytes. In a separate trace with the same binary,
`--fail-pack-span /absolute/path/to/short-root.so` injected one `EIO` per
wide request, including warm-up. All exact sector retries succeeded from
the pack, with zero member fallbacks. The short backup-root read case also
passed. This does not measure throughput, p95, or physical media reads,
and does not qualify the OpenZFS performance gate.

## Adjacent catalog and map-root reads

Run the append-only trace with `--expect-root-pairs --expect-binding-pair`.
When both current references name adjacent local sectors, TideFS reads
them together and verifies each against its own reference. The volume
still checks the full catalog, its map root, and the pages for the request.

On Linux `7.0.0-44-generic` in the same scoped guest, the optimized CLI
`81d98c15c` made one fewer member arena call than `2bc01460a` at every
sampled 4 KiB and 128 KiB offset. With packs, member arena calls fell from
3 to 2 and from 4 to 3, respectively. Member root and pack I/O counts did
not change. Both exact bytes and the original replayable path passed.

The test damages each of the two binding sectors in its own attachment.
Each fault returns `EIO` before pack I/O; restoring the byte does not
unfence that attachment. Detach reports the failed final flush, and a
fresh attachment reads exact bytes. In a separate run, pass
`--short-binding-pair /absolute/path/to/short-root.so` (built as above) with
those same options. The shortened combined read on the pack arm caused two
individual member reads, with exact bytes and no pack fallback. These are
call counts, not a latency or throughput result.

## Interleaved root-read comparison

Use `--control /absolute/path/to/old-tidefsctl OLD_SHA256` with the
append-only timing command to include a second pinned pack build. The
same seeded member, pack settings and zvol are used throughout. Four
rounds rotate the zvol, member-only, and both packed builds so each arm
runs once in each position. Each batch checks 1,024 exact direct reads.
The runner reports individual results, medians, and the largest absolute
percentage deviation from each median.

The build before coalescing was `b659cb609`, and the build after was
`267a632d6`. Both were optimized Cargo builds, using the same Linux
`7.0.0-44-generic` guest and OpenZFS setup as above. Each packed arm
reported 36,758 verified frame hits, including warm-up, and zero
fallbacks in each round. The member-only arm used the newer build.

| Arm | Read | Trial IOPS | Trial p95 (ms) |
| --- | ---: | --- | --- |
| zvol | 4 KiB | 662 / 1,460 / 1,461 / 1,616 | 2.37 / 1.00 / 2.96 / 2.50 |
| member | 4 KiB | 354 / 302 / 487 / 497 | 4.08 / 4.92 / 3.79 / 3.77 |
| pack before | 4 KiB | 1,069 / 242 / 668 / 1,321 | 3.76 / 18.83 / 3.78 / 3.35 |
| pack after | 4 KiB | 251 / 266 / 423 / 405 | 14.60 / 3.94 / 4.03 / 10.46 |
| zvol | 128 KiB | 339 / 1,185 / 1,126 / 555 | 3.89 / 0.55 / 3.37 / 3.97 |
| member | 128 KiB | 143 / 285 / 277 / 303 | 29.17 / 5.90 / 4.47 / 9.82 |
| pack before | 128 KiB | 324 / 439 / 281 / 301 | 6.01 / 4.11 / 10.00 / 4.43 |
| pack after | 128 KiB | 181 / 175 / 413 / 261 | 14.76 / 24.25 / 4.27 / 12.86 |

The after-build medians were lower in throughput and higher in p95 at
both sizes. The unchanged zvol's own maximum deviations were 55%/59%
for 4 KiB IOPS/p95 and 60%/85% at 128 KiB. CPU steal ranged from 25%
to 39% across the batches. The run did not isolate a speedup or a
regression, and does not qualify the cache path against OpenZFS.
