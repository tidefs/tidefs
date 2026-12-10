# Mounted EC: shared append and root selection

The private candidate groups up to four ready full-file `fsync`s on the
ordinary local 2+1 EC mount. It takes only the eligible prefix in request
order and does not wait on a timer to fill a batch. For each file it pins
at most 512 KiB, rechecks the exact dirty version and committed predecessor,
and checks the parent placement receipt against its expected key. The
owner uses one shared data append and readback, then publishes under the
existing root authority. No successful request can skip the final barrier.
This path does not group data-only syncs, attached datasets, kernel
writeback or the block carrier. It does not run separate same-Pool appends
concurrently. The [Rocq model](../../../proofs/local-root/HostedFileBatch.v)
covers the prefix and acknowledgment predicates, not the complete runtime.

## Real mounted boundary checks

On the disposable Linux guest, the fixture waited until two distinct
ordinary `fsync`s reached the FUSE channel. It held a real provider
`pwrite` only when its input contained both files' unique payload markers.
Before release neither caller completed; another Pool process completed
its own `fsync` using the same two-worker provider. The earlier binary
failed the shared-span assertion in the same fixture.

| Test | Selected roots on the held Pool | Reopen result |
| --- | ---: | --- |
| Release and complete (twice) | 1 | Both exact new files |
| Inject partial member append and EIO | 0 | Both exact empty predecessors |
| Kill the owner while the shared append is held | 0 | Both exact empty predecessors; import fenced until provider release |
| Exit after canonical selection, before final `fsync` completion (twice) | 1 | Both exact new files, neither caller succeeded |

The after-selection test trips an explicit private hook immediately after
successful canonical publication, not a guessed member barrier number.
It is an owner-process cut with the Linux guest left running, not a
power-loss test. The on-disk recovery mechanism was not replaced. The
investigation uses release candidate `0c11845e284a1f87ce5dacbc37815417989ca7ec`,
physical-span fixture `ef3ff35694bb3efb350cbae4da9790570380297c` and the
private selection-hook build `c1f97095d2f28e897ec8147b103b8fc3b25638be`.
The ordinary EC read/append overlap and queued write tests also passed.

## Alternating four-client diagnostic

[Workload and media settings](RESULT.md) were unchanged: sixteen 128 KiB
files, one `fsync` per file plus the directory sync, followed by two exact
2 MiB read passes after read-only reopen. The three roles (earlier hosted
revision `fdf87855c`, hosted candidate, and OpenZFS RAIDZ1) rotated over
three runs each on Linux `6.8.0-147-generic`. All nine runs were byte-exact.
The comparison uses the uninstrumented candidate, not the fault build.

| Role | Durable write MiB/s (three runs) | Write p95 ms (three runs) | Median MiB/s / p95 ms |
| --- | --- | --- | --- |
| Prior hosted | 0.154 / 0.238 / 0.167 | 5,055 / 3,156 / 4,393 | 0.167 / 4,393 |
| Hosted batch | 0.162 / 0.200 / 0.270 | 4,201 / 3,690 / 2,889 | 0.200 / 3,690 |
| OpenZFS | 6.614 / 3.098 / 3.462 | 150 / 313 / 268 | 3.462 / 268 |

Write-phase CPU steal was 35.6–37.8%; run-to-run variation exceeded the
5% acceptance limit. The four-client workload does not prove a repeatable
speedup or OpenZFS parity. It was not instrumented to count naturally
formed batches. Next measure that hit rate and the cost of the selecting
and final barriers, then address the remaining ordered work without
weakening exact recovery. Run root-selection and final-barrier failure
checks on the unchanged carrier again, as well as a less noisy bracket.

Alternating log SHA-256:
`e6a464910422399f80e2584c510fa6bebc4671f00698bd38e58e7a9f3805fbc6`.
