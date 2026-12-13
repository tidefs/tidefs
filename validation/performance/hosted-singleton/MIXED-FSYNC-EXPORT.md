# File sync and export in the mixed singleton workload

File `fsync` accounted for 613 ms of the 673 ms median TideFS batch
before export. Export alone cannot close the gap: TideFS took 816 ms
including export, versus 158 ms for OpenZFS. All six clean read-only
reopens verified the expected bytes.

## Workload

Build the release `tidefsctl` at `tidefs/tidefs@a50621d2b` with
`cargo build --release --locked --offline -p tidefsctl --bin tidefsctl`.
Use the same Linux guest (`7.0.0-44-generic`) and fresh 512 MiB sparse
files on ext4 for both single-member Pools. The guest ran OpenZFS
userland `2.2.2-0ubuntu9.5` and module `2.4.1-1ubuntu5.1`. Both arms
used checksums, no atime updates, and explicit file sync. OpenZFS used
`ashift=12`, `checksum=sha256`, `recordsize=128K`, `sync=standard`,
and compression and dedup off. TideFS used its default file-device
settings and signed roots. The fixture generated deterministic
incompressible data. Host caches were not dropped.

Seed an 8 MiB read file and a separate 4 KiB write target, sync them,
export, then import writable. On one client, repeat 64 times: read the
next 128 KiB, overwrite the 4 KiB file at offset zero, then call
`fsync` on that file. Time each call separately and retain the combined
write-plus-`fsync` latency. Time export through mount disappearance
and TideFS owner exit. Verify the SHA-256 of all 8 MiB and the exact
final overwrite after a new read-only import. Setup, exact-byte checks
and import time are outside the timed batch. Start the three alternating
pairs with OpenZFS, TideFS, and OpenZFS respectively.

## Results

| Trial | Backend | Ops/s | Read p95 (ms) | Write total (ms) | `fsync` total (ms) | Write + `fsync` p95 (ms) | Export (ms) | Batch + export (ms) |
| ---: | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | OpenZFS | 981.56 | 0.452 | 1.47 | 119.44 | 2.052 | 34.56 | 164.96 |
| 1 | TideFS FUSE | 188.10 | 0.152 | 55.62 | 615.84 | 12.119 | 135.81 | 816.28 |
| 2 | TideFS FUSE | 193.48 | 0.118 | 54.35 | 600.30 | 11.855 | 108.23 | 769.81 |
| 2 | OpenZFS | 1041.05 | 0.343 | 1.32 | 113.24 | 1.978 | 34.06 | 157.01 |
| 3 | OpenZFS | 1034.63 | 0.271 | 1.35 | 113.94 | 2.047 | 33.81 | 157.52 |
| 3 | TideFS FUSE | 190.23 | 0.097 | 53.03 | 613.14 | 11.950 | 144.28 | 817.15 |
| | **OpenZFS median** | **1034.63** | **0.343** | **1.35** | **113.94** | **2.047** | **34.06** | **157.52** |
| | **TideFS median** | **190.23** | **0.118** | **54.35** | **613.14** | **11.950** | **135.81** | **816.28** |

TideFS reached 18.4% of OpenZFS operations/s, at 5.84× the combined
write p95. OpenZFS's largest operations/s deviation from its median
was 5.13%; the result misses the target even allowing the full 5% noise
budget. The older `acb41b073` comparison used the same medium type but
did not control host conditions across runs. Its absolute timings do
not establish a speedup for either backend.

In a separate TideFS run, `strace -ff -qq -yy -ttt -T` counted successful
calls against the exact member path. The timed batch issued 31,356
`pread64`, 321 `pwrite64`, 257 `fdatasync`, and one `fsync`. Of the
reads, 19,599 were 493 bytes. The interval from the end of the batch
through export completion added 2,919 member reads and 18 member syncs.
Tracing changed absolute latency and did not identify the callers, so
these are counts for diagnosis, not timing attribution to code paths.

## Next check

Attribute the small repeated reads to specific `fsync` phases before
choosing a change. Bound work by the changed file plus the exact
publication witnesses, rather than total Pool inventory or elapsed
transaction count. Keep fresh selector validation and the durability
barriers until evidence identifies work that can be removed without
changing recovery. Extra read workers would compete for the same queue
without reducing issued work on a small machine. The same issue would
amplify with a larger inventory. This test does not qualify online
rebake, offline command downtime, xfstests, or power-loss recovery.

| Input | SHA-256 |
| --- | --- |
| Release CLI | `ab7917df336724c4fb6f5afeceb0017f33d934b0548b4e43ae8e4ce455bef4bc` |
| Timing fixture | `f432f1c6c6e95082ce4a90f71fd4d5f9d07e887e2fa5c81ebb1fe6e23c5625b1` |
| Timing log | `ee68eab6e22654c4e1f5597e75825f96f4a6c5b54f897ca735368052fbb0f00a` |
| Traced fixture | `e477cbc2da76af373f95989643f3594111bfb6773679b0f232f9f849931a0436` |
| Traced log | `1299e17769481a075d8992dfe27d5272272cb68fdcbafe5372c14cbbc684db23` |
