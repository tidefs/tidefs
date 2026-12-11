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
phases. Measure how much healthy-read time goes to exact receipt and
body I/O versus owner or FUSE wait before changing the read path.

This compares healthy application calls. It does not match degraded
availability, quantify physical media traffic, time xfstests, or qualify
Ceph, inexpensive physical hardware, or HPC scaling.

| Artifact | SHA-256 |
| --- | --- |
| TideFS CLI | `e18d163ed91a1a2f1072c381efc529406b3180c6fd9d34d07294e5e3023bf1f7` |
| Run log | `fddfa2d3e61f93a71458121840acf12dd9d27e583d601fdfe65b5955d535ec4b` |
