# Mounted scrub worker validation

Run this fixture as root in a disposable Linux guest with `/dev/fuse`,
`findmnt`, Python 3, and a release `tidefsctl`. It creates a private file
member and mount under the system temporary directory. Do not use a live Pool.

To check the worker build, run:

```sh
python3 validation/mounted-scrub-workers/run.py /path/to/tidefsctl workers --damage
```

The fixture fsyncs an 8 MiB file and reopens the Pool read-only. It checks
that workers start on the first eligible scrub, marks exactly two physical
chunk payloads, and requires the live CLI to report both chunks in file
order without modifying the member. It restores the bytes and verifies the
file and a subsequent clean scan.

### Root scope

Run this separately from the worker trial. Use a disposable guest or a
private mount namespace with a fresh `/run/tidefs` on tmpfs:

```sh
python3 validation/mounted-scrub-workers/check-root-scope.py /path/to/tidefsctl /path/to/scratch
```

This test compares the root's scrub count with the result when the child
is the first carrier. It also checks refusal without a scan when the root
is absent, covered by another mount, or detached. The read-only scan and
refusals must leave the exported member unchanged. `--stock` expects the
old incorrect results for a matched baseline.

### Worker timing

To compare timing with the serial build, omit `--damage` and pass `serial`
with the reference binary or `workers` with the candidate. Alternate the
builds on the same guest. Each invocation checks five full scans and
reports their individual durations and median. This is not a repair or
OpenZFS comparison.

## Separate the owner hold from the member pin

In three alternating pairs on Linux FUSE, `pool scrub --json` scanned an
8 MiB file and a separate 256 KiB guard on a read-only singleton mount.
Each run used a fresh file member. A foreground client read the guard with
`O_DIRECT`; the no-hold open-and-read control took 2.58–3.30 ms.

| Scrub hold | Already-open guard read | Fresh open and guard read |
| --- | --- | --- |
| At the first manifest read, after the syscall returned | Exact before release in all three runs (1.75–1.88 ms) | Waited for release in all three runs |
| On a scrub worker, before its payload read | Waited for release in all three runs | Waited for release in all three runs |

The probe offered the already-open read first and gave each request up to
500 ms before releasing the scrub. The worker arm can therefore include
dispatch wait behind the already-open request for the fresh open. Every
run reported all 68 blocks clean without repair, and a fresh read-only
import returned both files byte-for-byte after file and directory `fsync`
in setup.

The owner stayed borrowed in both arms. In this baseline, the worker wave
took an exclusive member pin. That pin refused a new detached read pin
even before the worker submitted its payload read. A separate worker
alone did not remove either wait. This was a userspace hold, not a device
stall or throughput comparison.

Linux `7.0.0-44-generic`, release build `tidefs/tidefs@846628646`.
Trial log SHA-256:
`b4a99f3b032763a0456cb4e863243501450c818b72de0066a01de8bff5aeae4a`.

## Share the pin in a read-only import

An ordinary read-only singleton import now uses one of the two existing
shared pins for a scrub worker wave. The Pool owner still selects and
verifies the exact receipts and joins the wave in report order. A writable
import keeps the exclusive pin, as does any eligible path outside the
ordinary read-only scope. No worker or read-admission slot was added.

In three matched Linux FUSE pairs, the already-open 256 KiB direct read
returned exact bytes in 1.75–1.84 ms while the scrub worker was held before
its payload read. All three exclusive-pin controls waited for release.
Fresh opens still waited, and the writable control still blocked both
requests. All seven scans reported 68 clean blocks; fresh import verified
both files byte-for-byte. The separate damage check reported both corrupt
chunks in order, left the member unchanged, and passed after the fixture
restored the bytes.

This removes a software exclusion for one eligible read. The Pool owner
still blocks fresh admission, the two shared pins can both be occupied,
and the probe does not show isolation on a stalled or busy device.

Candidate release build: `tidefs/tidefs@6900448a4`. Trial log SHA-256:
`d9c3f042fcebe8438cf6f204a682da25a52a7c40bf10b8dd4c9076bab4b636d1`.


## Share a pin on a quiet writable singleton

On the experimental branch, a writable raw singleton can use one shared
member pin for its mounted scrub wave instead of taking both slots. It
must pass the existing singleton inventory and online roster checks. If
the existing checkpoint probe reports that work is due, scrub still uses
an exclusive pin. Either pin excludes member address reuse. The owner
still holds its guard until the verification workers join and still
records findings in file order. No worker, slot, or mutation authority
was added.

The fixture seeded a 2 MiB scan file and a 1 MiB guard on a fresh 256 MiB
file-backed member. It opened the guard with `O_DIRECT` before running
`pool scrub --json`. A preloaded hook held an actual scrub worker before a
member payload read. A 256 KiB read on the preopened handle finished with
exact bytes before the hold was released in all three candidate runs.
All three exclusive-pin controls waited through the 500 ms observation
window and returned exact bytes after release. Each scrub reported 26
clean blocks without repair. The fixture killed each owner without export
and reopened read-only to compare both files byte-for-byte.

Two focused Store tests checked the two-slot bound and the exclusive pin
under real checkpoint pressure on disposable raw media. The existing
mounted read-only damage test reported both damaged chunks in order and
left the member unchanged. Rocq checked the slot and order model in
[ScrubWave.v](../../proofs/local-root/ScrubWave.v) and the existing lease
model. The held test isolates software admission, not physical storage
service. Fresh open, writable FUSE under checkpoint pressure, mixed-load
latency and OpenZFS parity were not measured in this slice. Leave the
writable change off `master`: the mixed-load qualification below failed.

Run `validation/local-read-progress/scrub-pin.py CLI SCRATCH shared`
for the candidate and the same script with `exclusive` for the control.
Both need a disposable Linux guest with a fresh private tmpfs at `/run`.
The script compiles the member hold hook from the same directory.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Tested control source | `c977545a72fa7ef456908b5002c3e499a9c4a8f5` |
| Candidate runtime and fixture | `31374bbb20458cc610a0b0c28d8c153a06905fe5` |
| First mounted pair | `5643ce23b5ee4a8ca3c226e96551a8f34a713b075589212bfea6b49b21c9b2fd` |
| Two additional mounted pairs and damage run | `01000527f9bea58ba2d6c784ddc2074deb0cc0de8714e3c853653d387a97c84d` |
| Store tests | `0f1accf02746b02d0009d180058a7d6da6def5018be1333af45a610bf9eea6a3` |
| Rocq compile and kernel check | `5b1570a987d643d85a6fd96fcabb0f6477e6d572f02d89664901edda6523a3e2` |
| Binary and fixture manifest | `12e3c22d64eb8f915200b17effb71aeaf720e680c1bd6de1e4e0f65feaf25f78` |
| Linux | `7.0.0-44-generic` |


## Measure mixed service on writable imports

Do not ship shared writable scrub admission from these results. The
foreground-only controls missed deadlines at both offered loads. Guest
CPU steal ranged from 23.46% to 37.28% across the matrix and varied even
when scrub was absent. The mixed rows do not isolate the cost of the pin.

Each two-second window used a fresh writable singleton on a 256 MiB file
member. The foreground offered exact 256 KiB direct reads on a preopened
handle at 5 or 10 ms intervals, with one syscall outstanding. The loop kept
its original offer times when a read ran late. This measures a serial reader
falling behind, not a population of kernel requests queued in parallel.
Scrub ran complete `pool scrub --json` commands sequentially where selected.
The fixture counted only bytes and scans completed within the window for
throughput. It included late replies in deadline and latency calculations.
The mounted content was 3 MiB and the backing filesystem was not forced
cold; the comparison does not establish physical-device service times.

Three rounds rotated read-only load, scrub-only load, and the mixed load,
and alternated which pin policy ran first. All 36 rows matched every
foreground read and reopened both files byte-exact after an owner kill.
Each completed scrub reported 26 clean blocks without repair. The table
reports medians across the three runs for each setting. A dash means the
load did not issue that operation.

| Offer period (ms) | Load | Pin | Missed reads | Read MiB/s | Offer-to-reply p95 (ms) | Complete scans in 2 s |
| ---: | --- | --- | ---: | ---: | ---: | ---: |
| 5 | Read only | Exclusive | 305/400 | 49.75 | 220.34 | — |
| 5 | Read only | Shared candidate | 278/400 | 48.50 | 158.86 | — |
| 5 | Scrub only | Exclusive | — | — | — | 29 |
| 5 | Scrub only | Shared candidate | — | — | — | 28 |
| 5 | Mixed | Exclusive | 283/400 | 49.00 | 117.90 | 34 |
| 5 | Mixed | Shared candidate | 400/400 | 39.38 | 550.01 | 27 |
| 10 | Read only | Exclusive | 76/200 | 24.75 | 94.26 | — |
| 10 | Read only | Shared candidate | 168/200 | 21.88 | 461.18 | — |
| 10 | Scrub only | Exclusive | — | — | — | 24 |
| 10 | Scrub only | Shared candidate | — | — | — | 29 |
| 10 | Mixed | Exclusive | 141/200 | 24.62 | 153.99 | 27 |
| 10 | Mixed | Shared candidate | 109/200 | 23.62 | 98.96 | 29 |

The 10 ms mixed candidate cut observed misses and completed two more
scans at the median, but it counted fewer read bytes within the window.
The 5 ms mixed candidate lost both read and scrub throughput. Neither row
qualifies mixed service. OpenZFS was not measured: this test compares two
TideFS pin policies, and its mounted-content scrub does not match whole-Pool
verification. Before revisiting this experiment, require a foreground-only
load that meets its deadline on stable backing. Then compare a common
verification scope and report read and verification work together.

Run `validation/local-read-progress/scrub-service.py CLI SCRATCH LOAD PERIOD`
from the experiment branch. `LOAD` is `read`, `scrub`, or `mixed`, and
`PERIOD` is `5` or `10` in milliseconds. Use a disposable guest and a fresh
private tmpfs at `/run` for each process.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Candidate runtime and service fixture | `77565fe4d01bb8aa2af18b89b389799fb50fe3f3` |
| Control source | `c977545a72fa7ef456908b5002c3e499a9c4a8f5` |
| Result log with per-operation samples | `9f4415df7428c93abf56c4ac7e8563d241fc6a1372d4faf42833e1c96f9369f2` |
| Binary and fixture manifest | `2fd8a67c0a5137c673ea7246c00a131890e5579d4a8650c805709021bc0cdcb1` |
| Guest runner | `060e7cb5612f4b20a99e37003de16d48320dccadfb20a901849f42d20795db86` |
| Linux | `7.0.0-44-generic` |

## Measure read deadlines while scrub runs

On the shared-pin build, one client repeatedly read exact 256 KiB ranges
through an already-open `O_DIRECT` handle. Six rotated sets at each offer
period compared foreground alone, foreground plus repeated live scrubs,
and scrub alone. Each arm ran for about two seconds on a fresh 128 MiB
direct-I/O loop member backed by guest ext4. The fixture dropped clean
buffered pages on that member every 100 ms in all arms to exercise the
guest block path. It measured latency from the scheduled offer, including
delay from an earlier request. It counted full 82-block clean scrubs
completed inside the offer window, separately from the last scan that could
finish after it. In mixed runs, at most one read per run was issued outside
a scrub command's elapsed interval.

| Offer period | Median run p99, alone → mixed | Deadline misses per run, alone → mixed | In-window clean scans, scrub alone → mixed |
| --- | --- | --- | --- |
| 5 ms (400 reads) | 3.00 → 3.16 ms | 0 → 0 | 19–20 → 19–24 |
| 3 ms (666 reads) | 3.07 → 3.08 ms | 5–24 → 5–18 | 19–20 → 19–26 |

At 5 ms, mixed p99 rose in five of six pairs. At 3 ms, both arms missed
deadlines and the paired changes varied. Loop counters recorded about
42 MiB read in foreground-only runs versus 203–204 MiB in mixed runs,
with no block writes in the measured interval. These are aggregate guest
counts, not per-command overlap or host media service times. Every arm
reopened both files byte-for-byte after file and directory `fsync` in setup.

Already-open reads and complete scrubs made progress together on this
guest. The tighter deadline failed even without scrub. Do not treat either
row as a queue-isolation guarantee or use it to fund an optional rebake
barrier. The forced cache turnover, preopened reads, and single guest
do not establish production latency or parity with OpenZFS or Ceph.

Linux `7.0.0-44-generic`, release build `tidefs/tidefs@6900448a4`.
Trial log SHA-256:
`30b552fb7769b1c8a98fbc520c481e58667beaacddffb3d88a8c2d0c449eeaca`.

## Verify compressed reads and scrub

With a release binary built with `data-policy`, pass `--codec zstd` or
`--codec lz4`. The fixture verifies that the member contains frames for
that codec, scans through the live owner, then compares the full file,
including a partial last chunk, after cold reopen. In codec mode the
fixture reports thread names but does not check the scrub worker count.
Add `--kill-after-sync` to kill the writer after file and directory fsync
instead of exporting it. Run in a private mount namespace so the test uses
its own `/run/tidefs`. For example:

```sh
sudo unshare --mount --propagation private sh -ec '
  mount -t tmpfs -o mode=0755,size=4m tmpfs /run/tidefs
  exec python3 validation/mounted-scrub-workers/run.py "$1" workers \
    --codec zstd --kill-after-sync
' sh /absolute/path/to/tidefsctl
```

The compressed fixture does not inject codec faults. The separate
`--damage` mode corrupts uncompressed member bytes and checks that scrub
reports the damage without writing back.

## Release the owner during a pinned read-only wave

A fresh Linux FUSE open and exact 256 KiB direct read finished while a
`pool scrub --json` worker was held before its member payload read. The
old build already shared its read-only member pin but held the Pool lock
through the worker join. The experiment keeps the mount registry guard
and the exact one-slot member lease. It releases the Pool lock only for
the existing bounded worker batch, joins it, then checks the root,
inode-map identity, and placement epoch before folding ordered results.
Manifest selection, strict fallback and failure reporting still take the
owner. No foreground path, repair authority, or on-disk format changes.

Three alternating pairs ran on Linux `7.0.0-44-generic` against disposable
256 MiB file members. The candidate finished before release in all three
pairs (5.862–48.826 ms); the stock read-only and candidate writable arms
waited for the 500 ms gate. All seven scans reported 26 clean blocks and
no repair. After killing each owner, fresh imports returned both full
files exactly. The read-only members were unchanged. A separate damage
case reported chunks 1 and 5 in order, left the damaged image unchanged,
and passed after restoration. Root scope refused covered, detached, and
child-only mounts; it still scanned a visible root attached after a
child. A `data-policy` build also verified Zstd records and returned
exact content through the existing strict fallback.

The held test isolates one software wait. It does not show service on a
saturated device. In nine alternating unheld pairs of 8 MiB scrubs, the
median of the run medians was 58.714 ms stock and 55.106 ms candidate.
The median paired ratio was 1.027, with the candidate slower in six of
nine pairs. Pair ratios ranged from 0.461 to 1.637. Keep the runtime and
fixture on `experiment/detached-read-only-scrub`; this is not a scrub
speedup or a foreground service guarantee. Before integration, use an
unheld mixed-load comparison with a stable foreground-only control.
Retain separate accounting for receipt selection, payload verification,
foreground completions, and scrub work. A writable path still needs its
own lifetime and reuse proof.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Stock source | `746c41290141458b259f02e05f237be2edce9d5f` |
| Experiment with mounted fixture | `b14d6d156c5ad9cdf250a66dd02f61bbcc4e2e07` |
| Rocq wave model, compiled and checked | `4be2871210aac21ae0879558164e954ed215337b` |
| Stock CLI | `775633434d59615e9025cff60e7bb78930bd0b35c2095a7f001bd9fdf925ae2b` |
| Candidate CLI | `8b159f881009c678020e922f9d571f1521f134545edeea02216cd2b55fa6c41d` |
| Candidate with `data-policy` | `d8f2f6ecdb069872e16619f1831d8abff8bd97c56f202fb8f28f8857aded65ec` |
| Held and failure controls | `d140f0d2ba550726f8a4bc48e0d39a24e79f3d30dd81f5e4dbdddce84468d57b` |
| Unheld timing, first block | `01e5298aec87f9aaf33bec87ae053a79c88076bec47679d947e44e0010f847c2` |
| Unheld timing, second block | `82a14fff22cd424f2c614d789c7f278ba896242b41ef796af8e3e741446fa5a3` |
| Unheld timing, third block | `c9bd5dc208c5312ca4f23741553f6722ef8feffceeb379c3f614f999256d7439` |

### Unheld foreground control missed its deadlines

Use a viable foreground-only control before comparing mixed service. On
Linux `7.0.0-44-generic`, a single client opened the guard file, read an
exact 256 KiB range with `O_DIRECT`, and closed it for each offer. Each
build ran two 2-second trials per offer period without scrub. The pilot
required no more than 1% deadline misses in each trial at the chosen
period. Latency starts at the planned offer and includes any backlog.

| Offer period | Stock misses per trial | Candidate misses per trial | Guest CPU steal across trials |
| --- | --- | --- | --- |
| 5 ms, 400 offers | 108, 370 | 137, 327 | 23.8–34.9% |
| 10 ms, 200 offers | 185, 12 | 93, 5 | 13.9–37.4% |
| 20 ms, 100 offers | 9, 4 | 21, 25 | 10.7–22.4% |

No period passed, so the matched mixed-service matrix did not run. CPU
steal is a guest-wide counter, not a per-read explanation. The one mixed
setup check completed 89 clean scans, but it has no matched control and
does not qualify either build. All pilot trials reopened both files
exactly and left the read-only member images unchanged. The runtime
remains experimental.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Stock source, exact candidate parent | `24dffda273215663646bf968daa3071c2f12a3d8` |
| Stock CLI | `ed239c1cbac2fc6bb5f31bb4a01d18344f86d31632bae393836c850d51c92163` |
| Candidate CLI | `8b159f881009c678020e922f9d571f1521f134545edeea02216cd2b55fa6c41d` |
| All foreground-only pilot trials | `2e51e5ea7be1ce9d0d65abafdb64db652c5f29a7780fa3740e3f29ff69e0bccf` |
| Setup checks | `aa7149746cd1d1463f69dd875b0a39be3093e1f878cc01dc471d72441c01af0d` |
| Input manifest | `a9f8ead1a872c59447254984e655af4cecf8e8c04b9c3ae4c6aab19648047a9b` |
