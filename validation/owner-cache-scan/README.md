# Buffered scan pressure on a warm file set

A TideFS mount with a full hot set bypasses a bounded number of cold
fills. This reproducer shows what happens after that allowance runs
out on a live Pool. The same application requests on OpenZFS and
CephFS/FUSE give reference points, not an equal-cache comparison.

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

## Observed on Linux 6.8.0-147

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
