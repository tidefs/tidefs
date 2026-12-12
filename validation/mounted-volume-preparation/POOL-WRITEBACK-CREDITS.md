# Mixed-carrier preparation credits

A mounted file flush and a named ublk flush can share a Pool preparation
budget without blocking the Pool owner when a third flush needs credit.
The prototype keeps the existing publication and durability rules. It
stays off `master`: it does not buffer whole transactions or let the same
mount accept another request during a held flush. It did not meet the
OpenZFS performance target.

## Mounted control

Build the two source revisions below with `--features block-volume`.
Use `instrument.py SOURCE mixed-credit` and `run.py` from
`tidefs/tidefs@3018f1a68` on `experiment/pool-transaction-writeback`.
Instrument disposable source copies only. Run `mixed-credit-split` on the
control and `mixed-credit-shared` on the candidate as root in separate
private mount namespaces. The runs used Linux `7.0.0-44-generic` in the same
9-vCPU, 18-GiB disposable guest.

Both builds held an ordinary FUSE `fsync` after successful file encoding
and held a named ublk flush after its map and payload preparation. Neither
held the Pool lock at that point. On the split-budget control, another
ublk flush reached preparation. On the shared-budget candidate, the
second ublk flush entered the queue before taking a slot. In both runs a
small `fsync` on another FUSE mount completed before either gate opened.
After releasing the file gate, the queued flush obtained its slot and
finished while the first ublk flush remained held. After export and reopen,
the fixture checked both files and both volumes, including old prefixes
and surrounding holes. This was clean reopen, not crash or power-cut QA.

| Arm | Runtime source | Instrumented CLI SHA-256 |
| --- | --- | --- |
| Split | `cf5788b75f2bc0d5f9419f4ecd48ba8aac8d907a` | `d4addde2f03d34844acdd7e54f981a5f9f97eda7edc1e64fbbb1ccada3f9c518` |
| Shared | `17aeae222383c75284db979b8045c568406ee720` | `d726e917e45a612c8d50dde828fef214f0025408fc935359650350a64ef448f6` |

## Matched mounted file writes

Timing used uninstrumented builds on the same guest and filesystem for
backing media. Each arm used one fresh, preallocated 512 MiB member, with
four clients writing 16 precreated files of 256 KiB each. Every file used
`fsync`, and the timed batch ended with directory `fsync`. All arms used
128 KiB content chunks or records, without compression or deduplication.
The OpenZFS pool used BLAKE3 checksums and `sync=standard`, with cache flushes
enabled. Timing through clean export includes owner teardown and is not a
measure of writeback alone. Each trial reopened read-only and compared all
4 MiB of payload.

| Arm | Median durable MiB/s | Median file p95 (ms) | Median through export (ms) |
| --- | ---: | ---: | ---: |
| TideFS split | 29.50 | 40.88 | 971.01 |
| TideFS shared | 33.69 | 30.96 | 969.66 |
| OpenZFS | 160.49 | 6.99 | 69.88 |

Three rounds rotated the arm order. Both TideFS arms ran ordinary
`pool import --foreground --mountpoint … --options noatime`; neither ran
an external worker. OpenZFS used userspace `2.2.2-0ubuntu9.5` and module
`2.4.1-1ubuntu5.1`. This small timing row does not establish a speedup
from changing credits: the timed workload ran on one FUSE mount, unlike
the mixed contention test. It does establish the remaining gap on that
workload. No xfstests or matched mixed FUSE/ublk timing ran for this slice.

| Timing input | SHA-256 |
| --- | --- |
| Split CLI | `5219ba7b056dd3ddb38aa6524163c761fcf00c14551e5ae56ccb98f2ae7d3e54` |
| Shared CLI | `79ebfa96641bf14979dc37d437d81a47dd6ec7c53b99641b2a0091923dc1adb6` |
| Timing output | `fc5f5c7127c496d8ecbffdaf50ccfbede11db1cbf1b66e6dfbab4104fed26069` |

Next, give ordinary FUSE a bounded way to receive another request during
preparation without copying its payload or losing its exact dirty boundary.
The Pool still owns final publication, and a pending reply cannot retire its
dirty state before the required barrier succeeds. See the
[transaction writeback design](../../docs/design/transaction-writeback.md).
