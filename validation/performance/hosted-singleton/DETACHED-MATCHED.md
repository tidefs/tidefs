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
not assign a cause to each request that did not use the worker. The mount
currently admits at most one hosted read at a time; a request arriving while
that slot is pending takes its existing fallback. More host workers alone
cannot remove that admission limit.

| Item | SHA-256 |
| --- | --- |
| Runner with member tracing | `3a7efcd0c04dcaf575db91030090fdc639ac42d39639626ff60b9284d9662bfc` |
| 18 diagnostic rows | `ffa784862e0e317da7732e084bf9d5eac58fdf65f8e24355148d392fd160bd16` |
