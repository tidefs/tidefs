# Healthy read gate for ordinary `2+1` FUSE

Ordinary read-only TideFS FUSE reads remained slower than OpenZFS RAIDZ1
in three alternating pairs. Both returned exact bytes on every first
and repeat pass. This does not qualify enabling mounted shard-body
recovery, broadening cache admission, or shipping the private hosted
read lane.

## Carrier and workload

- TideFS `tidefs/tidefs@34ee31222`: uninstrumented `tidefsctl` built with
  Rust 1.88 using `cargo build --release --offline --locked -p tidefsctl
  --features tidefs-local-filesystem/distributed-repair`. Ordinary FUSE
  import with `erasure=2+1` and 128 KiB filesystem chunks.
- OpenZFS userspace `2.2.2-0ubuntu9.5`, kernel module `2.4.1-1ubuntu5.1`:
  RAIDZ1 with `ashift=12`, BLAKE3, and compression, dedup and atime off.
- Same Linux `7.0.0-44-generic` guest, six vCPUs and 12 GiB RAM. Each arm
  used three fresh sparse 512 MiB files on the same ext4 backing.

Each arm wrote 16 distinct 1 MiB blocks to one file. It called `fsync`
after each write and on the parent directory after the last block.
It then exported, reopened read-only, and read the complete file twice
using buffered POSIX reads. Timed passes include opening the file and
comparing each block with its expected bytes, but not mount time. The
first pass did not evict guest or host backing caches. Run order was
TideFS–RAIDZ1, RAIDZ1–TideFS, then TideFS–RAIDZ1.

## Results

| Phase | TideFS MiB/s, runs 1–3 | RAIDZ1 MiB/s, runs 1–3 | Median MiB/s, TideFS / RAIDZ1 |
| --- | ---: | ---: | ---: |
| Write + sync | 0.828 / 0.760 / 0.823 | 20.772 / 13.527 / 11.730 | 0.823 / 13.527 |
| First read after reopen | 36.712 / 59.618 / 60.795 | 308.963 / 687.503 / 811.838 | 59.618 / 687.503 |
| Repeat read | 42.091 / 25.386 / 50.240 | 1,481.912 / 1,618.729 / 1,595.419 | 42.091 / 1,595.419 |

| Phase | TideFS p95 ms, runs 1–3 | RAIDZ1 p95 ms, runs 1–3 | Median p95 ms, TideFS / RAIDZ1 |
| --- | ---: | ---: | ---: |
| Write + sync | 1,724.024 / 1,843.505 / 1,835.168 | 198.541 / 279.197 / 533.078 | 1,835.168 / 279.197 |
| First read after reopen | 68.842 / 18.413 / 17.541 | 33.233 / 4.762 / 4.143 | 18.413 / 4.762 |
| Repeat read | 61.456 / 194.350 / 62.742 | 1.223 / 1.083 / 1.092 | 62.742 / 1.092 |

Each p95 is the slowest of 16 operations in that run. Guest CPU steal
over the complete runs was 29.30–38.01%. This is too noisy to attribute
a speedup to a code change or draw a precise ratio. Even the fastest
TideFS run had lower throughput than the slowest RAIDZ1 run in both read
phases. The follow-up below measures where the ordinary path spends
time once FUSE dispatches the read.

This compares healthy application calls. It does not match degraded
availability, quantify physical media traffic, time xfstests, or qualify
Ceph, inexpensive physical hardware, or HPC scaling.

| Artifact | SHA-256 |
| --- | --- |
| TideFS CLI | `e18d163ed91a1a2f1072c381efc529406b3180c6fd9d34d07294e5e3023bf1f7` |
| Run log | `fddfa2d3e61f93a71458121840acf12dd9d27e583d601fdfe65b5955d535ec4b` |

## Where the ordinary read spends time

In two Linux trials, raw shard fetch and verification were the largest
measured part of service under the Pool owner (51–53%). The exact receipt
checks took 8–9%. Waiting to acquire the owner after FUSE dispatched the
read was small, even for two readers on the same mount.

The probe used a private timing overlay on `tidefs/tidefs@3231387b8`, built
with the same release command and run on the same guest and file-backed
geometry. Each trial wrote and synced two distinct 16 MiB files, then
reopened read-only. One reader used 1 MiB buffered calls for the first
and repeat passes. The two-reader phase used a fresh read-only mount and
read the two files concurrently. The probe-off controls ran first in
trial 1 and second in trial 2. Every pass returned the exact bytes.

FUSE dispatched 128 requests of 128 KiB per file. Each observed request
made one strict layout read and one strict chunk read. Together they
checked both receipt observations for each object and fetched six shards.
The table sums timings over all requests in each phase; the two-reader
rows include both files. Times are milliseconds.

| Trial and phase | Service under owner | Owner acquisition | Receipt checks | Shard fetch and verification | Decode and logical digest | Other service |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 first | 256.3 | 0.12 | 21.5 | 133.3 | 25.6 | 75.9 |
| 1 repeat | 255.5 | 0.13 | 21.7 | 133.1 | 25.3 | 75.5 |
| 1 two readers | 522.8 | 0.26 | 44.4 | 272.3 | 51.8 | 154.3 |
| 2 first | 247.1 | 0.13 | 21.2 | 128.9 | 23.7 | 73.4 |
| 2 repeat | 272.1 | 0.12 | 22.9 | 143.7 | 26.6 | 78.9 |
| 2 two readers | 566.2 | 0.26 | 50.0 | 290.6 | 54.9 | 170.7 |

The shard timer wraps the member's checked `get`, not just the system
call. The digest check against the shard's placement target is outside
that timer. The remainder also includes filesystem frame checks, copying,
and other owner work. These are elapsed times, not CPU profiles or
physical device latency. Application elapsed time varied with the probe
both off and on. Time outside the owner timers includes FUSE request and
reply handling, logging, and scheduling; it is not a measurement of
FUSE queue wait. The two-reader application intervals overlap and must not
be added and compared with owner service as a single elapsed interval.

This points to overlapping checked reads outside the owner, not tuning
the mutex or removing receipt checks. Even eliminating the entire timed
shard phase would save only about half of owner service in this fixture.
For inexpensive hosts, reuse a bounded worker lane and charge each
in-flight raw record and reply buffer. For streaming, also address request
granularity and the work repeated on every layout and chunk lookup.
Retain both receipt observations and verify exact bytes before returning
them. Demonstrate same-mount progress with a held shard read, then run a
matched timing trial. These measurements do not qualify a throughput
gain, degraded recovery, or a wider read policy. No runtime change landed.

| Artifact | SHA-256 |
| --- | --- |
| Instrumented CLI | `f4f98061713b0523aadc98cb28caa0c23f78ce8dc3704a0d996100b76c793ac7` |
| Per-phase summary | `61718ddd9f8577c4614a6496f6c5683803276d66ff2eea23813dd8acaaa1c0b1` |
| Request timing archive | `5d1dfb605506d9b5e93d9727bd764a68c7551e9df5bd0b5f3931cf9c0f5164bb` |

## Hold one shard on the ordinary path

In two Linux trials, holding a shard read stopped an unrelated read on
the same mount. A read in a separate Pool completed before release in
both trials. After release, both reads on the first mount and a fresh
read-only reopen returned the exact file bytes.

The release CLI from `tidefs/tidefs@92e0cf3c8` used the same build command
as above. Each trial seeded two file-backed `2+1` Pools on Linux
`7.0.0-44-generic`, synced the files and parent directories, exported,
and reopened read-only. Each Pool used three fresh sparse 128 MiB ext4-backed
members. The requests were aligned 128 KiB `O_DIRECT` reads on already
open handles. An unarmed sibling read returned the exact bytes before
the hold.

The test located the systematic shard by its frame and exact fixture
bytes. A one-shot `pread64` wrapper matched the member inode and the
unique payload marker. It held the caller after the 65,686-byte read
returned, but before handing those bytes back to the verifier. It did
not alter the reply or any member bytes. With the gate held, the peer
finished and the same-mount reader was still pending after the 750 ms
observation window. This establishes same-mount interference in this
fixture; it does not separate dispatch queueing from service under the
Pool owner or measure media latency.

Use this as the ordinary-path control when carrying the private hosted
read work forward. The same-mount read must complete while the exact
shard is still held; exact receipt and payload checks must also refuse
damaged evidence. The hold alone does not qualify a throughput gain,
mounted degraded recovery, or a new runtime policy.

| Artifact | SHA-256 |
| --- | --- |
| Release CLI | `8194b8b96efe21644697d7e6b0531ed67eef15766aa4df657f4fc33a811509dd` |
| Run log | `de245ea1f1d655920be498bf2f226f5a50c6c8928c7ae14838ede8b9cae49cc6` |
| Hold logs | `312159acd15a7fbaf6e7e310dc8d58fbd05b25e0b9602c02d7b535901491c795` |

## Check a strict read outside the Pool owner

A private Linux trial used the current Pool's raw read leases to move
one strict `2+1` object read outside the owner. While the worker paused
before its first shard read, the owner served another strict read on the
same Pool. After release, the worker returned the exact bytes, including
the odd final byte. This was a Pool test, not a mounted FUSE result.

On a settled read-only roster, the owner validated all three current
receipt copies and pinned the three exact shard records. The worker
checked every shard, including parity, and verified the assembled
payload's length and digest. The owner then independently verified all
three copies of the same receipt before accepting the bytes. The trial
refused a wrong generation, a writable Pool, and a byte allowance one
short of the three framed shards plus output. That allowance does not
cover receipt work or constitute a shared host memory budget.

Damaging the parity body after capture refused the read. Damaging the
parity member's receipt after body verification refused completion; the
same damage also refused a new capture. Neither read advanced a member
frontier. After restoring the fixture bytes, a fresh read-only open
verified the original receipt and exact payload. The new fixture passed
twice and all 24 focused erasure regressions passed on Linux
`7.0.0-44-generic`. Rocq checked `detached_strict_preserves_all_evidence`
in `EcReadIntegrityErasure.v`; the model assumes the owner and record
checks, it does not prove the worker or dispatcher.

The fixture uses one scoped worker and keeps both receipt observations
under the owner. Do not copy its worker creation into the runtime. A
mounted trial must use shared admission and terminal custody, preserve
the filesystem's manifest and chunk checks, and show same-mount progress
under the hold described above. No runtime path changed, and the
matched OpenZFS gate remains unmet.

| Artifact | Revision or SHA-256 |
| --- | --- |
| Pool base | `tidefs/tidefs@f4f94d5ee` |
| Private trial | `dbf8c19af` |
| Linux test executable | `3ceac19663469f944a0d8f59a4a88ea0b86a172640d975dac05087515b86e512` |
| Regression log | `930addbda41ee41d8c8b4eb6ad34fd77fbcefc65b2b39b6fd4e4f34b3b6fcdc0` |
