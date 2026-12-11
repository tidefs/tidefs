# What slowed the hosted read trial

The shared host read prototype has two separate costs. On ordinary
successful reads, the owner spends more time verifying the returned frames
than the worker spends reading them. The largest latency spikes have a
different cause: scheduled reclaim withdraws the open view, the adapter
refuses the pending reply, and Linux reissues a 128 KiB read as thirty-two
4 KiB reads on the native path.

## Attribution

On the disposable singleton workload from the [open-view read trial](HOSTED-OPEN-VIEW-READ.md),
we ran the same instrumented binary with native and hosted reads. Three
runs per arm at one and two clients read 16 committed files each. The trace
joins the application interval and inode to the original FUSE `READ` and
its reply by request ID. For hosted reads it also joins the worker's body
and adjacent receipt reads by exact member offset, length and interval.
All 12 runs and 12 reclaim-control runs verified the full 2 MiB set and
verified it again on a read-only reopen. The earlier untraced OpenZFS
comparison stands; these instrumented runs diagnose TideFS rather than
replace that comparison.

| Stage (median per read) | 1 client | 2 clients |
| --- | ---: | ---: |
| Hosted owner manifest and receipt projection | 60 µs | 60 µs |
| Hosted IPC setup before send | 54 µs | 56 µs |
| Send to first worker member read | 61 µs | 84 µs |
| Worker: both positioned member reads, excluding the gap | 29 µs | 28 µs |
| Last worker member read to owner observing terminal status | 50 µs | 441 µs |
| Collect output into owner buffer | 44 µs | 43 µs |
| Owner frame and receipt verification | 414 µs | 440 µs |
| Owner chunk decode and binding checks, before reply | 141 µs | 141 µs |
| Native FUSE read ingress to reply send | 524 µs | 572 µs |
| Hosted-arm FUSE read ingress to first reply send | 988 µs | 1,561 µs |

The hosted stages cover 47 and 48 posts, respectively; one request used
native fallback before posting. The boundary rows each cover 48 requests.
The wait from the second member read to status also includes the worker's
remaining output and the owner's opportunity to collect the result. It is
not a measurement of socket wake latency alone. Medians need not sum to
the boundary median. Trace logging changes timing; read service time on
this fixture is not a cold-device benchmark.

Four posted reads in the attribution runs returned `ESTALE`. In each case,
the application still got exact data, but only after 32 successful small
FUSE reads. Each successful full-size hosted read used three inline
admission reads and two worker member reads. A typical native full-size
read used seven member reads; occasional maintenance bursts increased
that count. Fewer worker syscalls alone cannot account for either the
verification cost or the retry train.

## Scheduled-reclaim control

A second binary logs the withdrawal at the scheduled reclaim callback.
The control omits only registration of that periodic service for the
measured mount; it retains normal foreground and close-time duties. The
private experiment does not remove any reclaim action from the product.

| Clients | Scheduled reclaim | Hosted posts / requests | Stale replies | Extra 4 KiB reads | Median run p95 | Worst run p95 |
| ---: | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | On | 48 / 48 | 1 | 32 | 2.55 ms | 26.59 ms |
| 1 | Omitted | 48 / 48 | 0 | 0 | 2.36 ms | 2.39 ms |
| 2 | On | 46 / 48 | 3 | 96 | 30.62 ms | 41.79 ms |
| 2 | Omitted | 48 / 48 | 0 | 0 | 3.04 ms | 3.11 ms |

Each stale reply matched a populated-view withdrawal after its host post
and before its original FUSE reply. One-client median run p95 hides the
isolated long read; the worst run shows it. This control identifies one
cause, not the cause of every delayed request. Even with the service
omitted the owner still spent about 415–421 µs verifying frames, and at two
clients the median time from the last member read to status was 406 µs.

## Gate for a new design

Do not ship by disabling scheduled reclaim, by treating a matching inode
number as the same view, or by accepting data solely because the original
physical extent is pinned. Split logical reply authority from physical
address custody. Test a real maintenance turn with a held read: a change
that preserves the open handle's exact file contents may keep that
in-flight reply eligible, but a truncate, replacement, detach or failure
must still refuse it. A held extent must not become reusable before
terminal custody, and maintenance must still make bounded progress. On
the verified-success path, reduce or move verification work off dispatch
without dropping any frame, receipt or chunk check. Re-test the two read
widths, stale reply and shutdown gates, and the matched native and
OpenZFS arms. The [follow-up reclaim trial](HOSTED-READ-RECLAIM-JOIN.md)
removed the observed retry train but did not beat native TideFS. The
runtime remains private.

| Item | Revision or SHA-256 |
| --- | --- |
| Phase instrumentation, private | `586a9b0cb86ae6c9fd3e3fc6eee7f631eb7dc3a8` |
| Request-join fixture, private | `0c11528b581baa2db35ffae198cbe3bfb7e29361` |
| Reclaim instrumentation, private | `c6f46ce4ea95529c5a99ec1f849ed17c76e09bd5` |
| Reclaim-control fixture, private | `3c734bb19c24f63fb78b5e819b433034c4f0babe` |
| Phase trace and analysis manifest | `5efcbd83a298eff4b19c2ff5f528f74e55a438048cf7d70bcbf7c0be2cc58a67` |
| Reclaim-control trace and analysis manifest | `bab2cd4aa94143ee20025b0ab925b3e9407efe08030094a16b15640eea5f250c` |
