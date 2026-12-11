# Reusing a fresh selector for the final scoped file sync

The private trial removed the final Store `fsync` on the clean raw
singleton path. It preserved the same append, prepare, and selector
syncs. All recovery checks passed, but the four-client timing run had a
higher file p95. No runtime was promoted.

## What the trial reuses

The shared checkpoint publisher already verifies the selected receipt and
checks whether the selector barrier covers the Pool at publication. The
ordinary file `fsync` still runs the filesystem commit tail and calls the
final Store sync separately. That tail can add or expose new work. The
[previous trace](NATIVE-GROWTH-CURRENT-SELECTOR.md) found no member writes
between the final selector sync and the file reply in 21 sampled commits;
that observation alone is not sufficient to omit the final barrier.

The trial carries the exact selection made by the current ordinary root
filesystem commit through its tail under the same owner. Reuse requires
an unchanged direct singleton roster, the same raw root and receipt
locations and selector digest, the receipt at the exact frontier, no
pending Store authority work or dirty `SpaceBook`, and a fresh read of all
three selector copies. A dirty or ineligible path takes the original full
sync. An error in the recheck fences the shared owner and fails the file
sync; it is not permission to retry against the old in-memory choice.
The trial does not change `fdatasync`, directory or mount sync, or volume
flush. The private Rocq model checks the condition on consumption of the
seal, not the implementation or storage persistence.

## Recovery and dirty Store controls

On disposable Linux FUSE, a 64 KiB growth reopened the exact empty file
and 22-byte guard after a cut before the first live selector write. After
the first live copy, reopen returned the exact full file and guard with
65,558 logical and accounted physical bytes. Holding the original
scoped Store sync before entry, with reuse disabled, also recovered the
successor but did not acknowledge. With reuse enabled, a stack-matched
`EIO` on the first selector recheck reached the original `fsync` and its
retry. That image reopened the exact successor. Only the successful
control acknowledged. Every read-only reopen left the image unchanged.
These are owner-process cuts, not power-loss tests.

A separate real raw-member Store test rejected the old selection and
accepted the fresh clean one. It then refused reuse with a dirty
`SpaceBook` row at the same frontier, and again after staging a reclaim
entry and appending a Store object. The full sync ran; cold read-only
reopen recovered the exact selected root, retained object, reclaim row,
new Store object, and the 8,192-byte usage and 1,024-byte reservation.
This tests the lower-level guard, not a mounted dirty-authority case.

## Measured result

The traced comparison used an unchanged 512 MiB file-backed singleton
and 16 precreated files with 64 KiB ordinary writes, full file syncs,
close, and directory sync. The timed syscall census excludes the final
directory sync. Both TideFS roles used the same executable.

| Clients | Mode | Member appends | Member `fdatasync` | Final Store `fsync` |
| ---: | --- | ---: | ---: | ---: |
| 1 | Original | 80 | 64 | 16 |
| 1 | Reuse | 80 | 64 | 0 |
| 4 | Original | 29 | 24 | 5 |
| 4 | Reuse | 29 | 24 | 0 |

A separate untraced run interleaved three trials per arm with OpenZFS
2.2.2. All 18 trials compared 1 MiB twice after read-only reopen. No host
foreground write worker participated in these native comparisons.

| Clients | Mode | Median MiB/s | Median file p95 |
| ---: | --- | ---: | ---: |
| 1 | Original TideFS | 6.254 | 10.75 ms |
| 1 | Reuse | 7.210 | 9.42 ms |
| 1 | OpenZFS | 24.494 | 3.05 ms |
| 4 | Original TideFS | 9.823 | 27.35 ms |
| 4 | Reuse | 11.081 | 29.04 ms |
| 4 | OpenZFS | 37.608 | 8.03 ms |

In this short workload, reuse improved median throughput about 15% with
one client and 13% with four. Four-client file p95 rose about 6% and
OpenZFS still delivered about 3.4 times the four-client throughput. These
runs establish the syscall reduction, not a reliable latency win. Keep
the runtime private. If revisiting it, isolate the cost of the new
selector reads from queue and commit batching with a longer paired run.
A separate priority is to run the hosted write path against the current
raw inventory and selector without restoring the older media format.

| Item | Revision or SHA-256 |
| --- | --- |
| Private runtime | `491f46834dc70c9397fb16fd61a6aa7c22bfcd25` |
| Timing and Rocq fixture | `6fd0aa7007146b20f5505db23e2e240b255fa1a4` |
| Mounted cuts and fault fixture | `f81c82928e91b9511c8d0f296e991d6246c35082` |
| Raw Store control | `65807a59d252f8cb439954d96ee045de2f6b531b` |
| Linux `tidefsctl` | `996f9829fad7e34b9cf67dca4c91a9a74bfad76df4259adb6ca2c31dc355f014` |
| Retained log and trace manifest | `2e6fd2d3193aceed1617b876fa1644a9afa67e86a988064cee97ee28407225d5` |
