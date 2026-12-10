# Where durable writes spend time on mounted 2+1 EC

The host provider was not the main source of latency in these runs.
In two four-client runs, waiting for the posted writes to be observed by
FUSE accounted for 0.08 s and 0.12 s. The owner spent 7.69 s and 11.52 s
in the final `fsync` calls, after the hosted file dependencies were
ready. The fixed 16-file workload selected five roots in one run and
nine in the other. The owner sometimes published several files in one
commit and sometimes just one.

## Measurement

Same disposable Linux guest, files, options, real FUSE operations and
reopen checks as [the foreground workload](RESULT.md). Instrumented
build `9ed9d41f703f80ff0470bfeb9ae2bb509e9d6761` is based on the writable
open fix, with probes enabled by `TIDEFS_QA_EC_PROFILE=1`. The harness
saved trace lines between the pre-creation directory sync and the timed
batch's final directory sync. All five runs verified all 2 MiB on both
read passes. Write-phase CPU steal was 34–36%, the build was instrumented,
and no OpenZFS bracket ran here. These are elapsed-time attributions, not
CPU cost, a speedup claim, or a reference comparison.

| Mode / clients | Batch wall s | Final `fsync` s | Root publication s / count | Raw member barrier time s / calls |
| --- | ---: | ---: | ---: | ---: |
| Hosted / 4 (first) | 12.585 | 11.520 | 5.010 / 9 | 5.339 / 318 |
| Provider off / 4 (first) | 16.157 | 15.063 | 6.013 / 12 | 6.308 / 408 |
| Hosted / 1 | 24.992 | 21.659 | 10.499 / 16 | 8.800 / 528 |
| Hosted / 4 (second) | 8.367 | 7.685 | 3.797 / 5 | 4.080 / 198 |
| Provider off / 4 (second) | 11.065 | 9.973 | 4.120 / 10 | 4.107 / 348 |

Columns are **not additive**. Root publication is included in final
`fsync`. Member barriers occur in several phases. The barrier probe
measures the member file's `sync_data` or `sync_all`; it does not count
other flushes, selector writes or ordered CPU work. The queue probe
starts at the FUSE callback, not before the kernel dispatches it. Queued
requests can wait at the same time: their summed wait is not wall time.

## Why it behaves this way

- `advance_file_dependencies` installs the hosted write, then the owner
  runs `sync_prepublication_batch` across the required members in order
  before posting dependency readback. The hosted runs saw three of those
  member calls per staged file at this step. Adding provider threads
  alone does not move these barriers.
- `do_commit_inner` calls `flush_all_write_buffers` before selecting a
  root. In the two four-client hosted runs, up to three other dirty files
  were still buffered at this point. Some later `fsync`s were clean by
  the time their FIFO turn arrived: seven and eleven did not select a
  root. That is incidental batching, not a deliberate admission policy.
- Each selecting call logged 18 raw member barriers in the root
  publication phase and another 12 between that phase and the end of
  final `fsync`. The latter interval includes post-root filesystem work
  and `finish_scoped_sync`; the probes do not assign each of those 12
  calls to a specific derivative table. Source still has separate quota,
  accounting and feature-flag updates after root selection, as well as
  the required final barrier. The unchanged-latest-table shortcuts are
  explicitly scoped to singleton and mirrored raw protection, not this EC
  path. A clean inode can skip a *new* commit, but an uncertain final
  barrier still arms the reopen fence.

## Next acceptance slice

Make bounded `fsync` coalescing explicit for independent dirty inodes on
this existing mounted EC path. Admit only already-ready work from the
same Pool and generation; stop at ordered namespace operations, space
limits, or an incompatible member failure. One owner must select the
root, and no waiter can acknowledge until its exact data version and
all required barriers are covered. Do not remove a barrier because its
call count is high, or move derivative writes out of the transaction
without tracing their recovery consumers.

The first adversarial test should hold a selected batch at a real member
barrier while multiple ordinary writers have entered `fsync`. Demonstrate
one shared root for the exact eligible versions and no premature reply;
then inject a partial write and kill the owner before and after the
selecting checkpoint. Reopen must show the exact predecessor or successor
specified by the cut, with independent Pool progress unchanged. Compare
root and barrier counts on the unchanged workload before qualifying
elapsed time on a less contended guest. This does not substitute for
moving actual independent foreground work into both host pools.

Raw logs, SHA-256 in run order:

```text
9f70f024ac4fbc3ab42104df04450ad1009ead7916429488505a96f5a27b7ce2
d8973a69a90a2489da3f22d7f3c57c91e68f1820dd438398f7db3495d53bad1a
4c4a07451548a5a25d7109368968ab8b022f62fc8412a7c945651fc3f9392795
3b2473046c41c1409e6210fea487ae2374a84d0df62ce859b6033ce0e2baffff
a9939662334dd776a289d3768714e5ec8b4b15d4017cf6e06c5381fc361aab76
```
