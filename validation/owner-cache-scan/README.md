# Buffered scan pressure on a warm file set

This workload measures how a live TideFS Pool serves a warm set
before and after cold scans. The same application requests on OpenZFS
and CephFS/FUSE give reference points, not an equal-cache comparison.

## Run the workload

Use a disposable Linux guest with 4 KiB pages, `/dev/fuse`, Python 3,
and no other filesystem workload. Run the carriers one at a time.
For TideFS and OpenZFS, use a root mount namespace with a fresh private
`/run` tmpfs and an empty `/run/tidefs`, as in the
[mounted RAM tests](../mounted-ram-admission/README.md#verify-on-linux-fuse).
Use a scratch directory outside `/run`. Do not run against active
Pools or an existing CephFS directory.

```sh
python3 -B validation/owner-cache-scan/run.py tidefs SCRATCH 127 381 381 127 --cli TIDEFSCTL
python3 -B validation/owner-cache-scan/run.py zfs SCRATCH 127 381 381 127
```

For CephFS, mount a disposable filesystem with `ceph-fuse` and a
private client admin socket. Run `seed-ceph MOUNT/scan` once with
this script. Unmount and start a fresh FUSE client for each trial.
Run `ceph MOUNT/scan SOCKET TRIAL SCAN_FILES` with the same four scan
lengths. The script calls the client's `perf dump` through that socket.
It does not provision, reconfigure, or tear down a Ceph cluster.

Each trial uses 127 hot files and an unrelated scan of 127 or 381
files. All files contain 128 KiB of deterministic bytes. The reader
keeps the file descriptors open, requests random access advice and
drops each file's clean kernel pages with `POSIX_FADV_DONTNEED` before
`pread`. It checks every reply. After one fill pass and two warm passes,
it scans the cold files once, revisits the hot set, and repeats the hot
read. Per-read latency excludes the advice call and byte comparison.
Elapsed phase time includes both. Page-drop advice does not purge the
filesystem's own cache or establish equivalent lower-layer residency.

For TideFS, add `--verify-protection` to require zero fills and
evictions during the scan and 127 hits on return. This mode then
revisits the last 127 scan files in shuffled order on the same live
mount. It checks that they replace the warm set, that their next pass
hits, and that the charged bytes stay the same.

## Original comparison on Linux 6.8.0-147

Two trials per scan length on each carrier, in fixed carrier order.
Values are medians of the two per-trial percentiles for the return to
the warm set. All reads returned the expected bytes.

| Carrier | Return after 127 files, p50 / p95 | Return after 381 files, p50 / p95 | Return counters per trial, short / long |
| --- | ---: | ---: | --- |
| TideFS `tidefs/tidefs@d2d23983` | 1.33 / 2.04 ms | 3.28 / 8.36 ms | 127 / 0 owner hits |
| OpenZFS 2.2.2 | 0.92 / 3.58 ms | 1.12 / 1.58 ms | 127 / 127 demand-data ARC hits |
| CephFS/FUSE 19.2.3 | 2.20 / 4.93 ms | 2.40 / 4.11 ms | 0 / 0 client object reads |

- TideFS retained 15.89 MiB including tables under a 16 MiB dataset
  limit and 32 MiB Pool limit. In each long scan, it bypassed 127 fills,
  then retained 254 cold files and recorded 254 evictions. Every hot
  file missed on return and hit on the following pass.
- OpenZFS used a single file-backed Pool with compression and atime
  disabled and BLAKE3 checksums. The host ARC target was about 751 MiB;
  its measured size after the long scan was about 91 MiB. This scan
  did not fill the ARC. The demand-data counters cover the host ARC.
- CephFS used a loopback cluster with one monitor, manager, metadata
  server, and file-backed BlueStore OSD, with replication set to one.
  The client used the default object-cache configuration. The Squid
  documentation lists a 200 MiB `client_oc_size` default. The Objecter
  counted one read operation per scanned file and none on return.
  These are client operations, not hit ratios or physical disk reads.

The long scan exposes a TideFS admission problem under its mounted
budget. These samples do not establish which cache would retain more
at equal memory, describe a high-availability deployment, or rank the
filesystems across workloads.

## Check long-scan protection and reuse

On the same Linux guest and with the same Pool and dataset limits, run
TideFS at `tidefs/tidefs@f6b943115` without `--verify-protection`, then
run the build that requires exact reuse with that option. Each build
runs two short and two long trials in short, long, long, short order.

| Scan length | Warm hits on return, before → after | Return p50, before → after | Return p95, before → after |
| --- | ---: | ---: | ---: |
| 127 | 127 → 127 | 0.84 → 0.65 ms | 1.35 → 4.34 ms |
| 381 | 0 → 127 | 1.84 → 0.78 ms | 3.83 → 1.08 ms |

Hits are counts per trial. Latencies are medians of the two per-trial
percentiles. The two candidate short-scan return p95s were 0.86 and
7.83 ms, so the short-scan timing does not establish a steady change.

In each long trial, the candidate bypassed all 381 cold fills instead
of admitting 254 after the first 127. Its return pass needed no fills
or evictions. On the same mount, all 127 reused scan-tail files then
entered with 127 evictions and hit on the following pass. Pool and
mount counters agreed. Both builds retained 16,657,680 charged bytes.
This comparison isolates the TideFS policy change. It does not rerun
OpenZFS or CephFS or establish a cross-filesystem performance ranking.
