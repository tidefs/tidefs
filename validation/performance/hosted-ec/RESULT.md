# Hosted EC foreground comparison: writable open failed under load

The hosted candidate returned `EAGAIN` from an ordinary writable `open`
in all three four-client runs. No hosted four-client run finished the
workload, so there is no concurrent throughput or p95 result for it.
The same-binary provider-off control finished all three runs. No request
was retried to turn a failed run into a timing sample.

## Setup

Disposable Ubuntu 24.04 guest, Linux `6.8.0-147-generic`, nine vCPUs and
18 GiB RAM. Every run used three fresh preallocated 512 MiB files on the
same ext4 backing filesystem. TideFS `771020106131eafe3142446bb0c841d49c930156`
used 2+1 EC, 64 KiB content chunks, `noatime`, and the `data-policy` and
`distributed-repair` release build. Host mode used two read and two write
provider workers; local mode used the same binary without the provider.
OpenZFS `2.2.2-0ubuntu9.5` used RAIDZ1, `ashift=12`, 64 KiB records,
BLAKE3, standard sync and enabled cache flushes, with compression,
deduplication and atime off. This matches the healthy POSIX workload;
it does not assert equivalent degraded or power-loss behavior.

The runner times sixteen 128 KiB writes to pre-created empty files, one
`fsync` per file and a final directory sync. It exports, reopens read-only,
and verifies all 2 MiB byte for byte on the first and repeated read pass.
The first pass starts from a fresh filesystem mount, not a cold backing
filesystem or drive cache. With sixteen samples, each run's p95 is its
slowest operation. No fault injection or tracing was enabled.

On an empty, disposable Linux guest with the pinned binaries and an
extracted OpenZFS userspace matching the kernel module, invoke:

```sh
sudo timeout -k 10s 150s unshare --mount --propagation private bash -ec '
  mount -t tmpfs -o mode=0755,size=4m tmpfs /run/tidefs
  exec python3 "$@"
' bash validation/performance/hosted-ec/compare.py \
  "$TIDEFSCTL" "$TIDEFS_HOST_IO" "$ZFS_USERSPACE" "$MODE" "$CLIENTS"
```

The initial attempt rotated `host local zfs`, `local zfs host`, and
`zfs host local` at both client counts. Two ZFS runs verified their data
but could not export the disposable pool during cleanup; the next two
ZFS trials were refused by the empty-host guard. After explicitly
unmounting before export, six ZFS reference repeats finished. The table
uses those repeats, **not** a fully alternating series. Guest CPU steal
was 32–46% during the durable write phases and run-to-run variation
exceeded the 5% gate. These are diagnostic results, not a speed ratio or
performance qualification. Timed xfstests were not run.

## Verified results

Each timing cell is median throughput (MiB/s) / median run p95 (ms).

| Clients | Mode | Completed | Durable write | First read | Warm read |
| ---: | --- | ---: | ---: | ---: | ---: |
| 1 | host | 3/3 | 0.091 / 2056.73 | 5.211 / 91.40 | 7.330 / 47.75 |
| 1 | local | 3/3 | 0.101 / 1994.00 | 3.314 / 223.69 | 4.396 / 100.29 |
| 1 | zfs | 3/3 | 1.256 / 226.52 | 36.624 / 17.85 | 621.350 / 0.15 |
| 4 | host | 0/3 | — | — | — |
| 4 | local | 3/3 | 0.160 / 4720.46 | 5.598 / 123.35 | 9.321 / 138.19 |
| 4 | zfs | 3/3 | 2.666 / 340.96 | 37.069 / 42.75 | 35.823 / 30.93 |

Individual runs (throughput / p95, in run order):

| Clients | Mode | Run | Durable write | First read | Warm read |
| ---: | --- | ---: | ---: | ---: | ---: |
| 1 | host | 1 | 0.090 / 2056.73 | 4.574 / 137.47 | 4.125 / 158.83 |
| 1 | host | 2 | 0.091 / 2331.32 | 5.407 / 91.40 | 22.742 / 12.34 |
| 1 | host | 3 | 0.111 / 1744.20 | 5.211 / 71.73 | 7.330 / 47.75 |
| 1 | local | 1 | 0.101 / 1994.00 | 9.774 / 48.52 | 20.368 / 13.39 |
| 1 | local | 2 | 0.118 / 1419.25 | 3.314 / 223.69 | 4.140 / 129.72 |
| 1 | local | 3 | 0.094 / 2670.89 | 3.293 / 286.12 | 4.396 / 100.29 |
| 1 | zfs | 1 | 0.999 / 269.66 | 10.906 / 39.15 | 621.350 / 0.26 |
| 1 | zfs | 2 | 2.262 / 164.24 | 37.945 / 7.43 | 972.912 / 0.15 |
| 1 | zfs | 3 | 1.256 / 226.52 | 36.624 / 17.85 | 484.451 / 0.13 |
| 4 | local | 1 | 0.196 / 3920.69 | 5.598 / 123.35 | 3.410 / 355.61 |
| 4 | local | 2 | 0.160 / 4720.46 | 2.135 / 351.99 | 9.321 / 138.19 |
| 4 | local | 3 | 0.126 / 5578.50 | 17.407 / 74.92 | 44.980 / 14.99 |
| 4 | zfs | 1 | 2.666 / 340.96 | 37.069 / 42.75 | 49.988 / 30.93 |
| 4 | zfs | 2 | 2.615 / 374.91 | 11.594 / 96.87 | 35.823 / 2.65 |
| 4 | zfs | 3 | 3.448 / 324.53 | 60.716 / 24.83 | 18.895 / 62.21 |

Payload SHA-256: `88a9407a7205e9d6a8071ef5d8ec965c9895ad94f7eecda0beac771646d3a46c`.
Raw run logs: `7bce4e8a0853bcea1354b24110ac6f473425b2edb379f90f335eacd4164c1caa`
(initial series) and `eb4c91c9370b6afac30263689b3585f0cf2a19fdba09f5d37c04cc4164a2f94a`
(reference repeats).

The first fix is to distinguish opening a writable handle from performing
an actual mutation. Keep the temporary append gate for `O_TRUNC`, data
admission and publication, and keep permanent recovery refusal. Re-run
this unchanged workload without hiding any subsequent close, sync, or
read-admission failures. Use a less contended guest for qualification.


## Writable open follow-up

Candidate `fdf87855c03cf137b9d081a52cb3a778464ac99d` distinguishes
registering a writable handle from changing the file. With the member
write held, `O_RDWR` on an existing file succeeded and the clean close
returned, while `O_TRUNC` returned `EAGAIN` without changing the file.
After an injected partial append, the same writable open returned
`EIO`; cold reopen recovered the exact previous state. The earlier
candidate refused the non-truncating open in the same fixture. The
EC read/append overlap and queued write checks also passed (`357de65cc`).

All three attempts at the unchanged four-client hosted workload finished
without retries and verified both 2 MiB read passes. Values are throughput
(MiB/s) / run p95 (ms).

| Run | Durable write | First read | Warm read |
| ---: | ---: | ---: | ---: |
| 1 | 0.170 / 4,139 | 7.417 / 158.18 | 18.656 / 91.00 |
| 2 | 0.230 / 3,081 | 20.068 / 37.25 | 16.014 / 57.91 |
| 3 | 0.164 / 3,977 | 33.487 / 18.43 | 50.699 / 24.21 |

Write-phase CPU steal was 36.0–36.3%. These were hosted-only reruns against
the same workload, not a fresh alternating OpenZFS comparison. They show
that the request completes, not that the performance target is met.

The [short-read checks](SHORT-READS.md) isolate host-lane routing at EOF
without making a throughput claim.
