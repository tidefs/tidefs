# Local FUSE read and write overlap

Run this test only as root in a disposable Linux FUSE guest. It needs a
normal dynamically linked `tidefsctl`, a C compiler, Python 3, `/dev/fuse`,
and an existing private scratch directory on an ordinary local filesystem.
The script creates and removes its own file member and mounts. Do not pass an
operator's mount as scratch.

```sh
python3 validation/local-read-progress/run.py /path/to/tidefsctl /var/tmp same
python3 validation/local-read-progress/run.py /path/to/tidefsctl /var/tmp child --require-overlap
python3 validation/local-read-progress/run.py /path/to/tidefsctl /var/tmp child --read-first --require-overlap
python3 validation/local-read-progress/run.py /path/to/tidefsctl /var/tmp child --replace-child-before-write
```

## Keep buffered owner hits moving on a fixed mount

Run `fixed-read.py TIDEFSCTL SCRATCH MODE` as root in a disposable Linux
mount namespace with a fresh private tmpfs at `/run` and an empty
`/run/tidefs` directory. The script creates three host worker slots and
imports its disposable Pool with `--active-worker-limit 3`. Use a
scratch directory outside `/run`.

Use `serial` with `tidefs/tidefs@aa6da6978` and `progress` with the
candidate. Use `without-credit` with the candidate to set the Pool's
worker limit to zero. The test holds the payload of an aligned 256 KiB
`O_DIRECT` read on a fixed `ro,noatime` import. A second, already-open
file drops its kernel page and issues one buffered read on the same
mount. The caller must receive exact bytes, and the Pool's hit counter
must advance by one. The direct read must not reply before release. On
`progress`, the interposer only accepts a hold on a Pool read worker.
After closing both descriptors, the test exports and reimports the
Pool and checks both files.

On Linux 6.8.0-147, with one sparse member, the candidate completed both
buffered hits while the direct read was held. The baseline and the
no-credit control waited for the one-second gate.

| Sequence | Build and credit | Hit before release | Buffered `pread` |
|---:|---|---|---:|
| 1 | Baseline, 3 slots | No | 1,005.971 ms |
| 2 | Candidate, 3 slots | Yes | 0.233 ms |
| 3 | Candidate, 3 slots | Yes | 0.210 ms |
| 4 | Baseline, 3 slots | No | 1,005.399 ms |
| 5 | Candidate, Pool limit 0 | No | 1,011.070 ms |

These times include the deliberate hold for serial runs. They measure
whether buffered I/O makes progress, not the throughput of direct I/O
or a comparison with OpenZFS or Ceph. The interposer cannot hold the same
boundary inside those filesystem carriers. The 155 focused adapter and
four local filesystem tests passed. Clippy passed with existing warnings,
and Rocq checked `CachedWholeFileRead.v`.

### Verify fixed-read activity in Pool status

Add `--check-activity` to `progress` and `without-credit` to check Pool
and dataset status in text and JSON. During a held read, `progress`
requires one deferred read and one pending job. A second read on the
same direct handle takes the inline path and increments
`fixed_reads_inline_busy`. After release, the pending count returns to
zero while the activity counts remain. With worker credit disabled,
`without-credit` increments only `fixed_reads_inline_unavailable`.

Add `--direct-only` to `progress --check-activity` to skip the buffered
payload fill. The dataset appears under `uncharged_history` in JSON
while its worker runs and after it completes. The read does not create
a resident payload entry. Both files must still reopen with exact bytes.

### Check progress beside a fixed buffered miss

Use `fixed-read.py TIDEFSCTL SCRATCH MODE --buffered` in the same private
mount namespace. The script holds member I/O for a cold, buffered read
of a file with unaligned EOF, drops the kernel's pages for a different
warm file, and reads that file on the same mount. The cache and worker
counters distinguish an owner hit from a Linux page-cache hit.

On Linux 6.8.0-147, run `serial` against `tidefs/tidefs@916746ea9`
and `progress` against the worker build. The warm read took 1.011 and
1.008 seconds on the baseline, waiting for the test to release the cold
read after one second. On the candidate it took 0.537 and 0.278 ms while
the cold read was still held. The candidate's `without-credit` control
waited for release and took 1.012 seconds. These timings measure progress
under an induced stall, not ordinary read throughput.

Add `--whole` to `progress --buffered` to check a 128 KiB whole-file
fill. Drop the Linux pages and check that the next read hits the daemon
cache with exact bytes and no new fill.

### Check progress beside two fixed buffered misses

Run `two-fixed-buffered.py TIDEFSCTL SCRATCH MODE` in the same private
mount namespace. Use `baseline` with `tidefs/tidefs@309f41c6d` and `two`
with the candidate. The test holds two 128 KiB buffered reads on separate
files and drops the Linux page for an unrelated warm file on the same
mount. It checks Pool status while both jobs are pending, releases the
second job first, then checks exact bytes, EOF, fills, and fresh reopen.
Use `pool-credit` and `host-credit` to withhold the second worker credit
at each level. The second miss should fall back inline in both controls.

On Linux 6.8.0-147, the warm read finished in 0.44–0.50 ms while both
misses were held. The baseline and both credit controls waited for the
test to release the member I/O after about one second.

A separate unstalled comparison used two batches per build and mode.
Each batch scanned 64 MiB with 512 KiB `pread` calls. Scan-only throughput
rose from 106–118 to 127–131 MiB/s on this guest. The worker handled all
512 FUSE misses per candidate batch; the baseline sent about half inline.
With a concurrent warm reader, throughput was 122 MiB/s before and
112–123 MiB/s after. The test does not establish a mixed-load gain or
compare other filesystems.

### Check progress beside a fixed buffered page miss

Run `fixed-buffered-page.py TIDEFSCTL SCRATCH MODE` in a private runtime.
Use `baseline` with `tidefs/tidefs@5adc070cb5`. With the candidate, use
`page` and `no-credit`. Warm one file and hold the member read for a full
4 KiB page in another. The `page` run must finish a warm owner hit before
release; the two controls must wait. Check the pending reply count and
then verify the fill, the next cache hit, the short EOF, and a fresh
reopen. The check does not apply to a writable or guest mount.

On Linux 7.0.0-44 the warm hit took 0.69 ms while the member read
was held. The baseline and the no-credit control took about 1 s,
matching the time the test held the read. The existing two-request
128 KiB fixture passed with the same build.

For the unstalled comparison, each fresh read-only import read 96
4 KiB pages, one per 128 KiB chunk, from the same file. The mixed
batches paired each scan read with a warm read of another file after
Linux page-cache advice. Across three batches per build, warm p95
fell from 1.12–1.13 ms to 0.12–0.15 ms. Cold-only throughput ranged
from 3.64–5.21 MiB/s before and 4.51–5.40 MiB/s after with zero worker
handoffs on both builds. These ranges overlap. The mixed result
measures overlap on one guest, not filesystem parity.

### Check progress beside a short final page

Add `--tail` to `fixed-buffered-page.py` to hold a 4 KiB read with
exactly 2 KiB remaining. Use `baseline` with `tidefs/tidefs@1583c52035`
and `page` and `no-credit` with the candidate. Verify the short reply,
the cached repeat, EOF, and a fresh reopen. A separate 2,047-byte tail
must stay inline even after a warm hit.

On Linux 7.0.0-44 the warm hit took 0.20 ms while the member
read was held. The baseline and the no-credit control waited for the
one-second release. The original full-page check passed on the same
build. This measures progress during a held read, not ordinary
stream throughput or a filesystem comparison.

### Check progress with both retained views occupied

Run `fixed-buffered-page.py TIDEFSCTL SCRATCH MODE --overflow`. Use
`baseline` with `tidefs/tidefs@ed3101c49e` and `page` with the candidate.
Keep two unrelated files open with retained manifests, then hold a
member read for a third file. Check that the warm hit finishes before
release, the temporary view charge returns to baseline, and the two
retained manifests do not change. Check exact bytes and a fresh reopen.

On Linux 7.0.0-44 the warm hit took 0.14 ms while the member read
was held. The baseline waited for the one-second release. The transient
view added 578 bytes of inode-state charge while the worker was held
and returned the charge on completion. The existing two-worker and
no-credit tests also passed. This measures progress during a held
read, not steady throughput.

### Measure an unstalled scan with both retained views occupied

Run `fixed-overflow-compare.py BEFORE AFTER SCRATCH` in a private runtime
on a disposable Linux host with no other imported ZFS pools. Use the same
release build configuration for `tidefs/tidefs@ed3101c49e` and
`tidefs/tidefs@a2f634dfe4`. The comparison used test builds of these
patches, whose runtime sources differ only in the temporary-view change.

Each of six rounds per carrier used a fresh read-only import, with one
128 KiB member chunk per sampled 4 KiB offset. The fixed shuffle sampled
128 distinct chunks in a 16 MiB file. Two more files occupied TideFS's
retained views. In mixed rounds, another reader advised away a warm
file's Linux pages before each read. Both readers checked the exact
bytes. The scan had no held member read or fault injection. The scan
rate includes synchronization with the warm reader in mixed rounds.

Linux 7.0.0-44 used the ordinary `/dev/fuse` carrier and OpenZFS 2.4.1
(kernel module) with BLAKE3, 128 KiB records, compression off, and no
atime. Each carrier used a fresh file-backed member on the same guest.

| Carrier | Warm p95 in mixed rounds, median (range), µs | Mixed scan, median (range), MiB/s | Scan alone, median (range), MiB/s |
| --- | ---: | ---: | ---: |
| TideFS before | 1356.1 (923.7–1715.5) | 3.43 (2.19–4.13) | 3.71 (2.71–4.50) |
| TideFS after | 178.0 (134.3–256.3) | 3.23 (2.42–3.47) | 4.13 (3.12–4.62) |
| OpenZFS | 47.9 (30.2–138.7) | 3.50 (1.43–3.75) | 3.49 (1.89–3.79) |

The TideFS candidate improved warm p95 in all six paired mixed rounds.
It handed off 127 or 128 scan reads per mixed round and none when the
scan ran alone. Each TideFS build had the higher mixed scan rate in
three rounds. The samples show TideFS misses at all 128 scan offsets,
but OpenZFS had 119 ARC demand misses in each batch, so the scans do not
represent identical raw I/O. Advice did not purge the host's caches.
This comparison covers local reads only. It does not measure Ceph,
failover, memory pressure, or matched cache sizes.

### Compare fixed mixed reads with CephFS and OpenZFS

Use a disposable Linux QA guest with Ceph monitor, manager, metadata
server (MDS), storage daemon (OSD), CephFS kernel and FUSE clients, and
OpenZFS installed. Leave host service units and `/etc/ceph` alone. Run
from the repository root as root, with an absolute TideFS binary path
and an existing, absolute scratch directory:

```sh
unshare --mount --propagation private --net bash -ec '
    mount -t tmpfs -o mode=0755,size=4m tmpfs /run
    mkdir /run/tidefs
    exec bash "$@"
' sh validation/local-read-progress/fixed-ceph-reference.sh TIDEFSCTL SCRATCH 4
```

The fixture checks that only loopback is present and no unrelated ZFS
pool is imported. It starts one monitor, one manager, one active MDS,
and one BlueStore OSD with a 2 GiB file-backed member. Both CephFS pools
have one replica. The fixture checks that all placement groups are
active and clean before and after the benchmark. The timed client uses
read-only mounts and a CephX identity with read-only permissions. The
fixture stops its daemons and leaves the disposable scratch files for
inspection. Do not reuse the generated keys.

Each carrier reads the same files at the same offsets as the unstalled
scan above. Four rounds rotate both mode and carrier order. Each batch
starts with a fresh read-only mount, not a cold server or disk. The 128
scan reads sample one 4 KiB page per 128 KiB region. In mixed rounds a
second reader also samples a warm file, with Linux page-cache advice
before each read. Every reply and the scan's EOF must match. Scan rates
include the two readers' synchronization in mixed rounds.

The guest used Linux 7.0.0-44, TideFS from the verified-frame change
(`tidefs/tidefs@93d6b968ee`), the OpenZFS 2.4.1 kernel module, and Ceph
19.2.3 services and FUSE client. The kernel CephFS client ran on the
same Linux kernel as the other carriers.

| Carrier | Warm p95 in mixed rounds, median (range), µs | Mixed scan, median (range), MiB/s | Scan alone, median (range), MiB/s |
| --- | ---: | ---: | ---: |
| TideFS | 181 (149–215) | 3.72 (2.93–3.94) | 4.13 (2.33–4.84) |
| OpenZFS | 41 (30–43) | 3.67 (3.46–3.90) | 3.83 (3.63–4.24) |
| CephFS kernel | 784 (711–1898) | 5.34 (3.78–5.53) | 5.34 (4.39–6.85) |
| CephFS FUSE | 700 (678–783) | 3.07 (2.75–3.46) | 3.65 (3.29–3.81) |

The TideFS owner-cache hit stayed below both CephFS clients' warm-read
p95 ranges, while OpenZFS stayed below TideFS. Kernel CephFS had the
highest median scan rate in both modes. Its mixed scan range overlapped
TideFS and OpenZFS. TideFS logged one owner-cache hit per warm read and
127–128 worker handoffs per mixed scan. No CephFS counter was matched to
these owner counters. Page advice may act differently on each carrier;
these are client-observed times, not equivalent physical I/O. The run
leaves Ceph services up between batches and does not measure network
hardware, replica overhead, failover, or matched cache sizes.

### Check reuse within a verified fixed frame

Run `fixed-verified-window.py BEFORE AFTER SCRATCH` in a private runtime.
Repeat a 4 KiB page before requesting seven nearby pages. Check bytes,
reply size, and the number and size of fills. At a frame boundary,
check that a fill covers only the two remaining pages. The next frame
must miss. An isolated page gets no fill. The test samples the live
Pool charge and checks the short tail and EOF after a fresh import.

On Linux 7.0.0-44, the baseline (`tidefs/tidefs@a2f634dfe4`) missed on
216 requests per 24-file nearby round. The candidate missed on 48 and
served 168 from the owner cache. Window data grew from 96 to 768 KiB per
round. The median sum of timed `pread` calls fell from 154 to
74 ms over four alternating rounds. Isolated reads filled no
windows on either build, with overlapping times (22–27 ms before and
26–33 ms after). The miss counts describe the owner cache,
not physical device reads. These runs do not compare other filesystems.

### Compare sparse reads at matched width settings

In the same disposable guest and private mount and network namespaces as
above, run `fixed-ceph-reference.sh TIDEFSCTL SCRATCH 6 --chunk-widths`.
Use a release build with the local read path from
`tidefs/tidefs@fcb014e3d9`. Before each batch, reopen the carrier read-only.
The fixture shuffles 128 distinct 4 KiB reads across a 16 MiB file and
uses the same offsets on every carrier in a round. Check exact replies,
the final 97 bytes, and EOF. In mixed batches, pair each scan read with a
read of a warm file. Request `POSIX_FADV_RANDOM` for both files and
`POSIX_FADV_DONTNEED` for the warm range before each paired read. Unlike
the earlier overflow comparison, this mode does not occupy two pinned
views before the scan.

The guest ran Linux 7.0.0-44, OpenZFS 2.2.2 user tools with the 2.4.1
kernel module, and CephFS 19.2.3. TideFS and OpenZFS used 32 or 128 KiB
chunk or record-size settings. OpenZFS used BLAKE3 checksums and no
compression. Both CephFS clients used the same single-replica loopback
service with a 4 MiB stripe unit, stripe count of one, and 4 MiB object
size. Those objects do not represent equivalent on-disk read sizes.

Six rounds rotated carrier and workload order. Scan rates count bytes
returned to the scan reader divided by the batch time. Mixed rates
include coordination with the warm reader.

| Carrier | Width setting | Sparse scan, median (range), MiB/s | Mixed scan, median (range), MiB/s | Mixed warm p95, median (range), µs |
| --- | --- | ---: | ---: | ---: |
| TideFS | 128 KiB | 5.69 (4.78–5.82) | 4.93 (4.15–5.25) | 104 (102–107) |
| OpenZFS | 128 KiB | 6.17 (5.47–6.66) | 5.82 (5.48–6.20) | 45 (26–81) |
| TideFS | 32 KiB | 13.55 (11.37–14.79) | 8.02 (7.97–10.13) | 91 (87–100) |
| OpenZFS | 32 KiB | 14.50 (13.24–15.44) | 13.27 (11.62–13.67) | 30 (24–32) |
| CephFS kernel client | CephFS layout | 8.82 (5.84–9.51) | 6.96 (6.52–7.07) | 573 (531–588) |
| CephFS FUSE client | CephFS layout | 4.41 (4.07–4.75) | 4.02 (3.83–4.15) | 536 (513–576) |

In each mixed batch, TideFS sent all 128 scan reads to workers and
recorded one pinned manifest fill and 127 hits. Both chunk widths released
the manifest on close. OpenZFS recorded 128 scan misses per 32 KiB
batch; the 128 KiB configuration recorded 98–119 demand misses while
scanning the same requested offsets. The OpenZFS counters are host-wide;
there were no other imported ZFS pools. No CephFS client-cache hit counts
were collected. The advice calls do not flush every cache level or
establish equal physical I/O. This run does not compare distributed
throughput, replication cost, or fault tolerance.

At 32 KiB, the sparse TideFS and OpenZFS ranges overlapped. OpenZFS led
mixed scan rate and warm p95 at both matched settings. The 32 KiB TideFS
configuration led both CephFS clients in mixed scan rate in this test.
The default TideFS configuration trailed the kernel CephFS client on
that measure. Keep the 128 KiB default; the earlier full-file scan showed
that narrower chunks can increase member traffic.

### Compare warm reads with and without page discard

Run `fixed-ceph-reference.sh TIDEFSCTL SCRATCH 6 --warm-residency` in the
same private mount and network runtime. This mode keeps the exact mixed
workload above in both arms. One arm asks to discard the warm page
before each pair. The other primes that page once and requests no discard.
Both arms check the scan and warm bytes, the final 97 bytes, and EOF.

The guest used Linux 7.0.0-44, the TideFS read path from
`tidefs/tidefs@cc42e2c686`, OpenZFS 2.2.2 tools with a 2.4.1 kernel
module, and CephFS 19.2.3. CephFS used one replica on loopback with a
4 MiB stripe unit, stripe count of one, and 4 MiB objects. The comparison
does not establish equivalent physical I/O or distributed performance.
The table reports the median (range) across six batches per arm.

| Carrier | Warm p95 with discard, µs | Warm p95 without discard, µs | Scan with discard, MiB/s | Scan without discard, MiB/s |
| --- | ---: | ---: | ---: | ---: |
| TideFS, 128 KiB | 105 (98–115) | 12 (10–16) | 5.03 (4.66–5.40) | 4.52 (3.67–5.49) |
| OpenZFS, 128 KiB | 31 (25–70) | 30 (25–55) | 6.44 (6.04–6.64) | 6.12 (4.79–6.68) |
| TideFS, 32 KiB | 103 (74–141) | 10 (7–17) | 9.73 (8.24–10.48) | 12.63 (9.06–13.80) |
| OpenZFS, 32 KiB | 24 (17–29) | 28 (24–32) | 13.03 (12.06–16.12) | 13.09 (12.54–14.82) |
| CephFS kernel client | 569 (551–624) | 15 (9–18) | 6.56 (5.24–6.95) | 8.16 (7.10–8.56) |
| CephFS FUSE client | 532 (523–570) | 345 (272–355) | 4.02 (3.69–4.17) | 4.17 (3.93–4.48) |

With discard advice, TideFS recorded 128 warm owner hits and dispatched
128 scan requests to workers per batch. Without advice, it recorded no
warm owner payload reads and dispatched no scan reads to workers. The
128 scan misses took the inline path. These counters distinguish the
observed TideFS paths: the faster warm reads did not exercise the owner
cache. The OpenZFS ARC counters did not distinguish the two conditions,
and the fixture does not collect comparable CephFS residency counters.
The advice is not a flush of every cache level.

Without discard advice, 32 KiB mixed scan ranges overlapped for TideFS
and OpenZFS. TideFS at 128 KiB still trailed the kernel CephFS client on
scan rate. These results do not isolate the cost of inline dispatch:
not asking for discard also changes warm-reader coordination. Use both
arms as controls for any future change to worker admission.

### Isolate fixed read worker credit

Run `mixed-read-stages.py TIDEFSCTL SCRATCH --worker-credit --rounds 12
--samples` in the same private mount runtime. Both arms import the same
media with the same binary. A Pool worker limit of three allows optional
workers. A limit of one reserves the foreground lane and refuses the
optional read. Both arms keep the same warm-page discard advice and
check 128 sparse reads, 128 warm reads, the file tail, and EOF per batch.
This mode runs without tracing. It compares the complete paths, including
the different manifest handling, rather than pricing only the handoff.

On Linux 7.0.0-44 with the TideFS read path from
`tidefs/tidefs@cc42e2c686`, the admitted arm deferred all 128 scan reads
per batch. The control reported 128 Pool credit refusals per batch and
served the scan inline. The table shows medians (ranges) across twelve
batches per configuration. Each p95 comes from one batch.

| Chunk width | Worker credit | Batch time (ms) | Scan p95 (µs) | Warm p95 (µs) |
| --- | --- | ---: | ---: | ---: |
| 32 KiB | Admitted | 51.70 (44.82–62.16) | 401.29 (336.57–482.87) | 98.13 (69.81–170.36) |
| 32 KiB | Refused | 43.45 (39.74–55.39) | 323.91 (262.14–392.79) | 302.05 (267.55–405.99) |
| 128 KiB | Admitted | 93.69 (89.06–118.04) | 746.78 (697.76–1118.68) | 95.76 (84.27–121.16) |
| 128 KiB | Refused | 92.77 (91.19–121.99) | 723.15 (675.07–1089.07) | 705.93 (688.61–1067.64) |

The batch ranges overlapped. Worker admission lowered warm p95 at both
widths, but it did not lower batch time. To check progress instead of
aggregate timing, run `fixed-buffered-page.py TIDEFSCTL SCRATCH page`
and repeat with `no-credit`. The fixture holds a member transfer after
it starts and sends a separate warm request that must reach the owner.
In three paired trials, each worker arm returned exact warm bytes in
133–138 µs while the member read was still held. Each inline arm waited
for the fixture to release the gate after one second. This proves
progress in the controlled hold; one second is not a measured storage
stall. Leave the kernel page and worker admission policies unchanged.

### Check metadata progress with a resident warm page

Run `fixed-buffered-page.py TIDEFSCTL SCRATCH page --metadata resident`
in the same private mount runtime. Repeat with `--metadata primed`.
Both arms give the Pool the same worker credit and keep the warm file's
page resident while holding a sparse read from another file at its
member transfer. The primed arm drops the page once before the held
read and rereads it to produce one owner hit. After the member reaches
the gate, the fixture reads the resident page and issues `getxattr` on
that descriptor. The extended attribute request enters the owner even
though the page read does not. The fixture checks the exact data and
attribute value, the scan's tail and EOF, and a fresh read-only import.

Four pairs alternated arm order on Linux 7.0.0-44 with the TideFS read
path from `tidefs/tidefs@cc42e2c686`. The held sparse read was inline
in the resident arm and deferred in the primed arm. No warm payload
read reached the owner during the hold in either arm.

| Before the hold | Resident read range (µs) | Metadata before release |
| --- | ---: | ---: |
| No owner hit | 22–34 | 0 of 4 |
| One owner hit | 27–60 | 4 of 4 |

With a worker, the metadata reply took 86–100 µs while the member read
was still held. In the inline cases, it waited for the fixture's
one-second release. This is a progress test, not a measurement of
ordinary metadata latency or of a physical disk stall. The preceding
credit comparison still applies: dispatch can add cost on an isolated
scan. No runtime policy changed.

### Check a fixed read after a metadata reply

Run `fixed-buffered-page.py TIDEFSCTL SCRATCH page --metadata foreign`
in the same private mount runtime. This arm reads an extended attribute
on the warm descriptor before the sparse read. The page stays resident.
After the member transfer reaches the gate, a second attribute read
must finish before release. On Linux 7.0.0-44 it did so in all four
trials, without a prior owner payload hit. The replies took 95–125 µs
while the transfer was held. Treat these times as a progress check,
not as a distribution of ordinary metadata latency.

Use `resident`, `same`, `aged`, `failed`, and `no-credit` to check the
inline controls. `same` reads the attribute on the sparse file itself;
`aged` waits 50 ms; `failed` reads a missing attribute. `no-credit`
records the ordinary Pool credit refusal. `primed` checks that the
original payload-hit path still works. Each arm checks both file data
and the exact attribute value after a fresh import.

For the timing comparison, run `mixed-read-stages.py ORIGINAL SCRATCH
--compare CANDIDATE --rounds 12 --samples` with and without `--isolated`.
The original came from `tidefs/tidefs@dc45e05c6d` and matched the
binary used for the earlier progress checks byte for byte. Both builds
used the same media and the same advice within each batch. Each of the
three comparisons below ran 12 alternating pairs per width. The isolated
rerun also reversed the starting build. The table shows batch medians
and ranges in milliseconds.

| Workload | Chunk width | Original | Candidate |
| --- | ---: | ---: | ---: |
| Isolated | 32 KiB | 33.59 (32.28–52.74) | 33.98 (31.69–50.97) |
| Isolated | 128 KiB | 86.40 (82.88–102.72) | 86.36 (83.90–113.42) |
| Isolated, reversed | 32 KiB | 36.19 (32.35–49.94) | 33.33 (32.17–57.64) |
| Isolated, reversed | 128 KiB | 86.19 (84.01–110.18) | 87.58 (84.99–107.51) |
| Mixed | 32 KiB | 47.92 (44.11–60.54) | 48.65 (44.44–61.71) |
| Mixed | 128 KiB | 100.73 (91.97–121.23) | 99.11 (92.32–117.82) |

The first timing pass raised an isolated 128 KiB slowdown concern
(93.28 to 103.60 ms). It did not repeat after rebuilding the baseline
or after reversing the starting order. Isolated scans stayed inline;
the ranges overlap in every comparison. The mixed comparison has no
metadata stream. It checks the existing warm-hit path, not throughput
under repeated attribute reads.

### Measure inode-cache pressure with extended attributes

Use the disposable Ceph reference setup described above. Under the same
private mount and network namespaces and fresh `/run`, run
`fixed-ceph-reference.sh TIDEFSCTL SCRATCH 8 --xattr-scan`. The fixture
creates 32 warm files and 192 scan files. Each file has two unrelated
16 KiB attributes and one 128-byte value that the reader checks in full.

Each read-only mount runs a first pass and two warm passes. The scan arm
then reads the 192 other values once. Both arms return to the warm set
and repeat it. The fixture alternates arm order and rotates carrier order
across rounds. TideFS uses the same binary and media with the host cache
slot available or disabled. OpenZFS uses `xattr=sa`; both CephFS clients
use one loopback server and one OSD with one replica. The phases use the
same application requests, not matching cache capacities, I/O paths,
or durability configurations. Reopening a mount need not clear lower
layers or the Ceph server cache.

On Linux 7.0.0-44, TideFS `tidefs/tidefs@4e2445d9c7`, OpenZFS kernel
module 2.4.1, and CephFS 19.2.3 returned 20,480 exact results in 80
mounted batches. Times below are medians of eight per-round p95s in µs.

| Carrier | Warm return without scan | 192-file scan | Warm return after scan |
| --- | ---: | ---: | ---: |
| TideFS with cache credit | 90.6 | 374.5 | 153.3 |
| TideFS without credit | 113.6 | 332.2 | 125.2 |
| OpenZFS | 16.7 | 493.1 | 17.0 |
| CephFS kernel client | 9.8 | 633.8 | 15.4 |
| CephFS FUSE client | 536.1 | 1,435.2 | 612.8 |

With credit and no scan, TideFS hit all 32 records on return. The scan
filled 4,194,300 of 4,194,304 bytes and caused 102 pressure replacements.
All 32 warm records missed and matched frequent-lane eviction history
(B2) on return; only one hit on the next pass. The scan's 192 application
requests generated 576 TideFS probes. Probe hits therefore do not imply
reuse across requests. No allocation maps contributed to these charges.
The results expose a TideFS admission problem for this workload; they do
not establish performance at equal residency or across clusters.

### Rerun the xattr reference with confirmed refills

Run the same `--xattr-scan` comparison with `tidefs/tidefs@823dddc14a`.
On Linux 7.0.0-44, the five carrier and admission combinations returned
20,480 exact results across 80 mounted batches. TideFS saved all 32 warm
records in every admitted scan run and made no pressure replacements
during those scans. These are medians of eight per-round p95s in µs:

| Carrier | Warm return without scan | 192-file scan | Warm return after scan |
| --- | ---: | ---: | ---: |
| TideFS with cache credit | 106.1 | 384.0 | 101.1 |
| TideFS without credit | 115.5 | 348.9 | 146.5 |
| OpenZFS | 6.2 | 502.3 | 9.2 |
| CephFS kernel client | 8.1 | 642.9 | 9.8 |
| CephFS FUSE client | 622.5 | 1,450.9 | 545.3 |

Cache credit helped TideFS on the return, not on the single pass.
The references used the same requests, but not equal cache capacities
or durability configurations. CephFS used one loopback OSD with one
replica. These timings do not qualify a lead over the kernel carriers.

### Pair warm xattr calls with FUSE completions

In the private mount runtime with tracefs available, run
`warm-xattr-roundtrip.py TIDEFSCTL SCRATCH --rounds 4`. The fixture warms
32 named files, then checks 256 exact xattr replies per phase. It runs
both tracing states and both TideFS cache admission states. The tracer
uses a private instance and the monotonic clock. It pairs send and end
by connection and request ID, rejects dropped events, and requires one
`GETXATTR` submission per traced call from the test process. Keep these
trace timings separate from the cross-carrier comparison.

With inode credit, all 1,024 traced calls hit the owner ARC. The median
of the per-round p50s was 81.1 µs for the whole call, 39.0 µs between the
FUSE events, and 42.3 µs outside those events. The median per-round
fraction inside the interval was 47%. The traced p95 medians were
94.3 µs for the call and 46.0 µs between events. Without credit, the
traced call p95 was 101.1 µs. The untraced phases were noisy: their p95
medians were 97.1 µs with credit and 92.6 µs without. They do not show
a steady-warm latency win from adding the cache.

The FUSE interval includes time waiting for the daemon, request
transport, and processing. The rest can include pathname work and
resumption of the caller. The trace does not partition CPU time by
subsystem. Removing owner record lookup alone cannot remove the
observed round trip.

### Split warm xattr latency at the daemon boundary

Run `warm-xattr-stages.py TIDEFSCTL SCRATCH --rounds 4` in the same
private mount runtime, with the FUSE, syscall, and scheduler events in
tracefs. The fixture keeps both pathnames and open descriptors for the
same 32 files. It alternates which one runs first and measures each
with tracing enabled and disabled. All 4,096 calls returned exact bytes
and each phase recorded 256 owner inode hits and zero misses.

The fixture matches one FUSE request per traced call by connection
and request ID. It uses the completing daemon thread, request size,
and `/dev/fuse` descriptor to bound the interval from the `read`
return to `writev` entry. It rejects ambiguous matches and dropped
trace events. These intervals include any scheduling delays within
those bounds; they do not measure owner CPU time.

On Linux 7.0.0-44 with `tidefs/tidefs@823dddc14a`, the medians of
four traced run p50s were:

| Interval | Pathname | Descriptor |
| --- | ---: | ---: |
| Caller start to request submission | 8.5 µs | 4.4 µs |
| Submission to daemon read return | 29.5 µs | 32.5 µs |
| Daemon read return to reply submission | 4.0 µs | 4.5 µs |
| Reply submission to kernel completion | 2.0 µs | 3.0 µs |
| Kernel completion to caller return | 34.1 µs | 33.2 µs |

Within that last interval, the wait to the observed caller switch-in
was 27.5 µs for pathnames and 27.0 µs for descriptors. Untraced whole-call
p95 medians were 96.2 and 87.9 µs, respectively. Neither mode avoids a
FUSE exchange. Even eliminating the measured owner interval would leave
the waits around it. This local trace does not compare the carriers or
predict scheduling costs on other hosts.

### Compare mounted directory listings

Use `fixed-ceph-reference.sh TIDEFSCTL SCRATCH 8 --directory-listings`
with the same private mount and loopback network setup as `--xattr-scan`.
The fixture reads a directory of 1,024 regular files with distinct names
and varied modes and sizes. It times a names-only listing and a listing
that requests each child's attributes. The check compares all names and
verifies file type, mode, link count, and size for the attribute listing.

On Linux 7.0.0-44 with `tidefs/tidefs@684402323e`, eight rounds checked
737,280 entries across 80 timed batches. Each batch starts with a fresh
read-only mount and includes one first listing and eight repeats. The
first result is mount-cold, not a cold device or Ceph server. The warm
columns report the median of per-batch p95s; with eight repeats, each
batch p95 is its maximum. All values are in milliseconds.

| Carrier | First names | Warm names p95 | First attributes | Warm attributes p95 |
| --- | ---: | ---: | ---: | ---: |
| TideFS buffered | 3.65 | 0.52 | 187.82 | 7.62 |
| TideFS strict | 3.86 | 2.29 | 392.02 | 388.02 |
| OpenZFS | 3.88 | 0.59 | 35.50 | 6.89 |
| CephFS kernel client | 23.79 | 0.53 | 28.50 | 7.69 |
| CephFS FUSE client | 32.60 | 3.47 | 673.82 | 671.43 |

In a separate trace, a warm buffered TideFS listing submitted only
`OPENDIR` and `RELEASEDIR`, even when the caller asked for attributes.
The warm strict attribute listing submitted 2,049 `LOOKUP` and 3,075
`GETATTR` requests, plus eight `READDIR` requests and one `READDIRPLUS`.
The trace counts requests from the test process; it does not time the
owner or count requests generated by other tasks. It suggests that
reducing per-child requests matters more here than saving another copy
inside each directory page. The trace does not show that strict mode
can safely retain those replies.

The carriers served the same workload, with different cache capacities
and coherence policies. The read-only reference does not match durability
or replication: CephFS uses one loopback OSD and one replica. These
results do not establish an overall lead over OpenZFS or CephFS.

### Repeat the directory reference after plus retention

Run the same `--directory-listings` fixture against `tidefs/tidefs@187d944a90`.
The rerun used Linux 7.0.0-44, OpenZFS 2.2.2 userspace with the 2.4.1
kernel module, and CephFS 19.2.3 with one loopback OSD and one replica.
It checked 737,280 entries over 80 timed batches. The first columns
report median first-listing time on a fresh mount, without dropping
media or server caches. The warm p95 columns report the median of
per-batch p95s over eight repeats. All times are in milliseconds.

| Carrier | First names | Warm names p95 | First attributes | Warm attributes p95 |
| --- | ---: | ---: | ---: | ---: |
| TideFS buffered | 5.16 | 0.73 | 25.09 | 11.02 |
| TideFS strict | 5.77 | 3.81 | 523.19 | 602.91 |
| OpenZFS | 4.28 | 0.66 | 41.67 | 11.17 |
| CephFS kernel client | 32.11 | 1.06 | 40.70 | 10.12 |
| CephFS FUSE client | 56.67 | 7.47 | 812.61 | 1026.41 |

Buffered TideFS completed the first attribute listing faster than
all three references in each of the eight rounds. It trailed OpenZFS
on names-only listings and kernel CephFS on warm attribute p95.
In the separate warm trace, buffered TideFS still sent only `OPENDIR`
and `RELEASEDIR`. Strict TideFS still sent 2,049 `LOOKUP` and 3,075
`GETATTR` requests for the warm attribute listing. These times measure
one read-only workload with different cache and coherence policies.
They do not establish an overall filesystem lead or match replication
and durability.

### Trace the first directory listing

Run `cold-directory-trace.py TIDEFSCTL SCRATCH --rounds 4` in the
private Linux mount namespace with tracefs available. The fixture uses
one disposable Pool with the same 1,024 entries as the directory
reference. Each case takes a fresh read-only mount for its first listing
and then repeats the listing on that mount. The trace verifies every
name and, for attribute listings, file type, mode, size, and link count.
It counts FUSE sends from the calling process and rejects dropped events
or sends from a second connection within a case.

On Linux 7.0.0-44 with `tidefs/tidefs@684402323e`, four rounds checked
32,768 entries. Request counts and page order agreed across all four
rounds. Every listing sent one `OPENDIR` and one `RELEASEDIR`, omitted
from the table. The timing column reports the median wall-clock time
with tracing enabled; use the untraced carrier comparison for latency
comparisons.

| Coherence | Listing | Phase | `READDIRPLUS` | `READDIR` | `LOOKUP` | `GETATTR` | Median ms |
| --- | --- | --- | ---: | ---: | ---: | ---: | ---: |
| Buffered | names | first | 1 | 8 | 1 | 2 | 4.09 |
| Buffered | names | warm | 0 | 0 | 0 | 0 | 0.59 |
| Buffered | attributes | first | 5 | 4 | 1025 | 1026 | 189.80 |
| Buffered | attributes | warm | 0 | 0 | 0 | 0 | 7.83 |
| Strict | names | first | 1 | 8 | 1 | 3 | 3.71 |
| Strict | names | warm | 1 | 8 | 1 | 3 | 2.22 |
| Strict | attributes | first | 5 | 4 | 2049 | 3075 | 417.14 |
| Strict | attributes | warm | 1 | 8 | 2049 | 3075 | 394.23 |

The first attribute listing alternated plus and plain requests, starting
and ending with plus, in both modes. The first names-only listing used
plus once, followed by eight plain requests. The warm buffered case
retained both listing and attribute replies in the kernel. The warm
strict attribute case still made 5,124 lookup and attribute requests.
A separate comparison must measure whether requesting plus on every
page helps cold buffered attribute listings enough to justify the extra
work on names-only listings. The trace does not justify changing strict
cache lifetimes.

### Compare adaptive and full directory plus

On Linux 7.0.0-44, compare `tidefs/tidefs@f72f899712` with a trial that
omits `READDIRPLUS_AUTO` only for a fixed, buffered host mount with
kernel directory retention. Both builds still negotiate
`DO_READDIRPLUS`. They use the same read-only Pool member and 1,024-file
fixture. Each of eight paired rounds takes two fresh mounts per build
and listing type. It measures the first listing and four warm repeats
per mount, without tracing. A separate trace checks the request mix and
wire lengths. Across 64 timing batches and 16 traced listings, the
fixture checked 344,064 entries, including type, mode, size, and link
count in the attribute case.

| First listing | Adaptive median | Adaptive p95 | Full plus median | Full plus p95 |
| --- | ---: | ---: | ---: | ---: |
| Names only | 3.28 ms | 3.91 ms | 8.14 ms | 11.25 ms |
| With attributes | 179.16 ms | 213.31 ms | 181.35 ms | 213.13 ms |

The full-plus build sent nine `READDIRPLUS` requests for each first
buffered listing and no plain `READDIR`. First attribute listings still
sent 1,025 `LOOKUP` and 1,026 `GETATTR`, just as with adaptive plus.
The sum of request and reply lengths for those four opcodes increased
from 658,112 to 723,648 bytes. For names only it rose from 140,992 to
255,680 bytes. These counts exclude open, release, and traffic outside
the test process. Strict traces matched the baseline. Both builds
retained warm buffered listings and attributes in the kernel.

The trial did not reduce attribute requests and slowed first names-only
listings. TideFS keeps adaptive plus. These measurements do not identify
why the kernel still resolves the child attributes after full plus.

### Check child lifetimes in directory-plus replies

Run `directory-plus-lifetime.py TIDEFSCTL SCRATCH --rounds 4` in the
private Linux mount namespace. You need tracefs and `strace` access to
the test owner. The three-child fixture lists once, then stats one child
twice relative to the open directory descriptor. It decodes the child
row from the actual `/dev/fuse` plus and lookup replies, and checks its
inode, generation, type, mode, size, and link count. It counts requests
from the test process separately for each stat. Use this fixture for
attribution, not timing; it attaches `strace` to the owner.

On Linux 7.0.0-44 with `tidefs/tidefs@f72f899712`, four rounds across
both coherence modes verified eight listings and 16 child stats. The
plus and lookup replies agreed on identity and attributes in each case.
Both modes gave the plus row zero entry and attribute lifetimes. In
buffered mode, the first stat sent one `LOOKUP` and one `GETATTR`. Its
lookup granted five seconds for the entry and zero for attributes. The
repeat stat sent neither request. In strict mode, both stats sent one
`LOOKUP` and two `GETATTR` requests, and the lookup lifetimes stayed zero.

This explains why page negotiation alone did not eliminate those
requests. Reusing the plus attributes needs its own fixed-mount trial,
with strict behavior and fresh imports as controls.

### Verify fixed directory plus reuse

Run `directory-plus-lifetime.py TIDEFSCTL SCRATCH --retained` in the
private Linux mount namespace. The wire check requires five-second
entry and attribute lifetimes for a real buffered child and checks
that its first descriptor-relative stat sends neither lookup nor
getattr. The strict control retains zero lifetimes and revalidates.
The fixture also edits a child on a writable import, then checks its
new name, mode, size, and contents after read-only reimport.

Use `fixed-plus-comparison.py BASELINE CANDIDATE SCRATCH` to time
fresh and repeated listings, then count requests in separate traced
cases. Both builds use adaptive plus. In two runs of eight and 12 paired
rounds on Linux 7.0.0-44 against `tidefs/tidefs@293769f7f8`, the fixture
checked 851,968 entries across 160 timing batches and 32 traced listings.
All times below are milliseconds. Warm p95 is the median of each
four-list batch's p95.

| Listing | First median before | First p95 before | Warm p95 before | First median with retention | First p95 with retention | Warm p95 with retention |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Names only | 3.62 | 4.50 | 0.53 | 3.82 | 5.56 | 0.52 |
| With attributes | 183.48 | 204.48 | 5.78 | 16.10 | 21.33 | 5.68 |

The first buffered attribute listing sent 2,051 lookup and getattr
requests before and three after. Trace lengths for those operations
and directory reads fell from 658,112 to 255,680 bytes. The kernel
requested nine plus pages instead of five plus and four plain pages,
without a negotiation change. Strict request and byte counts matched.
Warm buffered listings still sent only open and release requests.

The first two names-only comparisons had higher candidate p95s
(4.17 to 5.74 ms and 5.27 to 5.50 ms). A separate 40-block run paired
the candidate with the baseline and interleaved same-build controls.
Candidate p95 was 5.49 ms versus 5.77 ms on the baseline. The two
unchanged groups measured 4.81 and 5.35 ms. The slowdown did not
reproduce in that control; the earlier tail difference remains part
of the result. These are TideFS comparisons, not a rerun of the
OpenZFS or CephFS references.

### Check live directory cache policy

Run `directory-cache-status.py TIDEFSCTL SCRATCH` in the private Linux
mount namespace with tracefs available. The fixture checks
`kernel_directory_cache` in JSON and the corresponding text line.
It mounts a fixed buffered Pool alongside a strict Pool. Only the
buffered Pool counts toward both retention policies. After a warm
listing, the trace verifies that the buffered Pool received only the
open and release requests for the directory.

The fixture then starts a live Pool without a mount, mounts its root,
and attaches a read-only child. The host mount count goes from zero
to one to two, with neither retention policy enabled. Detaching the
child returns the count to one. Status from the exported device omits
the live policy section.

### Attribute strict directory stat requests

Run `strict-stat-attribution.py TIDEFSCTL SCRATCH` in the private Linux
mount namespace with tracefs and `strace` access to the disposable
owner. Both cases use `scandir` and stat each child without following
symlinks. One passes a pathname; the other opens a directory descriptor
for each listing and passes it to `scandir`. The timed region includes
that open and close. A separate trace joins requests from the test
process to the owner-side FUSE headers by request ID and attributes them
using the target inode and, for lookup, the name.

On Linux 7.0.0-44 with `tidefs/tidefs@258a6c39cc`, six paired rounds
measured five warm listings per case. Including eight separate traced
listings, the fixture checked 69,632 entries. The trace counts below
matched on both strict imports. The buffered controls issued only one
`OPENDIR` and one `RELEASEDIR` with either call form.

| Strict listing, 1,024 children | Pathname | Directory descriptor |
| --- | ---: | ---: |
| Mount-root `GETATTR` | 1,025 | 1 |
| Listing directory `LOOKUP` | 1,025 | 1 |
| Listing directory `GETATTR` | 1,026 | 1,026 |
| Child `LOOKUP` | 1,024 | 1,024 |
| Child `GETATTR` | 1,024 | 1,024 |
| Total lookup and attribute requests | 5,124 | 3,076 |
| Median of batch medians (ms) | 627.50 | 415.49 |
| Median of batch p95s (ms) | 795.84 | 555.87 |

The descriptor avoids resolving the full pathname for each child, but
does not remove the remaining directory and child revalidation. The
batch timings varied across rounds; use the trace to attribute requests,
not to infer owner processing time. No runtime policy changed.

### Time strict descriptor-relative stat stages

Run `strict-stat-stages.py TIDEFSCTL SCRATCH` in the private Linux mount
namespace with tracefs available. The fixture primes 128 files and
stats them relative to an open directory descriptor. It alternates
traced and untraced batches and verifies file type, mode, size, and
link count. It measures the actual FUSE requests on a monotonic clock:
request send, completion of the daemon read, entry to the daemon's
reply syscall, kernel request completion, and caller scheduling.

Two runs on Linux 7.0.0-44 with `tidefs/tidefs@258a6c39cc` checked 5,120
stats, including 2,048 traced strict stats and 512 traced buffered
controls. Every traced strict stat sent the directory `GETATTR`, child
`LOOKUP`, and child `GETATTR` in that order. The buffered controls sent
no FUSE request during the stat batch. The table gives the range across
the two runs, each reported as the median of four traced batch medians.
Times are in microseconds.

| Request | Send to daemon read | Daemon read to reply submission | Reply submission to kernel completion | Kernel completion to caller scheduled |
| --- | ---: | ---: | ---: | ---: |
| Directory `GETATTR` | 136.5–193.0 | 14.0 | 4.0–5.0 | 139.8–181.2 |
| Child `LOOKUP` | 133.5–198.0 | 25.5–26.0 | 5.0 | 125.8–161.0 |
| Child `GETATTR` | 128.8–218.8 | 13.5–14.5 | 4.0–5.0 | 125.5–188.0 |

The owner read-to-reply interval was smaller than either handoff for
all three requests in both runs. The handoff intervals include time
outside the daemon; the trace does not isolate a particular scheduler
or queue as the cause. Untraced strict syscall batch medians ranged
from 0.91 to 4.55 ms on this guest. Use these results for attribution,
not as a steady-state latency baseline or a claim about a different
carrier. Strict coherence is unchanged.

### Check overlapping fixed reads

Run `fixed-overlap-read.py TIDEFSCTL SCRATCH --rounds 6` in the private
Linux mount namespace with tracefs and a C compiler. Each case takes a
fresh read-only import. Two callers open the same file independently
and read one aligned 128 KiB range each. The fixture holds the first
member read, then starts the second caller on the same range or a
disjoint range. It traces both callers' FUSE requests and releases the
second member read first if that read reaches the gate.

On Linux 7.0.0-44 with `tidefs/tidefs@258a6c39cc`, six rounds checked
48 exact reads across 24 fresh mounts. All rounds matched these results:

| Read mode and range | FUSE reads from both callers | Second reached member path and finished before first release |
| --- | ---: | --- |
| Buffered, same range | 1 | No |
| Buffered, disjoint ranges | 2 | Yes |
| `O_DIRECT`, same range | 2 | Yes |
| `O_DIRECT`, disjoint ranges | 2 | Yes |

The disjoint buffered case reported two pending workers. Each direct
case reported one deferred read and one inline read because the direct
slot was busy. The gate held the first transfer, not the owner process.
The result distinguishes FUSE requests and member-path reads on this
fixture; it does not count physical disk I/O or measure throughput.
Sharing overlapping direct reads would make the second caller wait on
the first. No cache or dispatch behavior changed.

### Check owner progress during an inline direct read

Run `direct-inline-progress.py TIDEFSCTL SCRATCH` in the private Linux
mount namespace with tracefs and a C compiler. Each case takes a fresh
read-only import and holds an aligned 128 KiB direct read at the member
transfer. The paired case also holds a disjoint direct read that runs
inline because the direct reply slot is busy. The fixture leaves the
owner process running and traces the caller threads' FUSE requests.

On Linux 7.0.0-44 with `tidefs/tidefs@258a6c39cc`, six paired rounds
checked the results of 54 operations across 12 mounts. The following
completion counts refer to the time before either held read was released.

| Unrelated operation | FUSE requests per operation | Worker held | Worker and inline read held |
| --- | --- | ---: | ---: |
| Kernel-resident buffered read | None | 6/6 | 6/6 |
| Buffered read served from the owner cache | One `READ` | 6/6 | 0/6 |
| Extended attribute lookup | One `GETXATTR` | 6/6 | 0/6 |

Both owner-bound requests reached FUSE while the inline read was held.
They completed after its release, before the held worker resumed. The
Pool counted one owner-cache hit and no new cache fills in each case.
The fixture also verified payloads and the attribute after export and
reimport. This isolates progress across a deliberately held transfer;
it does not measure storage latency, throughput, or physical disk I/O.

### Check warm reads across sibling mounts during a cold read

On one writable local Pool, a cached read finished on the other FUSE
mount in all 12 held-read trials. A cached read on the same mount
waited in all 12. A fresh named cache-only status command returned a
complete sample before release in all 12, whether the cold read ran
on the root or the child.

Run the fixture as root on a disposable Linux guest with a C compiler
and an existing absolute scratch directory:

```sh
unshare --mount --propagation private --net sh -ec '
    mount -t tmpfs -o mode=0755,size=4m tmpfs /run
    mkdir /run/tidefs
    exec python3 -B validation/local-read-progress/sibling-cache-progress.py "$@"
' sh TIDEFSCTL SCRATCH --pairs 3
```

Repeat with `--reverse` to start the hold on the child. Both mounts use
`noatime`. Hold the first qualifying member transfer of an ordinary
buffered 512 KiB read for about one second. Each mount has a distinct
4 KiB warm file. Issue discard advice on both clean file descriptors
before the held arm, then read each file once while the cold read is
pending. Start a shell before opening the FUSE descriptors. During the
hold, tell the shell to start a fresh status command, including name
lookup. Release the member independently of the status command.

Two runs on Linux `7.0.0-44-generic` used the release build from
`tidefs/tidefs@ffc5d4ab3e`. In each arm, the unheld control and the held
pair each added one owner hit per dataset, 8 KiB total. The cold read
returned exact bytes after release; no read used the fixed worker lane.
The host cache slot stayed reserved, and the reported retained charge
stayed at 8,568 bytes with no eviction or sibling grant. Each status
reply identified the same import, sampled both mounts without a busy
or unavailable mount, and provided complete activity. All four files
in each run matched after export and read-only reimport.

The original fixture at `tidefs/tidefs@cf985e0d67` launched the status
subprocess from the process holding the FUSE descriptors, and reported
it pending until release. Changing only the launcher removed that
delay with the same TideFS binary. The original observation does not
show an owner or status-routing stall. The comparison does not locate
the exact wait in the original launch path.

A separate FUSE receiver sufficed for the tested warm hit. This forced
hold does not qualify unheld scan throughput or justify changing
dataset layout. See the [concurrency design](../../docs/design/local-fuse-concurrency.md#separate-dispatch-from-pool-ownership-in-the-progress-test).

| Trial log | SHA-256 |
| --- | --- |
| Root first | `057709cd0a45110e2c1693a77917a5302d620929be7b50e1154b7a04a4d27b46` |
| Child first | `685e267e00521bfe52fca82720e83ffe8c496023209a863ac8cf6bad26234791` |

### Compare a second fixed direct reply slot

The trial changed the completion-slot compatibility check in
`prepare_host_pinned_read`. It let a second direct job use an available
slot only on a fixed host reader with a direct job pending. It did not
mix direct with buffered jobs, change worker credits, or add data cache
admission. The control was `tidefs/tidefs@5a497ae4c4`.

On Linux 7.0.0-44, six rounds per build checked 48 held-read cases. With
both 128 KiB member transfers held, the owner-cache read and xattr
lookup finished before release in all 12 same-range and disjoint-range
trial cases, versus none of 12 baseline cases. A third direct read still
ran inline with both slots occupied. With only one worker permit, the
second read stayed inline and the same owner requests waited. Existing
Pool and host credit, buffered dispatch, close, and reimport checks
passed. These held cases measure progress, not production throughput.

Run `direct-second-unheld.py BASELINE CANDIDATE SCRATCH` in the private
Linux mount namespace to measure direct reads without a hold. Each run
used 12 paired rounds, 48 fresh mounts, and 6,912 checked 128 KiB reads.
Both builds read the same file-backed Pool. The table reports medians of
batch p95 and throughput, and sums of busy inline reads.

| Run | Readers | Baseline p95 (ms) | Baseline MiB/s | Baseline inline busy | Trial p95 (ms) | Trial MiB/s | Trial inline busy |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | 1 | 20.99 | 20.41 | 0 | 18.42 | 23.49 | 0 |
| 1 | 2 | 4.85 | 78.83 | 963 | 12.61 | 57.77 | 3 |
| 2 | 1 | 42.93 | 15.61 | 3 | 19.96 | 23.49 | 0 |
| 2 | 2 | 13.96 | 42.59 | 1,115 | 20.84 | 36.36 | 1 |

Timing varied across rounds, but the two-reader tail and throughput
both regressed in each run. Keep the single direct slot. The result
compares two TideFS builds and does not qualify performance against
OpenZFS or CephFS.

### Check directory page inode projection

Run `directory-kind-projection.py BASELINE CANDIDATE SCRATCH` in the
private Linux mount runtime. The fixture uses one disposable 2 GiB
file-backed Pool and a strict, read-only mount for timing. Both directories
have 2,048 children; one has eight 48 KiB xattrs. Each build lists both
directories from an open descriptor. The fixture checks the exact names,
seek cookies across handles, and the xattr values. A writable rename and
read-only reimport exercise the same checks against the changed listing.

Two runs on Linux 7.0.0-44 compared the projection with
`tidefs/tidefs@435ac7991d`. Each run used eight alternating pairs and
checked 1,048,576 returned entries. Across the two runs, the medians of
per-batch statistics were:

| Directory | Listing p95 before | Listing p95 with projection | 16-list syscall time before | 16-list syscall time with projection |
| --- | ---: | ---: | ---: | ---: |
| Plain | 4.00 ms | 4.09 ms | 48.81 ms | 50.29 ms |
| With xattrs | 5.08 ms | 4.36 ms | 60.88 ms | 51.98 ms |

The plain-directory syscall total moved from 50.59 to 54.64 ms in the
first run and from 48.11 to 47.39 ms in the second. The plain result does
not show a speedup. Inode hit and miss counts were identical in every
paired batch. The fixed, non-strict warm-listing regression still sent
no directory-page requests. This comparison uses two TideFS builds and
does not measure OpenZFS or CephFS.

### Check inode-cache adaptation after a scan

A trial on Linux 7.0.0-44 kept the existing four refusal hints and
separated them by operation on managed read-only local roots. Cold
`LOOKUP` could use free credit but could not authorize a replacement.
At the governor limit, `GETATTR` and `GETXATTR` had to repeat their own
refusal or find eviction history for that inode. The trial left hit
promotion and the governor's byte limits unchanged.

Use the xattr scan workload above, then read the last 32 scan files in
one shuffled order for four more passes. Keep the mount and cache
state intact between phases. Afterward, read each of the first four
files in that order three times in succession, then read the four
once more. Check every value and collect ARC counters after each pass.
The paired trial used the same media and alternated build order across
eight rounds with and without the scan. The unchanged binary was
`tidefs/tidefs@4e2445d9c7`. The trial checked 10,496 replies.

| Observation | Unchanged | Trial |
| --- | ---: | ---: |
| Pressure replacements during one scan | 102 | 0 |
| Old hot set hits on return (32 requests) | 0 | 32 |
| Return median p95 | 145.3 µs | 103.5 µs |
| Scan median p95 | 378.6 µs | 407.6 µs |
| Replacement set hits on its fourth pass (32 requests) | 32 | 0–1 |
| Hits after the immediate-repeat control | 4 | 4 |

The trial protected the old hot set but did not adapt to the new one.
Four refusal keys cannot retain evidence across a pass of 32 distinct
uncached inodes. Immediate repeats still fit. The runtime change did
not land. These results compare two TideFS builds, not new OpenZFS or
CephFS runs.

The follow-up trial charged 4 KiB for 64 buckets of four refusal
keys, with the same four-probe bound. It kept the other keys after a
successful insert. On the same Linux guest and workload, 32 mounted
batches checked 10,496 replies including the immediate-repeat control.
The original hot set kept all 32 hits, and return median p95 was
93.0 µs versus 142.5 µs on unchanged TideFS. Scan median p95 was
378.4 µs versus 369.6 µs; median scan elapsed time was 64.5 ms versus
63.7 ms. Median no-scan return p95 was 91.3 µs versus 90.6 µs.

The larger history supplied enough evidence for 32 replacements on
the first pass over the shifted set. Only one record hit on the next
pass and 10 on the fourth; unchanged TideFS hit all 32. The cache stayed
inside its 4 MiB limit. The result rejects the larger history alone,
not the value of refill evidence, and no policy or new gauge landed.

### Verify confirmed inode refill placement

Run `inode-repeat-placement.py TIDEFSCTL SCRATCH` in the same private
mount runtime. The check fills and reuses a 32-file set, reads 192 other
files once, and checks that all 32 hot records still hit. It then reads
32 of the scan files twice. The first shifted pass exchanges 32 records;
the next pass and a return to the original set each hit all 32. The
fixture checks exact values, the 4 KiB `refusal_history_bytes` gauge in
text and JSON, zero charge with admission bypassed or on the writable
mount, and no reuse of prior refusal evidence after export and import.

On Linux 7.0.0-44, eight paired rounds compared the fixed-root change
with `tidefs/tidefs@4e2445d9c7` on the same media and 4 MiB budget.
All 10,496 replies matched. The unchanged and candidate medians were:

| Observation | Unchanged | Candidate |
| --- | ---: | ---: |
| Post-scan return p95 | 171.1 µs | 99.8 µs |
| No-scan return p95 | 96.3 µs | 101.0 µs |
| Scan p95 | 392.9 µs | 398.3 µs |
| Scan elapsed | 65.5 ms | 67.8 ms |
| Shifted set hits on second pass | 32 of 32 | 32 of 32 |

The same workload with bounded history and recent-lane insertion had
only one hit on the second shifted pass and 10 on the fourth. This
comparison isolates the mounted change's practical tradeoff: faster
return after a scan, with a small cost to the scan itself. It is not
a new OpenZFS or CephFS comparison.

### Attribute inode probes to FUSE requests

In the same disposable private mount runtime, enable tracefs at
`/sys/kernel/tracing` with the `fuse_request_send` event. Run
`inode-probe-trace.py TIDEFSCTL SCRATCH`. It creates a separate tracing
instance, filters events to the caller PID, and pairs requests with
Pool inode ARC counters. It checks exact attribute bytes and removes
the instance on exit. Do not compare timings with tracing enabled.

Use `--check-baseline` with TideFS `tidefs/tidefs@4e2445d9c7` on
Linux 7.0.0-44 to verify the observed request order and counter changes.
Two runs at the 4 MiB limit gave these results:

| Application action | FUSE requests in order | Inode ARC effect |
| --- | --- | --- |
| Open an untouched path with `O_PATH`, then `fstat` | `LOOKUP`, `GETATTR` | Two misses and one pressure replacement |
| Read the xattr on that path | `GETXATTR` | One hit in the recent lane (T1) |
| Read the xattr on a different untouched path | `LOOKUP`, `GETATTR`, `GETXATTR` | Two misses, one pressure replacement, and one T1 hit |
| Read the xattr on a warm descriptor | `GETXATTR` | One hit in the frequent lane (T2) |

A cold pathname call can replace and promote an inode in one syscall.
The trace separates these requests without assuming the owner has access
to the original syscall boundary.

### Check cached allocation-map charges

Run `allocation-map-residency.py TIDEFSCTL SCRATCH` in the same private
mount runtime. Write and sync one file on the Pool root and one on an
attached child. Check that the Pool gauge sums the dataset gauges,
that the charges fit inside `mounted_inode_cache.retained_bytes`, and
that text and JSON agree. Two Linux FUSE runs reported 488 live-map
bytes per dataset, including hash-table capacity.

Remove a hard link, then unlink the last name while holding the file
open. Check the exact file data and wait for last close to release only
its map. Detach the child and check that its charge disappears.
Reimport, verify the surviving file, and check that both gauges start
empty. The focused owner tests also verify the retained-root gauge
against the governor charge, rollback, and last retaining-name removal.
This checks cache memory, not disk reclamation or read throughput.

### Check which fixed reads needed the metadata hint

Run `fixed-buffered-page.py TIDEFSCTL SCRATCH page --metadata foreign
--check-metadata-stats` in the same private mount runtime. While the
worker is held, check that `fixed_reads_deferred_metadata` is one in
the Pool and its active dataset row in text and JSON. The activity
remains one after the read returns, when the pending gauge returns to
zero. Reimport to check that the counter resets.

Repeat with `--metadata both`. This primes both signals, so the read
still defers, but the metadata subset stays zero. `primed` also leaves
it zero. The `resident`, `same`, `aged`, `failed`, and `no-credit`
controls stay inline and do not increment the subset.

### Measure a metadata stream beside a fixed scan

Run `fixed-metadata-stream.py ORIGINAL CANDIDATE SCRATCH --rounds 12`
in the same private mount runtime. Repeat with `--reverse` to change
which build goes first. Use the original local read path from
`tidefs/tidefs@dc45e05c6d` and the metadata hint from
`tidefs/tidefs@242eddbb88`. The script seeds media once per chunk width
and imports it read-only for each untraced batch. The guest used Linux
7.0.0-44.

Each batch checks 128 sparse 4 KiB reads while a separate thread calls
`getxattr` on an open descriptor. The metadata reader checks one value
before the scan starts, then issues another request as soon as the
previous one completes. It stops when the scan finishes. The fixture
keeps the descriptor's data page resident and checks exact attribute
values, scan bytes, the final 97 bytes, EOF, and manifest charge release.
The counters show no owner payload hits during the batch. The original
ran all scan requests inline. With the hint, the owner dispatched all
128 scan requests in each batch to workers.

The table reports batch medians (ranges) across 24 pairs per width.
Each p95 is calculated from one batch.

| Chunk width | Build | Metadata p95 (µs) | Metadata replies/s | Scan (MiB/s) |
| --- | --- | ---: | ---: | ---: |
| 32 KiB | Original | 316 (258–428) | 3,961 (2,699–6,228) | 14.46 (10.12–15.44) |
| 32 KiB | With hint | 93 (74–122) | 13,059 (11,603–15,440) | 10.74 (8.29–12.16) |
| 128 KiB | Original | 719 (672–1,092) | 1,785 (1,329–2,283) | 5.76 (4.36–6.29) |
| 128 KiB | With hint | 89 (75–103) | 13,569 (11,414–15,484) | 4.69 (4.01–5.61) |

Both run orders showed lower metadata latency and lower median scan
throughput with the hint. The metadata reader could issue more operations
when replies sped up, so the two builds did not receive the same number
of metadata requests. This test measures contention with a saturated
metadata reader. It does not isolate worker cost, measure a fixed
arrival rate, or compare other filesystems. No runtime policy changed.

### Put the metadata stream on a schedule

In the same private mount runtime, run `fixed-metadata-stream.py
ORIGINAL CANDIDATE SCRATCH --rounds 12 --rate 4000`. Repeat with
`--reverse` to change the starting build, and at rates of 250 and 1,000
slots/s. Use the same binaries and exact reads as in the closed-loop
comparison. Both builds receive the same slot spacing at each rate;
a scan that takes longer exposes more slots.

The client has one synchronous metadata request in flight. If a reply
or a scheduler delay carries it past a slot, it skips elapsed slots
and issues at most one request in the current slot. `missed_slots`
counts the slots that did not issue a request. `within_slot` counts
replies received by the end of their issue slot. The denominator for
both is `offered_slots`, from the shared start through scan completion.
The scheduled p95 includes the issue delay for requests that ran; it
excludes unissued slots. Read it alongside the on-time and missed
shares. A missed slot is not a filesystem error.

On Linux 7.0.0-44, all 288 batches returned exact values, data, tail,
and EOF. Each rate and width had 24 pairs. The original ran all scans
inline; the hint dispatched all 128 scan reads in each batch. The table
shows medians across batches, before to after. Percentages use all
offered slots in each batch.

| Slots/s | Chunk width | Scheduled metadata p95 (µs) | On time | Unissued | Scan (MiB/s) |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 250 | 32 KiB | 398 → 219 | 100.0% → 100.0% | 0.0% → 0.0% | 14.97 → 11.49 |
| 250 | 128 KiB | 783 → 237 | 100.0% → 100.0% | 0.0% → 0.0% | 5.72 → 5.42 |
| 1,000 | 32 KiB | 395 → 225 | 100.0% → 100.0% | 0.0% → 0.0% | 14.26 → 10.35 |
| 1,000 | 128 KiB | 853 → 218 | 98.9% → 100.0% | 0.0% → 0.0% | 5.21 → 5.06 |
| 4,000 | 32 KiB | 561 → 238 | 11.5% → 94.1% | 16.7% → 1.7% | 11.77 → 8.19 |
| 4,000 | 128 KiB | 1171 → 227 | 4.7% → 97.7% | 63.4% → 0.8% | 4.58 → 4.32 |

At 250 slots/s both builds met every deadline in the median batch.
The hint lowered median scheduled latency but still reduced the 32 KiB
scan rate. At 4,000 slots/s it also reduced the share of unissued slots
at both widths. This test measures one client and one sparse scanner.
It does not set a production latency target or isolate worker overhead.

### Attribute time in mixed TideFS reads

On a disposable x86-64 Linux guest with tracefs and root access, run
`mixed-read-stages.py TIDEFSCTL SCRATCH --rounds 6 --samples` in the same
private mount runtime. Use the unstripped Linux release build with the
local read path from `tidefs/tidefs@fcb014e3d9`. The fixture resolves ELF
symbol addresses and checks that the dispatch probe reports the expected
inode. It creates a private tracefs instance and removes the instance
and its probes at exit. Stop competing workloads before tracing.

Each batch runs 128 shuffled 4 KiB scan reads next to 128 warm-file
reads. Match a client read to its kernel send by caller and time window,
then to completion by FUSE connection and request ID. Use the inode to
identify the adapter turn and the completion thread to link worker
stages. Reject ambiguous matches and dropped trace events. Track inline
reads separately and verify the split against owner status. Check bytes,
the last 97 bytes, EOF, and one pinned manifest fill. This fixture uses
fresh read-only imports and does not change the production binary.

On Linux 7.0.0-44, six alternating traced and untraced batches at each
width served all scan reads on workers. Each table cell is a median over
768 reads; medians of separate stages need not sum to the total.

| Measured interval | 32 KiB warm (µs) | 128 KiB warm (µs) | 32 KiB scan (µs) | 128 KiB scan (µs) |
| --- | ---: | ---: | ---: | ---: |
| Client start to FUSE send | 13.0 | 15.0 | 16.0 | 20.0 |
| FUSE send to adapter entry | 26.0 | 37.0 | 37.0 | 43.0 |
| Adapter entry to FUSE completion | 12.0 | 13.0 | — | — |
| Adapter entry to start of handoff | — | — | 12.0 | 14.0 |
| Start of handoff to worker planning | — | — | 49.0 | 49.5 |
| Manifest and placement planning | — | — | 59.0 | 36.0 |
| Payload read, verification, and assembly | — | — | 156.0 | 547.0 |
| Worker payload return to FUSE completion | — | — | 9.0 | 9.0 |
| FUSE completion to client return | 37.0 | 34.0 | 35.0 | 45.0 |
| Client read, traced | 89.2 | 98.6 | 393.3 | 769.1 |

The handoff interval includes job setup and scheduling; it is not just
queue wait. The payload interval includes member traffic and integrity
checks; it does not separate CPU time from I/O or time off CPU.

| Tracing | 32 KiB warm p95 (µs) | 128 KiB warm p95 (µs) | 32 KiB scan p95 (µs) | 128 KiB scan p95 (µs) |
| --- | ---: | ---: | ---: | ---: |
| Off | 101.1 | 105.0 | 399.4 | 1068.3 |
| On | 118.5 | 124.1 | 488.7 | 1169.2 |

The probes increased observed latency. Use the stage measurements to
locate work, not to subtract a fixed tracing cost. Warm reads spend
most of their time outside the adapter. Scan reads spend the largest
measured interval in payload work at both widths. These are local path
measurements, not a traced comparison with other filesystems.

### Attribute pinned payload time

Add `--payload-stages` to the mixed-read trace above. The extra probes
join the payload and receipt syscalls to the worker that completes each
read. The fixture checks that both descriptors name the disposable
member and that each transfer returns the expected byte count. Entry
and return probes bound the raw frame verifier. In the reference binary,
the compiler inlines placement verification, so its interval also
includes setup for the receipt reread. The last interval includes the
receipt check and reply assembly.

Six traced and six untraced batches at each width passed exact reads,
tail, and EOF on Linux 7.0.0-44. Each batch sent all 128 scan reads to
workers. The table shows medians across 768 traced reads per width.
Medians of individual stages need not sum to the whole interval.

| Worker payload interval | 32 KiB (µs) | 128 KiB (µs) |
| --- | ---: | ---: |
| Payload setup before `preadv` | 5.0 | 8.0 |
| Member `preadv` | 43.0 | 158.0 |
| Transfer return to raw frame verifier | 3.0 | 3.0 |
| Raw frame verification | 89.0 | 269.0 |
| Placement digest and receipt read setup | 25.0 | 87.0 |
| Member receipt `pread64` | 2.0 | 3.0 |
| Receipt read return to payload reply assembly | 12.0 | 11.0 |
| Whole payload interval | 184.5 | 551.0 |

| Tracing | 32 KiB scan p95 (µs) | 128 KiB scan p95 (µs) |
| --- | ---: | ---: |
| Off | 478.1 | 849.3 |
| On | 523.6 | 1177.0 |

Raw frame verification was the longest payload interval at both widths.
It includes compact checksum and production integrity checks. The
elapsed intervals include any scheduling delays; syscall time is not
physical I/O. Use the untraced workload to measure changes to the
verifier and retain the independent frame and placement checks.

### Test seeking within pinned manifests

Run `mixed-read-stages.py ORIGINAL SCRATCH --compare CANDIDATE --rounds
12 --samples` in the same private mount runtime. Both readers import
media from `ORIGINAL`. Each batch checks 128 sparse 4 KiB reads beside
128 warm reads, plus the tail and EOF. Alternate build order and run
without tracing. The original build used the pinned read path from
`tidefs/tidefs@cc42e2c686`.

The candidate validated every row on insertion. On a hit it checked
both stamped locations under the read pin, sought the first requested
row, and used the same member verification as the original. It kept the
same retained allocation and status fields. The mounted direct,
buffered, oversized, and child controls passed. The owner tests checked
projection with gaps, malformed rows outside the window, and open-view
withdrawal after a write.

| Chunk width | Original, median (range), ms | Candidate, median (range), ms |
| --- | ---: | ---: |
| 32 KiB | 48.43 (44.61–68.18) | 47.59 (41.86–108.38) |
| 128 KiB | 100.25 (84.72–124.62) | 97.85 (91.57–188.63) |

The median changes were small relative to the spread. An occasional
128 KiB candidate read completed inline instead of on a worker. The
batch timings include those runs and did not establish a repeatable
gain. No runtime change landed.

### Test grouped frame digest inputs

Run `mixed-read-stages.py WRITER SCRATCH --compare OTHER --rounds 12
--samples` in a private mount namespace. `WRITER` seeds the two Pools;
both builds then import the same media read-only. No trace probes run.
Each batch verifies 128 scan reads, 128 warm reads, the file tail, and EOF.
Reverse the binary arguments to check that the original can read media
written by the candidate.

The trial grouped the small framing fields passed to the production
hasher. Both full digests still consumed their original ordered bytes,
and the compact checksum and receipt checks stayed in place. The
original binary used the local read path from `tidefs/tidefs@fcb014e3d9`.
The candidate changed only the grouping on that path. The table shows
batch elapsed time on Linux 7.0.0-44, including warm-reader coordination.

| Media written by | Chunk width | Original, median (range), ms | Grouped inputs, median (range), ms |
| --- | --- | ---: | ---: |
| Original build | 32 KiB | 51.7 (45.3–64.4) | 49.5 (44.6–62.6) |
| Original build | 128 KiB | 103.4 (98.6–123.8) | 101.8 (100.1–112.6) |
| Grouped-input build | 32 KiB | 52.5 (48.2–56.0) | 51.6 (45.6–58.3) |
| Grouped-input build | 128 KiB | 100.2 (93.7–152.8) | 102.8 (97.0–119.7) |

The forced short-transfer fallback returned exact bytes. One 128 KiB
batch on the original reader handled one request inline. The timing
ranges overlapped, and the 128 KiB median moved in opposite directions
when the other build wrote the media. The trial did not establish a
repeatable mixed-read gain. No runtime change landed.

### Test ascending fixed-page reuse

In the disposable Linux guest, run `fixed-forward-workload.py ORIGINAL -
SCRATCH --ascending CANDIDATE --rounds 4` in the same private mount
runtime. Both readers import media from `ORIGINAL`. A batch reads eight
distinct pages from each of 64 files and reads a warm file before every
request. The pressure case primes 160 additional files and rereads them
after the target requests. Measure the sum of target reads and, under
pressure, the 160 rereads. Check exact data, the file tail, and EOF.

The candidate offered a forward fill on a third adjacent ascending
miss, without waiting to see the same offset twice. It kept the
verification checks, used spare room, and installed nothing if the
optional fill could not fit. The 64 batches ran on Linux 7.0.0-44 with
128 KiB chunks. The table shows medians across four rounds.

| Access pattern | Pressure | Original (ms) | Candidate (ms) | Candidate extra-page first hits |
| --- | --- | ---: | ---: | ---: |
| Nearby | No | 319.7 | 163.0 | 320 |
| Nearby | Yes | 418.4 | 327.7 | 110 |
| Half | No | 337.3 | 268.1 | 160 |
| Half | Yes | 416.4 | 352.2 | 110 |
| Far | No | 346.0 | 383.6 | 0 |
| Far | Yes | 402.5 | 479.5 | 0 |
| Descending | No | 343.2 | 314.2 | 0 |
| Descending | Yes | 365.0 | 391.5 | 0 |

The nearby case sent 192 of 512 reads to workers instead of 512 with
spare room, and 402 under pressure. No prefunded reread missed. The far
and descending cases recorded no extra fills. They did not show a
consistent timing advantage.

Eight additional untraced pairs at each width used the sparse workload
from `mixed-read-stages.py --compare`. The timing ranges overlapped.

| Chunk width | Original, median (range), ms | Candidate, median (range), ms |
| --- | ---: | ---: |
| 32 KiB | 50.4 (44.2–61.4) | 54.8 (44.8–65.4) |
| 128 KiB | 111.7 (96.7–126.4) | 124.3 (93.2–162.0) |

The sparse runs did not establish the flat cost required to adopt the
candidate. Keep the existing repeat-only policy; no runtime change
landed.

### Check forward fills under cache pressure

Run `fixed-forward-fit.py BEFORE AFTER SCRATCH` in a private runtime.
Use `tidefs/tidefs@98271e9625` for `AFTER`. The fixture fills the read cache with verified whole files and leaves room for
four pages in the root dataset. Repeat an aligned 4 KiB read and check
that the fill stays within that room. Verify the following seven reads,
exact Pool charges, EOF, and unchanged eviction and sibling counters.

On Linux 7.0.0-44 the four paired rounds left room for four complete
pages after charging the resident files and tables. The baseline
(`tidefs/tidefs@93d6b968ee`) retained one page. The candidate retained
four and hit on three of the seven following reads. The median sum of
those seven reads was 5.11 ms before and 5.21 ms after, with ranges of
4.84–8.21 and 4.60–5.44 ms. These timings describe the tested
pressure point, not the throughput of a full scan or physical I/O.
With spare room, the existing eight-page fill still passed.

### Check live forward-fill counters

Run `fixed-forward-fit.py BEFORE AFTER SCRATCH --forward-stats --rounds 1`
in a private runtime. Use `tidefs/tidefs@98271e9625` for `BEFORE` and
`tidefs/tidefs@8d3a55811f` for `AFTER`. The fixture checks one partial fill and one fallback with the same exact
bytes and charges on both builds. It checks Pool and dataset counters
in text and JSON, and confirms that a new import starts at zero.

Both attempts offered 28 KiB beyond the requested page. With space for
four pages, the cache retained 12 KiB extra and recorded no fallback.
With space for one page, it retained no extra bytes and recorded one
fallback. Both builds returned exact bytes and held the same charges.

### Check first touches on forward pages

Run `fixed-forward-fit.py BEFORE AFTER SCRATCH --forward-first-hits --rounds 1`
in a private runtime. Use `tidefs/tidefs@8d3a55811f` for `BEFORE` and
`tidefs/tidefs@39f607c2e1` for `AFTER`. Check Pool and dataset reports in text and JSON: the fill itself counts no hits,
three adjacent extra pages count once each, and a repeat on an extra page
leaves the first-hit count unchanged. A one-page fallback adds no extra
pages. Both builds must serve the same bytes and charge the same budget.

On Linux 7.0.0-44, two rounds reversed build order. The Pool and dataset
both reported three first hits and kept that total after the repeat.
The one-page fallback stayed at zero. Each fresh import started at zero.
The frame-boundary and eight-page fill checks still passed.

### Verify forward allocation fallback

The read-cache test injects a failed payload preparation after charging
an eight-page prefix and table growth. Only the demanded 4 KiB page
enters the cache. The test checks the remaining charge, the three prior
resident files, and the absence of the extra pages.

For mounted success cases on Linux `7.0.0-44-generic`, use a scratch
copy of `fixed-forward-fit.py` with 253 fillers of `(64 << 10) + 256`
bytes and padding lengths `range(1, 33)`. That leaves one entry slot
for the target under the demand-headroom policy. In the two
first-hit checks, expect the field on both builds: use `0` and
`want - 1` instead of the conditional expectations. Set `PYTHONPATH`
to `validation/mounted-ram-admission` if the copy lives outside the
source tree. Run it in the private runtime with `--rounds 1
--forward-first-hits`.

Against `tidefs/tidefs@cf70001d61`, both builds installed four pages
with 19,868 bytes spare and counted three first hits. With 7,580 bytes
spare, both installed only the demanded page and counted no first hits
on extra pages. All four imports checked exact bytes, EOF, and unchanged
eviction counts. The allocation failure was injected only in the unit
test. This comparison does not establish a timing gain.

### Measure forward page reuse under pressure

On a disposable Linux QA guest, build the TideFS local read path from
`tidefs/tidefs@39f607c2e1` and save the release binary. Build a second
binary from the same source with `let repeated_page_fill = false;` in
`FuseVfsAdapter` in `fuse_vfs_adapter.rs`. This leaves the worker path
and requested-page admission in place. It disables only the wider fill.
Use `fixed-forward-workload.py FORWARD ONE_PAGE SCRATCH --rounds 4` in a
private runtime.

Each batch makes a fresh read-only import of the same Pool. For each of
64 files, read one 4 KiB page twice, then read seven different pages.
Those seven pages are all inside or all outside the forward window for
a given file. The half-nearby workload alternates between the two.
Read the warm file before each of the two triggering reads. The test
asks Linux to discard the target page-cache range before each timed
read. It checks bytes, EOF, and live Pool and dataset activity. In the
pressure batches, retain 160 files of 96 KiB before the timed reads.
This leaves 1,032,416 bytes of the 16 MiB dataset budget unused, enough
for the demanded pages but too little for all 64 wider fills.

On Linux 7.0.0-44, four rounds rotated workload and build order. Times
below sum the 576 timed target `pread` calls per batch. They exclude
warm-file reads, seeding, cache advice, and status sampling.

| Initial cache space | Following reads | One-page time, median (range), ms | Forward time, median (range), ms | Extra pages first hit / retained | Forward evictions |
| --- | --- | ---: | ---: | ---: | ---: |
| Spare | All nearby | 355 (339–377) | 125 (121–144) | 448 / 448 | 0 |
| Spare | Half nearby | 364 (351–369) | 256 (244–263) | 224 / 448 | 0 |
| Spare | None nearby | 401 (371–415) | 378 (367–402) | 0 / 448 | 0 |
| Pressured | All nearby | 350 (338–368) | 158 (153–160) | 380 / 380 | 8 |
| Pressured | Half nearby | 370 (357–389) | 281 (277–298) | 168 / 380 | 8 |
| Pressured | None nearby | 369 (366–391) | 382 (369–390) | 0 / 380 | 8 |

The one-page control retained 256 KiB of windows and evicted no files.
The forward policy retained 2 MiB of windows with spare space and about
1.73 MiB under pressure. The wider fills did not evict files at admission.
Once they consumed the spare budget, eight later one-page fills evicted
768 KiB of whole files. The test did not read those files again. Both
builds stayed within the budget and used no sibling credit. Warm-read
p95 ranges overlapped in all six configurations.

This test isolates locality in a single reader. It does not measure
physical I/O, concurrent throughput, or other filesystems. The outside
reads touched none of the extra pages and showed overlapping times.
Use that case and the nearby case to test whether reclaiming untouched
forward pages can preserve whole files without giving back nearby hits.

### Test trimming untouched forward pages

The rejected prototype checked the 16 newest entries before a new 4 KiB
window would evict data to stay within the mount byte cap. It tried to
fund the entire refill and any table growth from the untouched suffix of
one intact forward window. It kept the requested page, pages that had
served owner-cache hits, and clock order.

To compare a suffix-trim build, pass `--trim TRIM` to
`fixed-forward-workload.py FORWARD ONE_PAGE SCRATCH`. The fixture then
rereads all 160 preloaded files in the original order after each
pressured batch. It checks bytes again and records owner-cache misses
separately. A miss can admit a new copy and displace the next file in
that order; the reread count is not a snapshot of how many files the
target phase displaced.

Four rounds on Linux 7.0.0-44 covered 72 fresh read-only imports. The
following table shows pressured batches. Hits, evictions, and reread
misses were the same in all four rounds. The target time sums 576
`pread` calls per batch and excludes the reread phase.

| Following reads | Forward build | First hits on extra pages | File evictions | Reread misses / 160 | Target time, median (range), ms |
| --- | --- | ---: | ---: | ---: | ---: |
| All nearby | One-page control | 0 | 0 | 0 | 367 (342–404) |
| All nearby | Current | 380 | 8 | 160 | 157 (152–165) |
| All nearby | Suffix trim | 380 | 8 | 160 | 169 (157–181) |
| Half nearby | One-page control | 0 | 0 | 0 | 365 (351–378) |
| Half nearby | Current | 168 | 8 | 160 | 288 (268–298) |
| Half nearby | Suffix trim | 126 | 2 | 160 | 312 (297–325) |
| None nearby | One-page control | 0 | 0 | 0 | 383 (365–408) |
| None nearby | Current | 0 | 8 | 160 | 403 (397–433) |
| None nearby | Suffix trim | 0 | 1 | 160 | 382 (367–393) |

Trimming recovered up to 124 KiB but did not preserve the reread working
set. In the half-nearby case it also gave back 42 first hits, even though
it removed only pages that had not been used at the time. The prototype
also failed the unit check that expected a one-page trim to preserve the
existing files when the refill extended the cache tables. No runtime
change landed.

### Preserve demand headroom for forward fills

Run `fixed-forward-workload.py FORWARD ONE_PAGE SCRATCH --headroom HEADROOM`
in a private runtime. Use the original forward policy and its one-page
control described above. The headroom build leaves an allowance for one
4 KiB page per remaining base slot and for table growth. The allowance
comes from the existing limits. It does not reserve memory or protect
against unbounded churn or larger demanded fills.

Four rounds on Linux 7.0.0-44 rotated build and workload order across
72 fresh read-only imports. The pressured sets started with 1,032,416
bytes spare. The fixture read 64 target files, then reread the 160
preloaded files in the original order. It checked the bytes and EOF in
both phases. The timing column sums the target reads and rereads. It
excludes setup, warm-file probes, page advice, and status sampling.

| Following reads | Build | First hits on extra pages | Initial file evictions | Reread misses / 160 | Target + reread time, median (range), ms |
| --- | --- | ---: | ---: | ---: | ---: |
| All nearby | One-page control | 0 | 0 | 0 | 435 (416–589) |
| All nearby | Original forward | 380 | 8 | 160 | 340 (294–431) |
| All nearby | Demand headroom | 154 | 0 | 0 | 408 (351–490) |
| Half nearby | One-page control | 0 | 0 | 0 | 494 (454–823) |
| Half nearby | Original forward | 168 | 8 | 160 | 481 (418–545) |
| Half nearby | Demand headroom | 77 | 0 | 0 | 432 (388–485) |
| None nearby | One-page control | 0 | 0 | 0 | 505 (485–569) |
| None nearby | Original forward | 0 | 8 | 160 | 625 (595–723) |
| None nearby | Demand headroom | 0 | 0 | 0 | 590 (550–680) |

Headroom preserved the reread working set but reduced speculative hits
under pressure. The original forward policy still had the lowest median
combined time when all follow-up reads were nearby. The headroom build
had the lowest median when half were nearby, with overlapping ranges.
With none nearby, the one-page control led. Without pressure, both
forward builds served the same number of first hits. These are owner
cache results for the tested sequences, not physical I/O or general
throughput claims.

### Compare content chunk widths

Run `fixed-read-chunk-width.py TIDEFSCTL SCRATCH --rounds 6` in a private
runtime. Use a release build with the local read path from
`tidefs/tidefs@2bf890cc11`. The fixture writes the same 16 MiB file and
97-byte tail to three disposable Pools, using
`TIDEFS_CONTENT_CHUNK_SIZE` to set the width at creation. It removes the
override before reopening each Pool read-only. Each timed batch starts
on a fresh mount, with the same offsets and expected bytes across widths.

The sparse reader samples a 4 KiB page in each 128 KiB region in shuffled
order. The mixed reader runs the same scan beside a warm file, asking
Linux to drop the warm file's page-cache range between requests. The
full-file scan reads in 256 KiB requests; Linux split each into two owner
reads. The fixture checks the bytes, short tail, and EOF, and verifies
that the timed reads do not install forward windows. It excludes seeding
and mounting from the timing.

Six rounds on Linux 7.0.0-44 rotated width and mode order. Rates count
bytes returned to the scan reader divided by the batch time. Mixed
rates include coordination with the warm reader.

| Chunk width | Sparse scan, median (range), MiB/s | Mixed scan, median (range), MiB/s | Full-file scan, median (range), MiB/s | Warm p95 in mixed reads, median (range), µs |
| --- | ---: | ---: | ---: | ---: |
| 128 KiB | 4.62 (3.19–5.49) | 4.70 (3.99–5.10) | 106.97 (75.88–113.99) | 114 (99–121) |
| 64 KiB | 8.33 (6.18–9.36) | 7.04 (4.92–7.94) | 91.20 (71.76–107.92) | 116 (95–168) |
| 32 KiB | 10.86 (7.28–13.92) | 7.14 (4.81–8.18) | 91.62 (76.39–94.15) | 114 (94–521) |

For member traffic, run the fixture again with `--trace` and `strace`
available. It counts successful read calls by the owner and its workers
to the exact file-backed member during each workload. It discards timing
from those batches. Kernel caching can satisfy these calls, so the
returned bytes do not measure physical device I/O.

| Chunk width | Sparse member calls / MiB returned | Mixed member calls / MiB returned | Full-file member calls / MiB returned |
| --- | ---: | ---: | ---: |
| 128 KiB | 516 / 16.16 | 387 / 16.16 | 387 / 16.16 |
| 64 KiB | 516 / 8.16 | 387 / 8.16 | 1031 / 16.33 |
| 32 KiB | 516 / 4.17 | 896 / 6.75 | 2436 / 19.23 |

Narrower chunks reduced member bytes and elapsed time on the sparse
scan. The 64 KiB and 32 KiB mixed rates overlapped, and their warm p95
ranges overlapped the default. The 32 KiB layout produced a 20,700-byte
manifest read, above the tested pinned manifest cache's 16 KiB limit. The
mixed trace contained 128 such reads, compared with one manifest read
at each larger width. The default had the highest median full-file
scan rate and the fewest member calls in that scan. This comparison
changes no default and does not measure write cost, mixed-size files,
or other filesystems.

### Revalidate direct reads on a writable mount

Run `fixed-read.py TIDEFSCTL SCRATCH MODE --writable unchanged` with
`serial` on `tidefs/tidefs@01c05a86e` and `progress` on the candidate.
Keep the same Linux `noatime` mount, sparse member, and worker slots.
The candidate must serve a buffered owner hit and complete an unrelated
`fsync` while the 256 KiB direct read is held. Use `without-credit` to
check inline fallback.

| Sequence | Build and credit | Hit before release | Buffered `pread` |
|---:|---|---|---:|
| 1 | Baseline, 3 slots | No | 1,009.056 ms |
| 2 | Candidate, 3 slots | Yes | 1.178 ms |
| 3 | Candidate, 3 slots | Yes | 1.599 ms |
| 4 | Baseline, 3 slots | No | 1,017.824 ms |
| 5 | Candidate, Pool limit 0 | No | 1,019.615 ms |

Use `progress --check-activity` with `--writable overwrite`, `truncate`,
or `rollback`. Each edit completes while the direct read is held. The
first result must include the dirty overwrite, end at the shortened EOF,
or return the restored snapshot bytes, respectively. All three passed
with exact bytes after reimport. The original read-only case also passed.

The first preflights overlapped compilation and did not verify progress:
one status call outlasted the interposer and one sibling sync timed out.
The final runs opened the clean direct handle after fixture setup and
ran without builds. These times show progress under the controlled hold,
not unforced throughput or a comparison with OpenZFS or Ceph. The four
focused filesystem and 156 adapter tests, Clippy, and the Rocq check of
`CachedWholeFileRead.v` passed.


### Attribute the writable direct READ reply wait

Pinned member I/O does not make the entire writable read independent.
`prepare_fixed_open_read` dispatches the qualified read to a per-Pool
member worker. After the worker drops its raw read lease, the writable
arm calls `complete_mutable_open_read`. That function borrows the Pool
owner to check the publication fence and the current dataset, view,
and handle binding. On a stale view or an unavailable detached result,
it reads the inode under that guard. The mount's worker credit and the
FUSE reply are outstanding while the worker waits.

Run `writable-read-reply.py TIDEFSCTL SCRATCH free|held` as root in a
private Linux mount namespace with a fresh `/run` tmpfs. The fixture
opens a direct handle on a writable, no-atime singleton. It holds the
read worker before its first member payload transfer. In the held arm,
a sibling write and `fsync()` reach a separate member-sync gate before
the fixture releases the read. The hook records each successful payload
transfer after the member syscall returns, with the worker's thread ID.

| Observation | No sibling sync | Sibling sync held |
| --- | ---: | ---: |
| Two payload transfers returned on the read worker | 3/3 | 3/3 |
| Read replied without releasing a sibling sync | 3/3 | 0/3 |
| Worker waited in `futex_do_wait` after both transfers | Not sampled | 3/3 |
| Exact 256 KiB result and byte-exact cold reopen after owner kill | 3/3 | 3/3 |

All held reads stayed pending through a 500 ms observation window after
the worker had reached the futex. Both member calls returned 131,340
bytes per read before that wait. Reads and syncs finished after release.
The futex channel alone does not identify a lock. The stock source puts
an owner acquisition between these transfers and the writable reply,
and the independent sync gate changes whether the result can pass it.
Companion `fixed-read.py progress --check-activity --writable` cases for
`overwrite`, `truncate`, and `rollback` returned the newly selected bytes
or EOF, not the captured predecessor. They also verified reopen.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Stock TideFS source | `7c76820f131041892922912a70cfe2580b0aa134` |
| First mounted pair | `7de1b24ae56b2ad3649a4c209e295aabf309d95c68510248781d19277736d19c` |
| Two further pairs and three change controls | `f11aad506d0ecb828bfcd5c563cb8df5cfd06790470da69029e11d5511e9e16e` |
| Binary and fixture manifest | `157487db6de2e8c2aed6aacf521a7b39412264c3c9264a32c19acd510ab7f4d1` |
| Linux | `7.0.0-44-generic` |

The forced holds locate one dependency on the ordinary path. They do not
qualify unforced latency, shared workers across Pool processes, or OpenZFS
parity. See [the read completion design](../../docs/design/local-fuse-concurrency.md#separate-writable-read-completion-from-the-owner)
for the boundary a change must preserve.

### Compare synced writes and buffered reopens

In a disposable Linux guest with no imported ZFS pools, run the
`--writable-reopens` mode of `fixed-ceph-reference.sh`. Use private
mount and network namespaces and a fresh `/run` tmpfs. For example,
run this command from the repository root as root:

```sh
unshare --mount --net --propagation private bash -ec '
  mount -t tmpfs -o mode=0755,size=4m tmpfs /run
  mkdir /run/tidefs
  exec bash "$@"
' sh validation/local-read-progress/fixed-ceph-reference.sh \
  /absolute/path/to/tidefsctl /absolute/path/to/scratch 4 --writable-reopens
```

The fixture rotates carrier and case order in each run. Each case warms
32 windows of a 1 MiB file and runs eight cycles. A cycle writes eight
bytes, calls `fsync`, and verifies two passes of 32 buffered 4 KiB reads.
The writer stays open. The reader either opens for each pass or stays
open across all cycles. The fixture requests random access but does not
force page discard. The read phase includes reader open and close in
the reopen case. Timing excludes seed, warmup, and status collection.

Two four-round runs verified 32,768 post-write reads and 64 full files
after export and reimport or a fresh client mount. The guest ran Linux
`7.0.0-44-generic`. TideFS used the `tidefs/tidefs@836270f710` adapter
and one cache reservation. The OpenZFS tool was `2.2.2-0ubuntu9.5`
with kernel module `2.4.1-1ubuntu5.1`, `ashift=12`, 128 KiB records,
BLAKE3 checksums, compression off, and `sync=standard`. CephFS `19.2.3`
used one local file-backed OSD with replication size one, and client
traffic stayed on loopback. All carriers used no-atime mounts. This
compares the same application calls and exact reopen checks; it does
not equalize client cache residency, internal I/O, or failure domains.

The following tables report medians of 32 cycles per carrier and case
in each run, in milliseconds. Phase medians do not sum to the cycle
median.

**Reader reopens for each pass**

| Carrier | Write, runs 1 / 2 | Sync, runs 1 / 2 | Reads, runs 1 / 2 | Cycle, runs 1 / 2 |
| --- | ---: | ---: | ---: | ---: |
| TideFS local FUSE | 5.54 / 7.89 | 122.09 / 116.45 | 154.21 / 186.64 | 323.11 / 366.42 |
| OpenZFS | 0.05 / 0.26 | 12.33 / 22.68 | 1.02 / 6.11 | 14.45 / 37.13 |
| CephFS FUSE | 4.40 / 4.72 | 66.71 / 83.44 | 211.45 / 277.64 | 328.02 / 436.70 |
| CephFS kernel | 0.09 / 0.13 | 43.89 / 37.74 | 1.74 / 4.45 | 45.13 / 42.08 |

**Reader stays open**

| Carrier | Write, runs 1 / 2 | Sync, runs 1 / 2 | Reads, runs 1 / 2 | Cycle, runs 1 / 2 |
| --- | ---: | ---: | ---: | ---: |
| TideFS local FUSE | 6.73 / 5.09 | 105.91 / 129.69 | 0.93 / 1.38 | 115.46 / 138.98 |
| OpenZFS | 0.10 / 0.20 | 17.57 / 18.55 | 1.81 / 1.46 | 21.84 / 21.21 |
| CephFS FUSE | 4.40 / 6.26 | 81.38 / 79.83 | 208.26 / 301.63 | 325.57 / 400.84 |
| CephFS kernel | 0.06 / 0.22 | 29.21 / 44.91 | 1.11 / 4.33 | 32.31 / 63.95 |

TideFS recorded 4,096 owner hits with reader reopens and zero owner
probes with held readers. Across both modes, TideFS refreshed 128 times
and copied 1,024 bytes. OpenZFS and kernel CephFS had lower cycle medians
in both modes and runs. Compared with CephFS FUSE, TideFS had a lower
held-reader cycle median, while the reopen medians were closer. These
results do not separate the cost of FUSE requests from other parts of
the read phase, or show crash recovery or distributed parity.


### Check the live writable read completion gate

The candidate can return an unchanged writable direct read during a later
member sync. It still waits if the member's authority gate is closed.
Keep the runtime experimental. The forced holds measure which phases
allow progress, not the share of production reads that use this path.

The candidate samples the existing raw gate and a monotone runtime fence
while holding the retained-view registry mutex. It uses the same dataset,
view, and handle generation as the guarded path. An unchanged, verified
result can pass without borrowing the Pool owner. A withdrawn binding,
closed gate, absent result, or error keeps the existing guarded path.
This adds no worker slots and no new publication authority.

Use the experiment branch's `writable-read-reply.py` in the same private
Linux runtime as the stock fixture above. Set `TIDEFS_TEST_FIXED_REPLY_NTH_SYNC=3`
and run `held` with the stock binary and `independent` with the candidate.
With the same candidate, set the value to `2` and run `held` to check the
earlier refusal. Set no sync ordinal for `failed`; the hook returns `EIO`
at the first gated sync, before releasing the read. The ordinals describe
this fixture's observed member calls, not a stable interface.

| Arm | Exact 256 KiB reply before releasing sync | Exact reopen after owner kill |
| --- | ---: | ---: |
| Stock, third sync | 0/3 | 3/3 |
| Candidate, third sync | 3/3 | 3/3 |
| Candidate, second sync | 0/3 | 3/3 |
| Candidate, first sync returns `EIO` | Read issued before the error; reply checked after it | 1/1 |

A trace at the first and second sync holds found a successful detached
result with the original binding still current. The raw sample was closed
and the runtime fence was clear. At the third hold, both gates allowed
completion. In the injected failure case, the sync returned `EIO`, the
unrelated read returned exact bytes, and cold reopen preserved the sibling's
predecessor. Mounted overwrite, truncate, and rollback controls returned
current bytes or EOF. A focused filesystem test reused a released handle
ID with a new generation and verified that the old result took the guarded
reread. The Rocq model checks that an accepted result has authority at the
raw gate sample if withdrawal holds the registry mutex and the runtime
fence cannot reopen. It does not prove that every mutation path withdraws
its views.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Candidate runtime, model, and fixture | `28dad84e880ec8a5ce29d57da3860870d5c5689d` |
| Stock control source | `7c76820f131041892922912a70cfe2580b0aa134` |
| Three paired runs, failure, and mutation controls | `4f10565c77cb512f0e99d1417c815a2da8918dbbac79461607d6d596b0233290` |
| Three earlier-sync refusals | `a5a8f6c14062f3e0abe8e96da7b84baa83c149ec3e7d93a5fcf5e6dbd8d3bdd0` |
| Focused filesystem tests | `ed635062b3d61c05cdc9adfdee6c4d5f41bef51cb44561efdd50c396ee60334a` |
| Rocq compile and kernel check | `9b06daec9b2ba60703f3b7b8deeda474d9114e7c3fcc345a758476f569dc9f9f` |
| Binary and fixture manifest | `f7762f9926073c465e0c9c1db75b4d4918a13a6f841d45818940e70c13107d9d` |

The experiment leaves the read pool per Pool process. It does not qualify
host-wide capacity, unchanged reads during earlier publication phases,
OpenZFS timing, or physical power-loss behavior.

### Attribute warm buffered reopens

Run `writable-reopen-stages.py TIDEFSCTL SCRATCH` as root on a disposable
x86-64 Linux guest with tracefs and a fresh private `/run` tmpfs. The
fixture uses the buffered read sequence from the
[synced overwrite comparison](#compare-synced-writes-and-buffered-reopens).
It adds a no-write control and times `open`, `pread`, and `close`
separately. Before each sample it warms 32 windows. The writer stays
open, and each cycle reads two exact passes over the same windows.
The fixture alternates traced and untraced batches and excludes
write, sync, warmup, and status collection from the timed read path.

Two runs on Linux `7.0.0-44-generic` used the `tidefs/tidefs@836270f710`
adapter. They checked 16,384 reads and all 32 files after read-only
reimport. In each run, the trace matched 2,048 reopened reads to one
`FUSE_READ` apiece. All reopened reads hit the owner cache. Held
readers made no FUSE requests during either timed read pass. Each
reopen made an `OPEN` and a close-time `FLUSH`. The first reopen after
each synced write also sent a `GETATTR`. `RELEASE` can complete after
`close` and is not included in the synchronous request timing.

These are the medians of the summed syscall time per untraced cycle,
in milliseconds. Each cycle contains 64 reads. A held descriptor
opens and closes outside the timed interval.

| Case | Open, runs 1 / 2 | Read, runs 1 / 2 | Close, runs 1 / 2 |
| --- | ---: | ---: | ---: |
| Reopen, no write | 0.94 / 1.05 | 150.84 / 111.68 | 0.79 / 1.86 |
| Reopen, after sync | 1.89 / 17.49 | 91.80 / 198.76 | 2.12 / 3.11 |
| Held, no write | 0.00 / 0.00 | 0.45 / 0.39 | 0.00 / 0.00 |
| Held, after sync | 0.00 / 0.00 | 0.39 / 0.43 | 0.00 / 0.00 |

These are the per-read trace medians in microseconds. The columns
show different intervals and their medians do not sum to `pread`.
Request timing pairs the kernel send and completion with the daemon's
`/dev/fuse` receive and reply syscalls.

| Reopen case | `pread`, runs 1 / 2 | Send to daemon receipt, runs 1 / 2 | Receipt to reply, runs 1 / 2 | Kernel completion to caller return, runs 1 / 2 |
| --- | ---: | ---: | ---: | ---: |
| No write | 344.1 / 509.1 | 145.0 / 166.0 | 12.0 / 14.0 | 154.8 / 174.6 |
| After sync | 421.2 / 610.0 | 127.0 / 147.5 | 13.0 / 15.0 | 160.0 / 166.7 |

Open and close account for less time than the reads in these samples.
The no-write control has the same per-read request count. This points
to the cost of crossing the kernel–daemon boundary for each page, not
a shortage of owner-cache hits. The captured intervals can include
scheduling and other work. They do not measure scheduling alone or
qualify retaining writable pages in the kernel across opens.


### Price the writable read completion change

Leave the writable completion change experimental. It removes one late
wait in the held test. The unforced mixed workload still misses the
foreground service target and trails OpenZFS in throughput and latency.

An instrumented build sampled the same raw gate word at read admission
and at completion. Receipt authorization was open at admission. It was
closed at completion during the first and second member sync holds.
Neither the transition nor the selector bit was set. At the third hold,
receipt authorization remained open. Both early reads waited, the late
read replied, and all three reopened byte-exact. These samples identify
the blocking bit in this fixture, not the call that changed it or a
reason to ignore it.

The unforced comparison used the stock and uninstrumented experimental
TideFS builds and OpenZFS on the same disposable Linux guest. Each row
started with a fresh 1 GiB file-backed member, remounted after seeding.
One preopened direct handle offered 192 exact 256 KiB reads at 5 ms
intervals, with one read outstanding. The mixed arm added one writer on
a different inode, performing sixteen 128 KiB overwrites with `fsync()`
after each. Timings included every issued `fsync()` and all late reads.
Both seeded files matched after read-only reopen in all 18 measured
rows. OpenZFS reported 48 MiB of direct reads in every row. The test did
not force the backing filesystem cold or simulate power loss.

| Load | Carrier | Combined MiB/s | Durable write MiB/s | Read syscall p95 (ms) | Read offer-to-reply p95 (ms) | Missed 5 ms read deadlines |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| Read only | Stock TideFS | 40.69 | — | 17.84 | 334.97 | 168/192 |
| Read only | Candidate TideFS | 48.54 | — | 5.88 | 122.88 | 130/192 |
| Read only | OpenZFS | 50.19 | — | 1.22 | 77.47 | 49/192 |
| Mixed | Stock TideFS | 23.49 | 1.64 | 53.42 | 1478.39 | 192/192 |
| Mixed | Candidate TideFS | 24.66 | 2.30 | 45.15 | 1239.02 | 192/192 |
| Mixed | OpenZFS | 50.96 | 7.98 | 5.35 | 126.33 | 69/192 |

Each cell is a median across three rotated runs under that load. Combined
throughput divides all read and synced write bytes by the time to finish
both callers. Durable write throughput uses the writer's completion time
from the shared start. Offer-to-reply delay includes the serial issuer
falling behind schedule. The candidate's mixed read p95 stayed 8.4 times
the OpenZFS reference. Its mixed throughput was 48% of the reference.
Guest CPU steal ranged from 18.73% to 34.28%, and the two TideFS builds
differed without a sibling writer as well. This comparison does not
qualify the candidate or isolate the runtime change's unforced cost.

Run `writable-read-timing.py CLI_OR_ZFS SCRATCH read|mixed` from the
experiment branch. Use `zfs` for OpenZFS, or the path to the exact TideFS
binary. Give each trial its own private `/run` and disposable storage.
The fixture checks the OpenZFS module's direct-read byte counter.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Stock TideFS source | `7c76820f131041892922912a70cfe2580b0aa134` |
| Uninstrumented candidate source | `28dad84e880ec8a5ce29d57da3860870d5c5689d` |
| Diagnostic source and timing fixture | `bb9da1de915d79ac7a46866dce575ddee0ce42a0` |
| Held samples and initial reference setup refusal | `ddd7e005140779b996e300ff27a604391922357185a45b8675b311d732c1c630` |
| Eighteen scored timing rows | `563f1601584ab3459031c861bab7a7778a680162471c5d81bfe8b897e784077c` |
| Binary and fixture manifest | `9fc360f4337330245869f87e95af8e6f9c7d6bb994e6c47b1d6795ff42c584ee` |
| Linux | `7.0.0-44-generic` |
| OpenZFS tools and module | `2.2.2-0ubuntu9.5`; `2.4.1-1ubuntu5.1` |

### Batch contiguous reads after a synced overwrite

Run `writable-reopen-batch.py TIDEFSCTL SCRATCH` as root on a disposable
Linux guest with tracefs and a fresh private `/run` tmpfs. The fixture
warms a contiguous 128 KiB span on the ordinary writable no-atime mount.
Each cycle overwrites eight bytes inside the span and calls `fsync`.
The writer stays open while two separate reader opens each read the
same 128 KiB. No case requests page discard. The `FADV_RANDOM` cases
compare 32 ascending 4 KiB reads with one 128 KiB read per open. The
other cases retain 4 KiB reads and let Linux choose readahead.

Two runs on Linux `7.0.0-44-generic` used the `tidefs/tidefs@836270f710`
adapter. They checked 64 MiB of application reads across 256 cycles
and all 32 files after read-only reimport. The fixture alternates traced
and untraced batches. It checks FUSE read completions by connection,
including readahead submitted outside the caller thread, and checks the
request counts against the owner activity. Reply payload excludes the
16-byte FUSE header. The table gives counts per traced cycle and median
milliseconds across 16 untraced cycles per case and run. The read cycle
includes both opens and closes but excludes the overwrite and sync.

| Application read | Preads | FUSE reads | FUSE reply KiB | Owner hits / misses | Preads, ms (runs 1 / 2) | Read cycle, ms (runs 1 / 2) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 4 KiB, random advice | 64 | 64 | 256 | 64 / 0 | 75.58 / 203.58 | 134.04 / 242.60 |
| 4 KiB, default advice | 64 | 12 | 640 | 8 / 4 | 52.40 / 46.65 | 106.20 / 101.81 |
| 4 KiB, sequential advice | 64 | 12 | 768 | 8 / 4 | 53.47 / 32.96 | 95.86 / 109.00 |
| 128 KiB, random advice | 2 | 2 | 256 | 2 / 0 | 4.93 / 3.09 | 19.24 / 23.00 |

The 128 KiB reads hit the packed owner entry and transferred the same
bytes as page reads with random advice. Default and sequential advice
made the same number of requests, but stepped outside the warm span and
caused four owner misses per cycle. Sequential advice returned three
times the requested bytes. These counts describe the FUSE boundary,
not physical media traffic. Batching needs a contiguous application
range and does not change mutable kernel page retention or guarantee
improvement for scattered loads.


### Trace the first receipt reservation on a writable import

The first receipt generation reservation after writable import closed
receipt authorization at both early sync holds. A transition trace
identified `extend_receipt_generation_reservation` as the caller that
entered `ReservationPending`. In this fixture it extended the ceiling
from 4,099 to 8,196. Writable import starts allocating above the previous
durable ceiling. It does not reuse unspent numbers from the previous
owner. The extension records and verifies a new marker before allowing
new receipt issue.

On the diagnostic branch, run `writable-read-reply.py CLI SCRATCH held`
with `TIDEFS_TEST_TRACE_READ_GATE=1` and
`TIDEFS_TEST_FIXED_REPLY_NTH_SYNC=1` or `2`. Use `independent` for hold `3`.
Set the mode to `failed` to inject `EIO` at either early member barrier.
For the warmed control, use `independent`, set the ordinal to `1`, and
set `TIDEFS_TEST_PRIME_READ_RECEIPTS=1`. The primer creates and syncs a
third file before the direct read opens. It is an ordinary mutation,
not a runtime option or a way to avoid the reservation's cost.

| Arm | Observed reply and recovery |
| --- | --- |
| First or second member sync held | The exact read finished its member transfers but waited. The reservation converged after release and reopened with the synced sibling. |
| Third member sync held | The reservation had converged. The exact read replied before the sibling sync was released. Reopen kept the synced sibling. |
| First or second member sync failed | The sync and the same-handle retry returned `EIO`. The previously admitted read returned exact bytes through the guarded path. Read-only reopen kept the sibling predecessor and the unchanged reader file. |
| First member sync held after the primer | The trace showed one prior reservation and no new reservation during the measured request. The exact read replied before release and all three files matched after reopen. |

The second ordinal was not isolated on the warmed route. It is not a
second warmed data point. Ordinals in this fixture do not identify a
stable storage interface. None of the runs measures production timing,
power loss, or progress across Pool processes.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Diagnostic source and mounted fixture | `b16b2b8c413b27018cdb9cf45781ebb99e3e6bd7` |
| Initial mounted trace and failure runs | `0e544d26c2afcfb035607b4feaa19bb30ef3fa97c9edb03c72ecca1261181736` |
| Final trace, retry, and primer runs | `74249491d0440425f25ac45291321869ea64be19762b429c1b31fca4e09058da` |
| Binary and fixture manifest | `8d01e63209d37e7afc7e96ff0e6edf01e631dce220a23f5c58968bc0b2c330a5` |
| Linux | `7.0.0-44-generic` |

### Compare contiguous reads across writable mounts

Use `--writable-read-shapes` instead of `--writable-reopens` in the
[same disposable guest fixture](#compare-synced-writes-and-buffered-reopens).
It runs the same eight-byte write and `fsync`, then reopens the reader
for each of two passes. Both cases read the same contiguous 128 KiB
span per pass with `FADV_RANDOM`. The page control issues 32 buffered
4 KiB reads in a fixed permuted order. The range case issues one buffered
128 KiB read per open. The read phase includes the opens and closes.

Two four-round runs used the same `tidefs/tidefs@836270f710` adapter,
Linux `7.0.0-44-generic`, and OpenZFS and singleton CephFS settings as
above. They checked 128 MiB of application reads across 512 cycles and
64 full files after reimport or a fresh client mount. The following
tables give medians in milliseconds across 32 cycles per carrier and
case in each run. Phase medians do not sum to the cycle median.

**4 KiB page-read control**

| Carrier | Write, runs 1 / 2 | Sync, runs 1 / 2 | Reads, runs 1 / 2 | Cycle, runs 1 / 2 |
| --- | ---: | ---: | ---: | ---: |
| TideFS local FUSE | 1.11 / 1.06 | 28.47 / 25.85 | 50.22 / 62.74 | 95.42 / 107.11 |
| OpenZFS | 0.04 / 0.04 | 7.86 / 10.90 | 0.99 / 1.00 | 8.94 / 12.11 |
| CephFS FUSE | 1.27 / 1.06 | 23.36 / 27.53 | 72.80 / 64.19 | 100.68 / 107.63 |
| CephFS kernel | 0.03 / 0.02 | 19.55 / 19.40 | 0.62 / 0.64 | 20.23 / 19.99 |

**128 KiB range reads**

| Carrier | Write, runs 1 / 2 | Sync, runs 1 / 2 | Reads, runs 1 / 2 | Cycle, runs 1 / 2 |
| --- | ---: | ---: | ---: | ---: |
| TideFS local FUSE | 0.83 / 1.66 | 25.26 / 30.22 | 3.14 / 8.96 | 33.11 / 43.58 |
| OpenZFS | 0.04 / 0.04 | 7.39 / 7.68 | 0.23 / 0.23 | 7.67 / 7.94 |
| CephFS FUSE | 1.28 / 1.27 | 34.11 / 28.76 | 6.83 / 6.78 | 47.60 / 41.49 |
| CephFS kernel | 0.03 / 0.03 | 20.64 / 17.82 | 0.27 / 0.27 | 21.04 / 18.36 |

TideFS recorded 64 owner hits per page-read cycle and two per range-read
cycle, with zero misses in either case. Batching cut TideFS read-phase
medians from 50–63 ms to 3–9 ms. OpenZFS and kernel CephFS kept lower
cycle medians in both runs. TideFS and CephFS FUSE changed relative
order between the two range-read runs. On TideFS, `fsync` had the
largest phase median in both range-read runs. This comparison does not
establish crash or distributed parity, and it does not change any
carrier's kernel page policy.


### Reserve the first receipt before writable ingress

The opt-in candidate moves the first receipt reservation before a
managed Linux FUSE root starts serving writable requests. It uses the
existing Pool owner and the existing marker write, barriers, and
readback. It changes neither read authorization nor when the allocator
issues a receipt. The candidate skips read-only and ineligible imports.
Keep lazy reservation as the default. Reserving before ingress charges
an idle writable import for work it may never need.

In the separate traced runs, the lazy mode appended one receipt ceiling
marker during the first durable write. The prepaid mode appended one
before mount readiness and none during that write. The read-only import
left the whole member unchanged. Failing either of the first two gated
member syncs produced `EIO` before a FUSE mount or live owner socket
appeared. Startup withheld label export, and read-only reopen recovered
the exact predecessor. Across two prepaid mounts killed without user
writes or export, the reported ceilings rose from 4,099 to 8,195 to
12,291. All three raw receipt selector copies agreed at each check, and
the selected receipt generation remained 36. Read-only reopen verified
the file bytes. These are process cuts, not power-loss tests.

The uninstrumented comparison alternated order across six pairs, using
the same executable and fresh file-backed media. Each run imported the
Pool, opened the file, overwrote 128 KiB, and called `fsync()`. The import
interval ends at observed mount and control readiness. The total starts
before import and ends after the write and sync. All 12 rows reopened
byte-exact after process kill. Each cell below is the median of six
individual rows, so interval medians need not sum to the total median.

| Mode | Import to ready (ms) | Open, write, and sync after ready (ms) | Import through sync (ms) |
| --- | ---: | ---: | ---: |
| Lazy | 210.16 | 85.52 | 313.47 |
| Prepaid | 181.41 | 50.65 | 258.54 |

Prepay reduced total time in four of six pairs. Guest CPU steal ranged
from 9.46% to 42.96%. The import median was lower in the prepaid arm
despite doing the extra marker work at startup, so the timings do not
isolate its cost or establish a service gain. This trial compares only
the two reservation policies. It does not measure OpenZFS, mixed
foreground traffic, or host-wide worker capacity.

Run `writable-receipt-prepay.py CLI SCRATCH lazy|prepaid|readonly|fault|restart`
from the experimental branch in a disposable guest with a fresh private
`/run`. Use `TIDEFS_TEST_PREPAY_WITNESS=1` for the separate append witness
and `TIDEFS_TEST_PREPAY_SYNC_ORDINAL=1` or `2` with `fault`. Keep the hooks
off for timing. The Rocq model checks that prepay admits startup only
after barrier and readback and does not issue a receipt generation. It
also checks that a new owner skips the previous durable ceiling.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Candidate runtime, model, and fixture | `6b8a25a5cf8976a938047f0b9c808e4724457e34` |
| Timed pairs | `16f3a29628db9f3c1f8b5d3c6bd016650f1f6695438124a6e904ada0834e8579` |
| Faults, restart, and witness runs | `06cf5e3825c746f10fcab46c77fc21be0c08a432fd73dd88322de1ce415bf39b` |
| Final binary and fixture manifest | `6e7328edde0ef9e9edca8ce2735c64f9adbadbe22e9ad68eafd24c5ce0f00d3a` |
| Rocq compile and kernel check | `2de4d25cb3ce72f769ef917b6d4ae00e96b8beec55c744d0ab24e158c02406cb` |
| Linux | `7.0.0-44-generic` |

### Count owner lookups during cached overwrites

Run `refresh-resident-precheck.py BASELINE CANDIDATE SCRATCH` in the same
[private Linux runtime](#compare-synced-writes-and-buffered-reopens). You
need tracefs with uprobes and release binaries that keep the local VFS
`getattr` symbol. The fixture writes 32 eight-byte overwrites to a 64 KiB
file, with and without a complete owner-cache copy. It counts calls to
`getattr` inside each `pwrite` in traced cases, times `pwrite` without
probes in separate cases, and checks exact bytes after read-only reimport.
The default expects two lookups on both builds. To repeat the experiment,
pass `--candidate-cold-lookups 1` for the experimental build that skips
the locked extent check when the inode has no eligible resident copy.

Two four-round runs on Linux `7.0.0-44-generic` compared the experiment
with `tidefs/tidefs@6b0ee7b8c3`. They checked 2,048 writes and verified all
64 files after reimport. The experiment cut lookups from two to one in
all 256 traced candidate writes without a resident copy. It kept both
lookups on writes with a resident copy and preserved whole-file refresh
counts and cache charge. The skipped lookup had a median traced duration
of 3 µs in both runs. This duration includes probe effects and does not
measure the cost of the replacement cache probe.

Without a resident copy, untraced median `pwrite` was 0.81 / 0.84 ms on
the baseline and 0.81 / 1.81 ms in the experiment. With a resident copy,
it was 0.81 / 0.74 ms and 0.77 / 0.79 ms respectively. The comparison
does not show a repeatable latency gain. The extra cache probe did not
ship. To reconstruct the experiment, add a nonblocking cache lookup
before the locked `getattr`; skip the extent lookup only if it finds no
complete or plain packed entry for that inode. Use eviction and fill
revocation on that path, and leave the extent check in place if the
probe cannot take the lock.

### Verify read view refresh without reopening

Run `refresh-view.py TIDEFSCTL SCRATCH` against `tidefs/tidefs@8656507a8`
and add `--refreshed` for the candidate. Keep one direct descriptor
open across an overwrite and `fsync`. Both builds must read the dirty
bytes inline. Only the candidate must dispatch the post-sync read to
a worker. Both builds must reopen with the exact persisted bytes.

Run `mixed-reads.py TIDEFSCTL SCRATCH before|after` in the same private
Linux mount namespace. Each mixed round pairs a 4 KiB buffered read
(after `DONTNEED`) with a 256 KiB `O_DIRECT` read rotating through 16 MiB.
The paired sweep alternates TideFS and OpenZFS runs and runs the TideFS
builds in before, after, after, before order. Each table entry is the
median of four batches of 256 rounds. Pool counters confirm the buffered
reads hit the TideFS owner cache. Every read returned the expected bytes.

| Build | Mixed rounds/s | Buffered p95 | Large read p95 | TideFS worker reads |
|---|---:|---:|---:|---:|
| TideFS baseline | 212.0 | 4.876 ms | 5.267 ms | 180/1,024 |
| TideFS refresh | 222.5 | 0.306 ms | 4.823 ms | 1,024/1,024 |
| OpenZFS 2.2.2, baseline turns | 371.0 | 0.122 ms | 3.104 ms | n/a |
| OpenZFS 2.2.2, candidate turns | 510.5 | 0.089 ms | 1.906 ms | n/a |

Tests ran without injected delays on Linux 6.8.0-147 with a sparse
file-backed member per Pool. The OpenZFS reference uses the same calls,
not the same storage bypass: its demand data counters show ARC misses
on the first mixed pass and hits only on the repeat. Its throughput
varied, and TideFS throughput ranges overlapped. The measured result
is recovery of worker admission and lower buffered tail latency in
this workload. It does not establish a throughput gain or Ceph parity.
The held-overwrite regression, four focused filesystem tests, Clippy,
and the Rocq check of `CachedWholeFileRead.v` also passed.

### Check pinned read credit across two Pools

Run `read-credit.py TIDEFSCTL SCRATCH` in the same private mount
namespace. The test holds a pinned read on one Pool with a two-slot
host roster. The other Pool must return exact bytes inline, report
one host-credit refusal, and dispatch after the hold releases. The
test checks that the reserved slot stays free and that zero Pool credit
and an absent Pool limit report different reasons. Check the existing
unavailable totals, the Pool and dataset rows, and text status.

### Check child manifest reuse and retirement

Run `child-manifest.py TIDEFSCTL SCRATCH` in the same private mount
namespace with a baseline binary from `tidefs/tidefs@4e0aa6ed3`.
Pass that run's `syscalls_per_worker_read` to the candidate with
`--retained --reference RATE`. Check exact bytes, lower worker read I/O,
and matching text and JSON statistics. Closing the handle releases the
bytes, unmount removes the child row, and remount starts it at zero.
Pool history survives unmount. The root and sibling rows stay unchanged.

On Linux 6.8.0-147, both builds deferred all 64 requests. Worker read
syscalls fell from 704 to 515; the candidate recorded 63 manifest hits
and one miss in the batch. One manifest retained 5,300 bytes before close.
In the alternating `--timing` runs, all 3,072 direct reads per build
were deferred. Median batch throughput was 392 and 403 pairs/s, and
median batch direct p95 was 2.34 and 2.28 ms. The batch ranges overlap;
this test does not establish a throughput gain.

### Check a writable child during a pinned read

Run `child-read.py TIDEFSCTL SCRATCH MODE` in the same private mount
namespace. Use `serial` with `tidefs/tidefs@dcaf78833` and `worker` with
the candidate. The script holds a direct read on a writable child,
then reads a warm file on that child. On the candidate, it also checks
the sibling's different bytes and writes to the held file before
releasing the read. The direct reply must return the updated bytes.
Check the Pool and child worker counters, the unchanged root manifest
counters, and exact bytes from both children after export and reimport.
Run `without-credit` and `read-only-child` on the candidate to check
that both keep the direct read inline.

On Linux 6.8.0-147, alternating baseline and candidate runs measured
1,024 and 1,028 ms for the buffered read on the baseline and 1.6 and
3.5 ms on the candidate. Both controls waited for the release. The
hold tests request progress, not sustained throughput.

### Check pinned manifest status and Pool isolation

Run `pinned-manifest.py TIDEFSCTL SCRATCH --check-status` in the same
private mount namespace. The script opens two Pools, reads two exact
ranges on one fixed direct descriptor, and compares text with JSON.
Check that the first Pool records one miss, one fill, and one hit.
Closing the descriptor must release the entry and bytes without clearing
activity. The second Pool's sample stays empty. Export and reimport the
first Pool to check that its counters reset.

The `size_bypasses` and `budget_refusals` fields count why a usable
verified manifest was not retained. The `--large oversize` case reads
two exact ranges, reports two size bypasses and zero budget refusals,
and leaves no entry or bytes resident. Check both the Pool and dataset
rows. An owner test fills the inode-state allowance after admitting
an open read view. It checks one budget refusal and exact data, then
releases the allowance and checks a fill and a hit.

### Check larger pinned manifests

Run `pinned-manifest.py TIDEFSCTL SCRATCH --large retained` in a private
mount namespace. It writes a 16 MiB file with 32 KiB chunks and reads
exact ranges with `O_DIRECT`. The first read retains 20,660 bytes in
one slot; the next read hits it. Pool and dataset status agree in text
and JSON. Closing the descriptor releases the charge, reimport resets
the counters, and the second Pool stays unchanged. Use `--large legacy`
with the 16 KiB limit as a control. Use `--large oversize` to check a
32 MiB file whose manifest still exceeds the new limit. Both refusal
cases return exact bytes and leave nothing resident.

For buffered reads, run `fixed-read-chunk-width.py TIDEFSCTL SCRATCH
--mode mixed --rounds 1` four times per build, alternating build order
between pairs. The baseline uses the local read path from
`tidefs/tidefs@2bf890cc11`. On Linux 7.0.0-44, each batch read 128 cold
pages beside a warm reader. Run again with `--mode mixed --trace` to
count member calls without timing. For 32 KiB chunks, the trace recorded
128 manifest-frame fetches before and one after. Total member calls fell
from 896 to 515 and returned bytes from 6.75 to 4.17 MiB. The trace
counts for 64 and 128 KiB chunks did not change.

| Chunk width | 16 KiB cap, batch time median (range), ms | 32 KiB cap, batch time median (range), ms |
| --- | ---: | ---: |
| 32 KiB | 61 (57–82) | 51 (44–54) |
| 64 KiB | 61 (58–62) | 62 (60–86) |
| 128 KiB | 98 (87–115) | 104 (94–154) |

The 32 KiB workload took less time in these runs; warm-read p95 ranges
overlapped. The sample is small and the trace measures calls and bytes
returned from the file-backed member, not physical I/O. The larger
slot limit does not raise the Pool or dataset memory budget.

### Check vectored pinned reads with 32 KiB chunks

Run `pinned-manifest.py TIDEFSCTL SCRATCH --short-frame --chunk-32k` in a
private mount namespace. The interposer shortens one payload transfer.
The worker must retry through the split reader and return exact bytes.
The focused object-store test covers both sides of the size bound,
truncated frames, and changes to the header, payload, and footer.

For the mounted comparison, run `fixed-read-chunk-width.py TIDEFSCTL
SCRATCH --mode mixed --rounds 1` twelve times per build. Use the local read
path from `tidefs/tidefs@4037915941` as the baseline. Alternate build
order and use a separate `--mode mixed --trace` run for each build.
On Linux 7.0.0-44, both builds deferred all 128 reads in each timed batch.
For 32 KiB chunks, the trace counted 515 member calls before and 387
after, with the same 4,376,105 bytes returned when all reads used the
worker. The first candidate trace had one inline read and 392 calls.
The 64 and 128 KiB counts matched before and after when all reads used
the worker. These counts do not measure physical device I/O.

| Chunk width | Vectored minimum 64 KiB, batch time median (range), ms | Vectored minimum 32 KiB, batch time median (range), ms |
| --- | ---: | ---: |
| 32 KiB | 56.2 (45.9–65.5) | 55.4 (46.9–75.0) |
| 64 KiB | 72.1 (58.4–83.7) | 67.8 (59.9–85.5) |
| 128 KiB | 108.8 (91.3–151.0) | 106.8 (93.0–132.6) |

The call count isolates the transport change. The timing sample is small
and does not establish a general latency or throughput gain.

### Check plain member reply assembly

`member_chunk_checks_manifest_against_verified_frame_checksum` checks
that the payload borrows from the verified frame, rejects mismatches,
and copies the requested bytes across a hole. On Linux 6.8.0-147, the
mounted short-frame, root overwrite and truncate, and writable-child
overwrite checks returned exact bytes.

The TideFS-only run alternated `tidefs/tidefs@f4029618` and the candidate
on one file-backed Pool. Each build ran twelve 512-pair batches, deferred
all 6,144 direct reads, and had no buffered fills during measurement.
Median batch throughput was 503 and 514.5 pairs/s. Median batch direct
read p95 was 1.77 and 1.71 ms. The batch ranges overlap. The change
removes an allocation and copy per plain chunk; this run does not
establish higher throughput or lower latency.

### Check compact checksum reuse

`member_chunk_checks_manifest_against_verified_frame_checksum` checks
that a valid raw frame still fails on a mismatched manifest checksum,
version, or length. The object-store tests check checksum export from
both the split and pinned readers. On Linux 6.8.0-147, the mounted
short-frame and root and writable-child overwrite checks passed.
The four detached-write tests that failed in the broader filesystem
run failed at the same assertions on the unchanged baseline.

The TideFS-only comparison used one file-backed Pool and alternated
`tidefs/tidefs@3f49a2b` and that source with the checksum patch.
Each build ran twelve 512-pair batches. Both dispatched all 6,144 direct
reads to workers, with no buffered fills in the measured batches.
Median batch throughput was 424.5 and 436 pairs/s and median batch
large-read p95 was 2.28 and 2.15 ms. The batch ranges overlap, so the
comparison does not establish a throughput or latency gain.

### Check vectored pinned payload reads

Run `pinned-manifest.py TIDEFSCTL SCRATCH` in the same private mount
namespace with a baseline from `tidefs/tidefs@1495c869c`. Pass that run's
`syscalls_per_worker_read` to the candidate with `--reference-rate`.
Include `--short-frame` in a separate candidate run to shorten one
transfer and require an exact reply from the split fallback.

On Linux 6.8.0-147, both builds deferred 61 of 64 requests. Worker read
syscalls dropped from 507 to 384. The root and writable-child held
read tests returned exact updated bytes after an overwrite. In a
separate TideFS-only repeat on the same member, twelve 512-pair batches
per build gave medians of 458 and 460 pairs/s and large-read p95 of
1.96 and 1.94 ms. All direct reads were deferred, and the ranges
overlapped. This verifies less worker I/O work, not faster media or a
throughput gain.

### Count member reads on fixed buffered workers

Run `pinned-manifest.py TIDEFSCTL SCRATCH --buffered` with the fixed
buffered worker baseline (`tidefs/tidefs@84f7390f3`). Pass its
`syscalls_per_worker_read` to the candidate with `--reference-rate`.
The test drops Linux page-cache pages for each measured range, checks
all bytes, and counts read syscalls on the worker threads.

On Linux 6.8.0-147, both builds deferred all 64 measured 128 KiB reads.
The baseline made 384 worker read syscalls. Two candidate runs made 192
apiece and reported 64 manifest hits after one fill. These counts do not
measure physical reads, latency, or throughput.

Add `--check-status` instead of `--reference-rate` to verify the live
Pool and dataset reports. The test checks that closing the descriptor
releases the 2,900-byte manifest charge, reimport resets the history,
and an idle sibling Pool reports no activity.

### Count member reads after manifest retention

Run `pinned-manifest.py TIDEFSCTL SCRATCH` in the same private mount
namespace. Use `tidefs/tidefs@12137ea6e` as the baseline and pass its
worker syscall count to the candidate with `--reference COUNT`. The
script measures 64 aligned reads on one fixed read-only descriptor
after the first read. Pool status confirms every measured request
used a worker and none filled the payload cache. All replies must
match the fixture bytes.

On Linux 6.8.0-147, the baseline made 704 worker read syscalls and the
candidate made 512. The 192 avoided calls cover manifest metadata;
payload reads still use exact receipts. A separate writable held-read
case verified the current dirty overwrite, and the same descriptor
could use the worker after sync. Four focused filesystem tests, four
object-store tests, Clippy, and the Rocq check also passed.

The `mixed-reads.py` sweep on the same host used the before, after,
after, before order. Every mixed batch had 256 verified worker reads
and 256 measured owner cache hits. Each table entry is a median of
four batches.

| Build | Mixed rounds/s | Buffered p95 | Large read p95 |
|---|---:|---:|---:|
| TideFS baseline | 183.5 | 0.451 ms | 6.202 ms |
| TideFS retained manifest | 265.0 | 0.284 ms | 3.827 ms |
| OpenZFS 2.2.2, baseline turns | 442.5 | 0.101 ms | 2.480 ms |
| OpenZFS 2.2.2, candidate turns | 529.5 | 0.086 ms | 1.860 ms |

Throughput improved in this run. The OpenZFS control also sped up and
served its second mixed pass from ARC, so the results do not isolate
the full throughput change or compare matched storage bypass.

## Overlap across mounted datasets

The fixture first commits exact content and exports normally. After a cold
reopen, it opens a reader and a writer on **different** files. A test-only
interposer holds the first `fsync` or `fdatasync` on this fixture's exact
member after arming. It pauses only the calling thread, not the owner
process. The reader uses an aligned `O_DIRECT` read so neither a warm kernel
page nor a blocked `open` or `close` can decide the outcome. The `child`
case starts the read on a different FUSE session attached to the same Pool.

In the default (write-first) order, `child` prints `read completed during
stall`. The open handle authorizes the inode, not a byte range. The read
selects and verifies its range on the member. `same` prints `read blocked until
release`: the FUSE session cannot yet dispatch that request.

`--replace-child-before-write` rewrites the child file after opening the
reader but before arming the parent barrier. That read must wait for the
owner and return the replacement bytes.

With `--read-first`, the interposer instead holds the first payload-sized
positioned read on that member. In the `child` case, the parent mount can now
write and complete `fsync` while the child read is still held. The baseline
prints `write blocked until release`; the fixed build prints `write completed
during stall`. Both directions verify exact bytes. `--require-overlap` fails
if the unrelated operation does not complete before release.

The child cases cover plain, multi-chunk direct reads on an independently
attached child of a single-raw-member Pool. It does not simulate power loss or
qualify same-session, same-file, transformed, or degraded I/O.

Run `child --nonzero-offset --writer-manifest first --require-overlap`
with a build that supports detached file preparation. The primary writer's
speculative predecessor read and a sibling writer's member sync are held
at the same time. The cold child must return exact bytes before either is
released. Use `--expect-wait` on the exclusive-pin baseline. For the
later predecessor verification, use `--writer-manifest second` with
`--expect-wait` on the baseline and `--require-overlap` on the candidate.
These mounted rows use an unpressured member; the focused Pool test
checks that the later verification still takes an exclusive pin when an
online checkpoint is due. All three files are checked after reopen.

Run `child --nonzero-offset --read-first --overwrite-admission
overwrite-admission --require-overlap` to hold the 32 KiB attached
overwrite at its admission manifest. The root writer must sync before
the attached write replies. For the baseline use `--expect-wait`. Use
`overwrite-small` for the clean 2 KiB single-chunk overwrite, with
`--expect-wait` on the baseline and `--require-overlap` on the candidate.
`overwrite-tiny` and `overwrite-small-crossing` use `--expect-wait`
for the 1 KiB and cross-chunk controls. Both files are checked after reopen.
For the same clean positioned overwrite on a complete mirror, add
`--mirror`. The gate holds the manifest payload on the peer member.
The unrelated root sync waits on the baseline and completes on the
candidate; both files must reopen with exact bytes.

Use `--overwrite-admission overwrite-sync-whole --mirror` to stage one
whole chunk before arming the gate, then hold the peer manifest during
child `fsync`. The root sync must complete during the hold only on the
candidate. For `overwrite-sync-partial`, hold the exact old chunk on the
peer instead of the manifest. The baseline must wait; the candidate must
let the root sync finish without an early child fsync reply. Check both
files after reopen. `overwrite-sync-crossing` stages a 32 KiB edit across
a chunk boundary and holds the exact second predecessor on the peer.
`overwrite-sync-crossing-hole` crosses into a seeded hole and holds the
exact stored chunk instead. It checks the original hole with `SEEK_HOLE`
and `SEEK_DATA`, then checks exact bytes after reopen.
`overwrite-sync-grow-tail` stages 32 KiB at EOF after a 64 KiB stored
partial chunk. `overwrite-sync-grow-crossing` stages 32 KiB after a
112 KiB tail and crosses into one new chunk. Both hold the exact peer
read of the old tail. Run the new case on the baseline with `--expect-wait`
and on the candidate with `--require-overlap`.

Add `--primary-reader --sibling-writer` to hold the primary overwrite and
check progress of an attached writer instead.

Use `--overwrite-admission overwrite-buffered` to stage a dirty overwrite
before holding the partly overlapping 32 KiB overwrite at its manifest read.
Use `--expect-wait` on the baseline and `--require-overlap` on the candidate.
`--overwrite-admission overwrite-buffered-small --expect-wait` checks the
guarded 2 KiB case. Both second writes also touch committed bytes. Reopen
checks the exact result of applying the two edits in order.
On a mirror, `overwrite-buffered --mirror` crosses one chunk boundary.
Compare `--expect-wait` on the one-chunk baseline with `--require-overlap`
on the candidate. The existing `overwrite-buffered-within-chunk --mirror`
case still overlaps. Use `--expect-wait` with `overwrite-buffered-small`
or `overwrite-buffered-wide` on the candidate: one writes 2 KiB, and the
other has an overlapping dirty extent whose union spans three chunks.

Use `--overwrite-admission overwrite-eof` for a 32 KiB positioned write
starting 4 KiB below a clean EOF. Use `--expect-wait` on the baseline and
`--require-overlap` on the candidate. `overwrite-eof-gap` starts 4 KiB
past EOF and stays in the same chunk; it uses the same verdicts.
`overwrite-eof-gap-crossing` starts in that same chunk but extends into its
successor. Use `--expect-wait` on the baseline and `--require-overlap` on
the candidate. `overwrite-eof-gap-new-chunk --expect-wait` starts in the
successor and stays guarded. Reopen checks the exact prefix and suffix and
the zeros in the gap.

Add `--mirror` to hold the peer manifest. `overwrite-eof` ends in
its original short EOF chunk; `overwrite-eof-crossing-tail` starts
4 KiB below EOF and ends in its successor. For these two cases, use
`--expect-wait` on the baseline and `--require-overlap` on the candidate.
`overwrite-eof-earlier-chunk --expect-wait` starts in the chunk before
the short tail and stays guarded even though it also extends EOF.
The three EOF-gap cases keep their original verdicts.

Use `--overwrite-admission shrink-aligned` to buffer a full-chunk write
and then hold `ftruncate` at its admission manifest. Require unrelated
`fsync` before release with `--require-overlap`; use `--expect-wait` on the
baseline. Use `--overwrite-admission shrink-partial` to put the cut 4 KiB
into a chunk, with `--expect-wait` on the aligned-only baseline and
`--require-overlap` on the candidate. Reopen checks the retained bytes,
then regrows the file and checks that the discarded suffix reads as zeros.
Use `--overwrite-admission shrink-clean` for the same partial cut without a
prior buffered write. Add `--primary-reader --sibling-writer` to hold the
primary truncate and check the attached writer instead.

Use `--overwrite-admission shrink-tail` to hold the actual chunk read
instead of the manifest read. A synced write to an earlier chunk primes
the allocation cache without replacing the tail. Run with `--expect-wait`
on the baseline and `--require-overlap` on the candidate. The
`shrink-tail-cold --expect-wait` control skips priming and is too large
for bounded verification.

Use `--overwrite-admission shrink-cold-batch` for a cold file with seven
committed chunks. Use `--expect-wait` on the baseline and `--require-overlap`
on the candidate. `shrink-cold-removed` holds the read of a chunk beyond
the new EOF instead; the allocation check must still verify that row.

Use `--overwrite-admission shrink-cold-owner-loss --require-overlap`
for the same held read beyond the new EOF. After the unrelated writer
syncs, the runner kills its disposable Pool owner without releasing the
read. It requires the truncate to report a disconnect and a fresh import
to recover both the synced write and the exact pre-truncate file. Add
`--primary-reader --sibling-writer` to reverse the mount roles. This checks
process loss before truncate mutation, not loss of device power.

Use `--overwrite-admission grow-clean` to extend a clean file across a
partial committed EOF. Require overlap on the candidate and a wait on the
baseline. `grow-aligned` holds the first manifest read at an aligned EOF.
`grow-aligned-cold` holds an unchanged row in a seven-row file; use
`--require-overlap` for both on the candidate. `grow-aligned-large
--expect-wait` holds a row beyond the bounded verification path. Reopen
checks the exact original bytes, zero extension, and the hole at the old EOF.

Use `--overwrite-admission grow-tail` to hold the actual short-tail
payload read after warming the allocation cache with a write to an
earlier chunk. Both mount directions should overlap on the candidate and
wait on the baseline. `grow-tail-cold --expect-wait` leaves the allocation
cache cold on a larger file; it verifies the same bytes and zeros after
reopen. `grow-cold-batch` uses seven committed rows and holds the short-tail
read. `grow-cold-prefix` holds an unchanged prefix row instead. Require
overlap for the bounded candidate and a wait on the baseline.

`grow-within-tail` extends the last chunk from 4 KiB to 8 KiB without
crossing a chunk boundary. Require overlap for the bounded cold file and
for `grow-within-tail-warm`, which primes the allocation cache on a larger
file. Use `grow-within-tail-large --expect-wait` to leave that cache cold.

`grow-second-manifest` primes the allocation cache and holds the second
read of the same manifest during aligned growth. Require overlap on the
candidate and a wait on the baseline. `grow-second-manifest-cold
--expect-wait` leaves the larger file's allocation cache cold. Both cases
check the original bytes and the sparse extension after reopen.

`grow-cold-seal` holds the second read of the same manifest in a cold
seven-chunk file during aligned growth. Use `--require-overlap` for both
builds, with `--old-manifest-reads 3` on the baseline and
`--old-manifest-reads 2` on the candidate. The runner counts only reads
at the old manifest's member offset and verifies the hole after reopen.
`grow-cold-tail-seal` uses the same read counts with a short last chunk that
must be rewritten. Reopen checks the original bytes and the zero extension
up to the new EOF.
`shrink-cold-seal` uses the same read counts on a seven-chunk file while
shrinking partway into a retained chunk. It checks the exact shortened
file after reopen and verifies that regrowth returns zeros.

`shrink-warm-seal` and `grow-warm-tail-seal` prime the allocation cache and
hold the second manifest read during a resize that rewrites a boundary
chunk. Use `--expect-wait` on the baseline and `--require-overlap` on the
candidate. Reopen checks the retained bytes and exact EOF, including zero
regrowth after shrink and a zero extension after growth.

`shrink-aligned-warm-seal` holds the second manifest read during clean
shrink to a nonzero chunk boundary; no chunk needs rewriting. Use
`--expect-wait` on the baseline and `--require-overlap` on the candidate.
`shrink-aligned-cold-seal --expect-wait` leaves the larger file cold. Both
check exact EOF and bytes after reopen and zeros after regrowth. With
`--mirror`, these cases hold the first peer manifest read instead of the
second singleton read. Warm aligned shrink overlaps; cold aligned waits.
Use `shrink-warm-seal --mirror` to hold the peer manifest during warm
partial shrink and `shrink-tail --mirror` to hold the exact retained data
chunk instead. Both wait on the aligned-only baseline and overlap on the
partial-shrink candidate. `shrink-tail-cold --mirror` and
`shrink-partial --mirror` still wait: the latter has a buffered write.

`shrink-zero-warm-seal` holds the second manifest read during clean
`ftruncate(0)` after warming the allocation cache. Use `--expect-wait` on
the baseline and `--require-overlap` on the candidate. The larger
`shrink-zero-cold-seal` control still uses `--expect-wait`. Both check
that the reopened file is empty and regrows as zeros.
`shrink-zero-cold-batch` uses the same hold and reopen checks on a cold
seven-chunk file. Use `--expect-wait` on the baseline and
`--require-overlap` on the candidate.

`--overwrite-admission punch-aligned` holds the old manifest read during
a whole-chunk hole punch. Use `--expect-wait` on the baseline and
`--require-overlap` on the candidate. Reopen checks the bytes and size, and the aligned case checks both hole
boundaries with `lseek`.

`--overwrite-admission punch-single-edge` punches 4 KiB within one chunk
and holds the read of that chunk, not the manifest. Use `--expect-wait`
on the baseline and `--require-overlap` on the candidate. Reopen checks
the punched zeros, untouched bytes on both sides, and unchanged file size.

`punch-pair-left` and `punch-pair-right` hold either partial chunk read of
the same cross-chunk punch. The range also covers one whole chunk. Use
`--expect-wait` on the baseline and `--require-overlap` on the candidate.
`punch-one-aligned-edge` and `punch-end-aligned` hold the sole partial
chunk when the other boundary is aligned. Use `--expect-wait` on the
baseline and `--require-overlap` on the candidate.

`punch-past-eof` holds the manifest read for a whole-chunk punch clipped
at aligned EOF; `punch-clipped-edge` holds the partial start chunk. Both
use `--expect-wait` on the baseline and `--require-overlap` on the
candidate. Reopen checks the zeroed range, file size, and sparse boundary.
`punch-clipped-whole-short-tail` holds the manifest read for a fully covered
short final chunk. `punch-clipped-short-tail` holds the sole partial start
chunk when the punch extends through a short tail. Use `--expect-wait` on
the baseline and `--require-overlap` on the candidate. The buffered case,
`punch-clipped-buffered-short-tail --expect-wait`, also verifies the staged
write outside the punched range.

`zero-range-aligned` holds the manifest read for an aligned
`FALLOC_FL_ZERO_RANGE | FALLOC_FL_KEEP_SIZE`. Use `--expect-wait` on the
baseline and `--require-overlap` on the candidate. `zero-range-partial`
shifts the same range by 4 KiB and holds the left boundary chunk read;
`zero-range-partial-right` holds the right boundary instead. Use the same
verdicts. `zero-range-clipped --expect-wait` holds the guarded boundary
read when the request extends past EOF. After reopen, the fixture checks
unchanged EOF, exact visible bytes, and a block charge for the portion
past EOF. The in-file cases still check unchanged `st_blocks`.

With `--mirror`, the peer manifest is held for `punch-aligned`,
`punch-clipped-whole-short-tail`, and `zero-range-aligned`; use
`--expect-wait` on the baseline and `--require-overlap` on the candidate.
`zero-range-clipped` still uses `--expect-wait`.
For one partial boundary, pair `--mirror` with `punch-single-edge`,
`punch-one-aligned-edge` or `zero-range-one-edge` to hold the actual
peer chunk instead of the manifest. Use `--expect-wait` on the baseline
and `--require-overlap` on the candidate.
For two materialized boundaries, `punch-pair-left`, `punch-pair-right`,
`zero-range-partial` and `zero-range-partial-right` hold either peer chunk.
Use `--expect-wait` before paired admission and `--require-overlap` with it.
`punch-pair-left-hole`, `punch-pair-right-hole`, `zero-range-left-hole`
and `zero-range-right-hole` seed a hole in the named boundary and hold
its opposite peer data chunk. Use `--expect-wait` before sparse-boundary
admission and `--require-overlap` with it. Reopen checks exact bytes;
punch checks the resulting hole and freed data charges, and zero range
charges only the part of the seeded hole that became reserved.

`allocate-aligned` holds the manifest read for default `fallocate` one
chunk past an aligned EOF. Use `--expect-wait` on the baseline and
`--require-overlap` on the candidate. `allocate-short-tail --expect-wait`
starts with a file 4 KiB shorter. Reopen checks the original prefix, zero
extension, and a block-count increase for only the allocated chunk.

`allocate-keep-size` holds the second manifest read for a reservation past
EOF with seven cold data chunks. Use `--expect-wait` on the baseline and
`--require-overlap` on the candidate. `allocate-keep-size-short-tail` also
overlaps on the candidate with a short seventh chunk.
`allocate-keep-size-eight` still uses `--expect-wait`. Reopen checks unchanged
bytes and size and a block charge for only the reserved chunk.

`zero-range-grow` holds the second old manifest read during `ZERO_RANGE`
without `KEEP_SIZE`. The reservation is past a clean, chunk-aligned EOF with
seven cold data chunks. Use `--expect-wait` on the baseline and
`--require-overlap` on the candidate. `zero-range-grow-cross-eof` starts
inside the old file and holds the single guarded manifest read; use
`--expect-wait`. Reopen checks exact bytes
through the new EOF and the block charge for newly reserved bytes.

`seek-data` and `seek-hole` hold the manifest read for a sparse seek. Use
`--expect-wait` on the baseline and `--require-overlap` on the candidate.
`seek-data-buffered --expect-wait` stages a write in an earlier hole and
checks that the seek finds it before sync. Add `--mirror` to hold the peer
manifest on a complete mirror. All three check exact bytes after reopen.

`punch-conflicting-rewrite --expect-wait` holds the partial chunk read and
tries to overwrite that chunk through another handle on the same inode.
Linux FUSE serializes the rewrite after the punch, so reopen shows the
rewrite. This does not exercise rejection of a stale read in TideFS. The
raw-member test `punch_hole_rejects_a_pinned_boundary_after_same_chunk_rewrite`
syncs a replacement before completing the old leased read, then checks
that the punch zeroes only its range in the replacement bytes after reopen.

Use `--overwrite-admission append-admission` to hold a 32 KiB `O_APPEND`
write at an aligned EOF. Add `--primary-reader --sibling-writer` to hold
the primary append and check the attached writer's progress. The handle
seeks to zero before the write; reopen checks that the bytes were appended.
Use `--overwrite-admission append-unaligned` to check a 32 KiB append
after a partial final chunk, with `--expect-wait` on the former aligned-only
path and `--require-overlap` on the candidate. Use
`--overwrite-admission append-unaligned-small` for a clean 2 KiB append
that fits in the final chunk: `--expect-wait` on the baseline and
`--require-overlap` on the candidate. `append-small-crossing` still uses
`--expect-wait` because the append crosses a chunk boundary.

Run `child --nonzero-offset --read-first --overwrite-admission append-buffered
--require-overlap` to append 4 KiB without syncing, then hold a 32 KiB
append at the committed manifest read. The root writer must sync before
the second append replies. Use `--expect-wait` on the baseline and
`--overwrite-admission append-buffered-small --expect-wait` for the guarded
2 KiB second append. Add `--primary-reader --sibling-writer` to hold the
primary append and check the attached writer instead. Reopen checks the
old file and both suffixes in order.

On a complete mirror, use the same wait and overlap expectations for
`append-admission --mirror`, `append-unaligned --mirror`,
`append-mirror-crossing-tail --mirror`, and `append-buffered --mirror`.
The crossing case appends 32 KiB with only 16 KiB left in the old tail.
The buffered case stages 4 KiB and appends 32 KiB in the same chunk.
`append-buffered-crossing --mirror` stages 112 KiB and appends 32 KiB
across the boundary. The baseline waits; the candidate must overlap.
Use `--expect-wait` on the candidate for `append-buffered-small --mirror`
and `append-small-crossing --mirror`.
`append-mirror-conflict --mirror --require-overlap` starts another append
to the same file while the peer manifest read is held. Only the unrelated
sync finishes before release; both append suffixes must reopen in order.

Run `child --nonzero-offset --read-first --overwrite-admission append-enospc
--require-overlap` for the refusal case on a disposable 64 MiB singleton.
While the attached append's manifest read is held, the primary writer
writes until even a 4 KiB write returns `ENOSPC`. The attached append must
then return `ENOSPC` from `write` without changing the file. Only then may
the primary writer call `fsync`. Both files are checked after reopen.

Run `child --nonzero-offset` to read 1 MiB starting at 1 MiB, from a file
with different bytes at offset zero. This excludes the old offset-zero plan
prepared at open. Add `--require-overlap` to require this selection to return
exact bytes before the held barrier is released. Use `--read-first` to test
the reverse stall order, or `--replace-child-before-write` to check the exact
replacement range through the old handle without imposing a timing result.

Add `--sibling-writer` to put the writer on a second attached dataset instead
of the primary mount. With `--nonzero-offset --require-overlap`, the reader
must return exact bytes before that sibling's held member barrier is released.
Combining it with `--replace-child-before-write` instead checks that a rewrite
in the reader's own dataset withdraws the view and the old handle returns only
replacement bytes after release.

Run `child --nonzero-offset --sparse-single-payload --require-overlap` for
a window containing just one data chunk between holes. The test verifies
the exact bytes during the held member barrier and the hole boundaries after
reopen. Use `--expect-wait` instead for the old binary. Add
`--replace-child-before-write` without `--require-overlap` to verify that
the old handle waits and returns only the replacement bytes.

Run `child --nonzero-offset --sparse-all-hole --require-overlap` to check a
window containing no data chunks. It must return exact zeros while the
writer's barrier is held. The same baseline and rewrite controls apply.

Run `child --nonzero-offset --short-read aligned --require-overlap` for a
128 KiB direct read of one aligned chunk. Use `--short-read crossing` to
read across two chunks with the same bound. `--short-read eof` checks a
128 KiB request that returns exactly 64 KiB; `--short-read tiny-eof
--expect-wait` checks that a 32 KiB reply still uses the guarded path.

Run `child --nonzero-offset --second-handle keep-first --require-overlap`
to read through a second direct handle to the same inode during the writer's
barrier. Use `--second-handle close-first` to close the first handle before
the barrier. With `--replace-child-before-write --expect-wait`, the second
handle must wait and return only the replacement bytes.

Run `child --nonzero-offset --sibling-writer --primary-reader --require-overlap`
for the reverse layout: a primary-root read during the attached writer's
barrier. Use `--expect-wait` instead for the baseline, and add
`--replace-child-before-write` to that control to rewrite the primary file.
Each row checks exact bytes after reopen.

With the same primary-reader layout, add `--second-file overlap` to check
two distinct primary inodes. Use `--second-file serial` on the one-view
baseline. For the rewrite control, pair `--second-file overlap` with
`--replace-child-before-write --expect-wait` instead of `--require-overlap`:
the untouched inode must complete before release and only the rewritten
inode must wait. The fixture checks both primary files and the writer after
reopen.

Run `child --nonzero-offset --punch reader --expect-wait --second-file overlap`
to check the same two views after a hole punch. The punched inode must wait
and return zeros; its untouched neighbor must complete before release. Use
`--second-file serial` on the baseline, and add `--primary-reader --sibling-writer`
to test the same case on the primary mount. Reopen checks the hole and both
files' exact bytes.

Replace `--punch reader` with `--zero-reader reserve` to check a KEEP_SIZE
zero that reserves one new chunk. The same overlap controls apply. Use
`--zero-reader enospc --second-file serial --expect-wait` to check a refused
reservation: both reads wait, and reopen confirms the original data, EOF,
and block count.

For the reverse stall, use `child --nonzero-offset --sibling-writer
--primary-reader --read-first --require-overlap`. The primary reader opens
with `O_RDWR | O_DIRECT`, so it cannot use a retained read view. The
interposer holds a payload read and the attached writer must sync before
release. Use `--expect-wait` instead on the baseline, or with
`--short-read aligned` for the guarded 128 KiB control on the candidate.

Add `--reader-manifest` to the reverse stall to hold the file's manifest
body rather than its data payload. Omit `--primary-reader --sibling-writer`
to test an attached file and a root writer. Use `--expect-wait` on the
guarded baseline and `--require-overlap` on the candidate. Keep
`--expect-wait` for the candidate's `--short-read aligned` control.

Run `child --nonzero-offset --append-writer --require-overlap` for a held
`O_APPEND` writer. The child read must finish during the barrier, and the
writer's original prefix and appended bytes must match after reopen. Add
`--sibling-writer` to put the append on a second attached dataset.

Run `child --nonzero-offset --require-overlap --observe-capacity pool-status`
or use `--observe-capacity statvfs` to query capacity after opening the cold
reader. Neither observation should force the reader to wait for the later
unrelated writer.

Run `child --nonzero-offset --directory-sync clean --require-overlap`
to sync the cold reader's clean directory after opening the file. The read
must still finish during the later writer's member sync. Use
`--directory-sync dirty` without `--require-overlap` to hold a dirty
directory sync itself: it must withdraw the view before entering the
member barrier. Both rows verify the exact state after reopening.

Run `child --nonzero-offset --second-child --require-overlap` for two exact
reads on separately attached children during one held primary member
barrier. In that case the fixture asks for the reads sequentially. Add
`--replace-child-before-write` to require the
rewritten first child to wait and see its replacement, while the other child
still overlaps.

Add `--second-file overlap` to the two-child write-first case. Both files
on the first child and the file on the second child must read their exact
nonzero-offset ranges before the barrier is released. Use `--second-file
serial` on the one-view baseline. Add `--replace-child-before-write` to the
overlap case to check that the rewritten inode waits and returns its new
bytes, while the untouched inode on the same mount and the sibling still
read. Use `--second-file serial` with the rewrite on the dataset-wide
withdrawal baseline: both files on the rewritten dataset wait, but the
sibling still reads. All cases verify exact contents after reopen.

Run `child --nonzero-offset --file-sync fsync --require-overlap` and repeat
with `fdatasync`. The already-open child first syncs its clean file, then
must return the exact range during the unrelated writer's member barrier.
Use `--expect-wait` instead of `--require-overlap` on the baseline. Both
variants verify both files after reopen.

Add `--read-first` instead to hold the first child's member read, then also
hold the primary writer's member barrier. The second child's exact read must
complete before either gate is released. Omit `--require-overlap` for the
baseline: the second child cannot take a pin and waits for the Pool owner.

Run `same --status-during-barrier busy` to check text and JSON `pool status`
while the member write barrier is held. The live owner must return a
retryable refusal, not cached or offline capacity. The fixture checks current
capacity, topology, and FUSE counters after releasing the barrier. Use
`same --status-during-barrier blocked` with the baseline to reproduce the wait.

Run `child --nonzero-offset --catalog-during-barrier published --require-overlap`
to check `ds ls` on the root and child while the writer holds a member barrier.
Do not prime the inventory: the first listing must show the exact usage of the
child, including a write accepted before the barrier. Both text and JSON must
return space and mountpoints during the hold; JSON marks the values with
`"space_sample": "published"`. Both files must match after reopen. Use `ready`
against the older build that omitted the values under contention, `busy` against
the retryable-refusal build, or `blocked` against a build that waited.

Run `child --nonzero-offset --punch writer --sibling-writer --require-overlap`
to hold a real member barrier inside a sibling's hole punch. The independent
child must return exact bytes before the punch replies. Use `--expect-wait`
instead of `--require-overlap` on the baseline. For the same-file control,
run `child --nonzero-offset --punch reader --second-child --require-overlap`:
the punched file's old handle must wait and return zeros, while the other
child still completes. Both cases check exact bytes and the hole after reopen.

### Independent member placement

```sh
python3 validation/local-read-progress/run.py /path/to/tidefsctl /var/tmp same --placement serialized
python3 validation/local-read-progress/run.py /path/to/tidefsctl /var/tmp child --placement serialized
```

These rows open two files before arming the probe. Each writer overwrites
4 KiB and calls `fsync`. The probe holds A before a member write containing
its unique payload marker. It records B's application write reply, a
successful member write containing B's marker, and B's `fsync` reply
separately. A successful member write here means the kernel accepted the
bytes, not that they are durable. `same` puts both writers on the same FUSE
mount; `child` puts B on an attached filesystem of the same Pool. After
release, both writes must succeed and both files must match after clean
export and reopen. `--placement overlap` requires B's member write before
A is released. It is not expected to pass on the serialized baseline.

## Check the mounted inode budget for detached views

Run the same child read with a private `/run` on a disposable Linux guest.
Use a zero-slot policy to deny retention. The child read must wait for the
held parent writer, then return exact bytes. With one slot it must finish
before the writer is released. Both arms check the files after export and
reopen.

```sh
unshare --mount --propagation private sh -ec '
  mount -t tmpfs -o mode=0755,size=4m tmpfs /run
  mkdir -p /run/tidefs/cache-ram
  printf "%s\n" "$1" >/run/tidefs/cache-ram/limit
  if [ "$1" = 1 ]; then touch /run/tidefs/cache-ram/slot-0; fi
  shift
  exec python3 validation/local-read-progress/run.py "$@"
' sh 0 "$tidefsctl" "$scratch" child --nonzero-offset --view-policy deny --expect-wait
```

For the admitted control, pass `1` and replace `--view-policy deny
--expect-wait` with `--view-policy admit --require-overlap`. Add
`--second-child --replace-child-before-write` to check that the rewritten
file waits but the quiet sibling still reads before release.

On Linux `6.8.0-147-generic`, the unchanged CLI at
`tidefs/tidefs@4998709ae` reported zero retained inode bytes and still
returned the child read before release (`--view-policy deny
--require-overlap`). With accounting, the zero-slot read waited; the
single-slot read overlapped. Rewriting the first child withdrew its
view without delaying the quiet sibling. All four runs recovered exact
state after export and reopen. This checks an enforced residency limit
and a concurrency boundary, not comparative latency or process RSS.

## Let singleton idle reclaim read its inline envelope without the owner

`idle-reclaim.py` unlinks a synced root file, then holds the idle worker's
real `VLFSPLAN` read. `disjoint` syncs a child file during the hold. `stale`
syncs the root instead, so the detached cursor must be discarded and
replanned. `attached` queues the deletion on the writable child instead
and syncs a root file during the child's held manifest read. Use
`--expect-wait` for `attached` on the primary-only baseline, and
`--require-overlap` on the candidate. Each row requires a later raw record
retiring the exact deleted payload, clean export, an absent deleted file,
and exact surviving bytes after read-only reopen. `attached-replace` also
unmounts the child and remounts it read-only before releasing the held read.
The deleted payload must not retire until a writable child mounts again.

Run each row as root in a fresh private mount namespace with a new
`/run` tmpfs. For example:

```sh
unshare --mount --propagation private sh -ec '
  mount -t tmpfs -o mode=0755,size=4m tmpfs /run
  mkdir /run/tidefs
  exec python3 validation/local-read-progress/idle-reclaim.py "$@"
' sh TIDEFSCTL /var/tmp disjoint --require-overlap
```

## Give completed singleton protection its current reclaim turn

In the `ready` row, reattach a writable child with pending unlink debt and
hold the idle worker on the last row of its signed manifest. Queue a root
writer, release the read, then stop the writer at its real member selector.
The baseline (`--expect-wait`) reaches the selector before retiring the
child payload. The candidate (`--require-overlap`) has already written
the exact retirement record. Both must retire the payload before export,
reopen with exact live bytes, and pass scrub of the retained child snapshot.
Use the same private mount namespace setup as above.

## Keep a verified singleton envelope when the owner is busy

Run `busy-envelope` in the same private mount namespace. Hold the idle
worker on the exact post-unlink manifest of a freshly reattached child.
Then hold a live Pool scrub on a root file's content-manifest read and
release the idle read. The main thread must return to the scheduler while
scrub still holds the owner. Count physical reads of that manifest only
until the worker first checks the live anchor. The baseline
(`--expect-wait`) rereads it; the candidate (`--require-overlap`) must
proceed to the anchor check after one read.

`busy-stale --require-overlap` instead holds a root writer at the member
selector. Once the writer publishes, the saved observation cannot advance
the old cursor; the child worker must read again. `attached-replace` checks
the separate read-only replacement boundary. All rows require durable
retirement before export and exact live bytes after read-only reopen.

## Refuse local filesystem unmount before detaching a busy carrier

Run `unmount-busy.py TIDEFSCTL /var/tmp --expect-refusal` in the same
private mount namespace. The probe holds a live root scrub on its real
member manifest read. Child `filesystem unmount` must return the
retryable `owner_busy` error before the read is released. The kernel's
mount ID must stay unchanged, and the text response must tell the caller
to retry. `--expect-wait` checks the old behavior: the original request
stays pending and closes the child after release. Both arms check a clean
export and exact root and child bytes on read-only reopen.

This tests admission, not a time bound for a detach or close that has
already started.

## Shared worker admission

Run the child case with the reader held and a limit of `2` or `0`:

```sh
python3 validation/local-read-progress/run.py /path/to/tidefsctl /var/tmp \
  child --read-first --require-overlap --active-worker-limit 2
```

With two slots, the child read holds both. A new complete-file write must
finish inline while that read is held, and the next write must start write
workers after the read joins. A subsequent scrub can start its own workers.
With a limit of zero, the same operations complete without workers in those
lanes. An attached filesystem cannot override the live owner's limit.

### Two owners on one node

```sh
python3 validation/local-read-progress/two-owners.py /path/to/tidefsctl /var/tmp
```

This test creates two Pools on separate private members in the same Linux
FUSE guest. Both owners mount with `--active-worker-limit 2`. The interposer
holds a member read on a named read worker in each owner, so both two-slot
batches are in flight at once. The test releases the second read and checks
its exact bytes while the first read is still held. It kills the first
owner and checks both files after reopening. This is the owner-local
baseline; it does not exercise a clustered mount or enforce a node limit.

To test the configured node budget, run each policy in a fresh private
mount namespace. The fixture writes only the scratch `tmpfs` at
`/run/tidefs`, not the live host policy. Use an absolute binary path.

```sh
for policy in join kill headroom zero invalid missing; do
  sudo unshare --mount --propagation private sh -ec '
    mount -t tmpfs -o mode=0755,size=4m tmpfs /run/tidefs
    exec python3 validation/local-read-progress/two-owners.py "$1" /var/tmp --node-policy "$2"
  ' sh /path/to/tidefsctl "$policy"
done
```

`join` and `kill` verify that the second owner finishes inline during
contention and starts workers only after the first owner's slots are
returned. `zero`, `invalid`, and `missing` verify that both owners stay
inline. All policies verify committed bytes after reopen.

#### One free slot does not preserve a two-worker read

`headroom` holds `slot-0` from the harness, without starting rebake or
issuing background member I/O. Both mounted owners complete a 1 MiB
direct read inline while only `slot-1` is available. The harness then
locks that remaining slot to check that neither refused batch kept it.
After releasing both locks, the second owner runs the same read on two
workers and the interposer observes actual member I/O there. Both Pools
export and reopen with exact committed data.

Two `headroom` runs and all five existing node-policy controls passed
on Linux `7.0.0-44-generic` with the optimized CLI from
`tidefs/tidefs@c271f6549`. The CLI SHA-256 was
`a8a27164d64d576548103e2d3344c1df71203393588ce05c00da685907a5b004`;
the seven-run log SHA-256 was
`3d66fcea1ce0d0855e74231ef4365948aae5d86eabda7c561bc4d185b40e77e4`.
This verifies progress and slot custody, not read latency under rebake.

#### Split a mounted read between the caller and one worker

With one of two host slots held externally, the private candidate used
the remaining slot. It split the existing verified member plan between
the caller and a reusable worker, kept the pin and permit through the
join, and returned results in request order. The control used the same
optimized CLI without the candidate enabled and ran the plan inline.

In two held-worker runs, the candidate held the only free slot until
the read joined. While it was held at a member read, a second Pool
returned exact bytes inline. The slot was available again after join.
Both Pools reopened exactly in both candidate runs and both controls.

The load comparison used three alternating pairs on Linux
`7.0.0-44-generic`. Each run seeded 16 MiB on a fresh preallocated
256 MiB file-backed singleton, exported, and remounted. Each client
offered 96 direct 1 MiB reads at 5 ms intervals; the second client
started 2.5 ms later. There was no worker hold or background member I/O
from the fixture during the measured reads. Count an offer as missed
when issue slips a full interval; still execute that read. Every run
verified each read and all 16 MiB after clean export and read-only reopen.

| Median of three runs | Inline | Caller and one worker |
| --- | ---: | ---: |
| One client: read p95 from issue | 5.97 ms | 3.99 ms |
| One client: read p95 from offer | 101.37 ms | 5.81 ms |
| One client: missed starts | 94 / 96 | 0 / 96 |
| Two clients: read p95 from issue | 11.43 ms | 6.48 ms |
| Two clients: read p95 from offer | 574.58 ms | 115.46 ms |
| Two clients: missed starts | 189 / 192 | 180 / 192 |
| Export after both waves | 749 ms | 1,332 ms |

The candidate reduced read p95 in every pair, but did not sustain the
two-client offered load. One candidate run missed 33 single-client
starts; two missed none. Export took longer in every pair under overload.
The [fixed-rate repeat](#match-the-export-phase-at-a-sustainable-read-rate)
separates that observation from the ordinary shutdown wait. This is not
a rebake, physical-media, OpenZFS, or Ceph comparison.

| Artifact | Revision or SHA-256 |
| --- | --- |
| Private source | `tidefs/tidefs@4d6f704aa` |
| Candidate diff | `f636e8fec7e81b18917687147920e4f5f40b117f1661ccab2872292910393c27` |
| Optimized CLI | `039023b8888a56054e633547554ed34250cd5d70779401486fee846c885bc5fc` |
| Four custody runs and six load runs | `f7be95c2b2d34815146ae3b872314546ece1b49d8b30a82fc988d05a69e96241` |

#### Match the export phase at a sustainable read rate

Using the same optimized CLI, two clients each offered 48 direct 1 MiB
reads at 30 ms intervals, staggered by 15 ms. The fixture still held one
of two host slots. Each pair used the same delay after the reads before
requesting export: 0, 125, 250, or 375 ms. The four untraced pairs
alternated variant order. Two separate pairs traced owner shutdown
after the reads. Every run issued all reads within their scheduled
interval and verified the exact 16 MiB after read-only reopen.

| Median of four untraced runs | Inline | Caller and one worker |
| --- | ---: | ---: |
| Read p95 from issue | 6.11 ms | 3.28 ms |
| Read p95 from offer | 6.22 ms | 3.42 ms |
| Export after the matched delay | 1,042 ms | 1,042 ms |
| First scheduled offer through export | 2,664 ms | 2,664 ms |

No untraced pair differed by more than 5 ms in export duration. In all
four traced exports, the owner joined one thread for 931–939 ms while
that thread finished a one-second sleep. The longest observed member
sync was under 2 ms. The matching source path is `close_mounted` →
`stop_background_scheduler`: stop sets the cancellation flag and joins
without waking the idle tick thread. The traces establish the shared
wait, not the cause of the earlier overloaded pair difference. Test an
idle wake separately without cutting short a cycle already in progress.

The read pilot remains private: this load did not reproduce an export
penalty, but it does not qualify overload, read faults, or stale views.

| Artifact | SHA-256 |
| --- | --- |
| Twelve-run log | `2ff773e13309d47b3a0ec6884d9b10354f9c31a1e4c4dca84538cd4d302c9c1c` |
| Four owner shutdown traces | `7f9679df12b79d25d98cea6dd409bcd7b824e6b512ff9170c47b1184f732c48a` |

#### Wake the idle scheduler during export

Filesystem close now wakes the scheduler's idle wait before joining
its thread. It uses a dedicated condition variable, so stop does not
wake a service's own waits. The one-second tick interval and clean
export order stay the same. Focused tests checked stop before the
first tick, repeated stop, and a held tick that had to finish before
stop returned.

The FUSE phase sweep above was repeated with release read dispatch in
both variants. The only behavior change was the scheduler wake. Across
four untraced pairs, median export fell from 1,035 to 357 ms. The time
from first scheduled read through export fell from 2,662 to 1,978 ms.
Median issue-to-reply read p95 was 6.57 ms before and 6.48 ms after;
neither mode missed a scheduled start. All twelve runs, including two
traced pairs, reopened with exact data.

In the traced pairs, the idle scheduler join fell from 923–936 ms to
under 1 ms. The remaining shutdown time includes carrier close, owner
polling, and final sync. This change does not bound export when a
service or a device has work in progress.

| Artifact | Revision or SHA-256 |
| --- | --- |
| Matched baseline and wake sources | `tidefs/tidefs@8d8a33855`, `tidefs/tidefs@baf275a25` |
| Twelve-run log | `2caef6c99d2cd006f2977746cdf8fab10878e6f49b7f6bf5ca0edfb28d72e93d` |
| Four owner shutdown traces | `64bcd86e8a3f3d1711235c0ec47e52f590121878017e528dc5516208f5ffeddd` |
| Focused scheduler test log | `6818554b9a22f2e489a0464750b0c647e59652ab238ecae2cd0911a324fc28e4` |
| Two exact-reopen repeats at `tidefs/tidefs@4d2e5eaf2` | `34ca295afd9796a81f990f43a919bc6b95698baff1e924cadf59a787a03fe2ba` |

#### Wake the local owner after accepting export

After the idle scheduler fix, the local FUSE owner could still wait
for its next poll after unmount. An accepted admin export now wakes
that wait. The owner still joins carriers, syncs, exports the labels,
and only then replies. Refusals do not signal the wake. Signal-driven
shutdown still uses the periodic check. Clustered owners and standalone
ublk do not use the new wait.

Matched builds on Linux repeated the same file-backed FUSE phase
sweep. Across eight untraced pairs, median clean export fell from
355 to 93 ms and first scheduled read through export fell from
1,976 to 1,714 ms. Read p95 from issue was 6.25 ms before and 6.39 ms
after; the first sweep showed a larger p95 increase (6.48 to 7.00 ms).
Neither mode missed a scheduled read, and all twenty runs reopened
with exact data. In two separate traced pairs, the interval
from the last carrier-close sync to the first final owner sync fell
from 79–189 ms to about 3 ms. Removing the polling delay does not bound
active I/O or export through a stuck carrier.

A loop-backed refusal fixture stopped at Pool creation on a member
lock, before reaching export. The same FUSE checks on disposable file
members passed on both builds: visible root and child aliases kept
serving, and aliases in a second namespace still required a retry
after detach. Both paths reopened with the exact synced bytes.
The exact-reopen and alias checks passed again after rebasing over
intervening block and FUSE writeback changes.

| Artifact | Revision or SHA-256 |
| --- | --- |
| Matched baseline and wake sources | `tidefs/tidefs@7705b2a8f`, `tidefs/tidefs@1e02e9e66` |
| Phase sweep and loop setup refusal | `fa68fc445d243f9684d442493eddd8cb3d53863021ba4066225adbfabeecda10` |
| Four additional untraced pairs | `ae2dbda134f0fb8d911994957150788d6c13083d469b7cf03bea9d7836d2a773` |
| Four owner shutdown traces | `a7c28f9c3e4a515dd6f24dab9e0d332a64b0144d6e226ed75e69daff507f5bab` |
| File-backed alias refusal and retry | `7c4a061bf5ebe6fa1dddd3fc65e83023d74f45ea9ec385a1bf66d126b9b43e24` |
| Rebased repeat at `tidefs/tidefs@bb672c5c4` | `20dbd0def80e32c5216a9e99db36de32cd5e16a926b2aade9a015305c26d8a09` |
| Rebased repeat at `tidefs/tidefs@d3bf37251` | `c116465f27d62dc37bd45e11b2e324848e72660bb26247615eaa886bcc5defe7` |


## Cancel a signed rebake at the member read boundary

Run `signed_serial_rebake_cancelled_worker_holds_slot_until_collected`
from the Linux `tidefs-local-filesystem` test binary on a disposable 64 MiB
loop member. Set `TIDEFS_TEST_SIGNED_REBAKE_MEMBER` and
`TIDEFS_TEST_STALL_MEMBER` to that device. Preload `stall.so`, built from
`stall.c` as in the other holds. Point `TIDEFS_TEST_STALL_EXACT_READ_OFFSET`,
`TIDEFS_TEST_STALL_ARM`, and `TIDEFS_TEST_STALL_READY` at three unused
paths in one private scratch directory. Set `TIDEFS_TEST_STALL_RELEASE`
to a FIFO in that directory. The fixture writes the exact staged frame
position and releases the hold after checking pin custody.

Tested on Linux `7.0.0-44-generic` at `tidefs/tidefs@b1c8c04d0`. Each
member trace saw three reads (1,402 bytes) from validation start through
refusal, with no writes or barriers. The hold was before `pread64`, not
inside the kernel. The signed test binary SHA-256 was
`5373f3dc5a59057d97831cff1e6972f80ce5fcdedcd153c6aaba87bdab4e270a`.
The run log SHA-256 was
`e6cd02da674d900d0119fac06e9e93fcc6f2573a5d761459f89a389fa1e11e5f`.
