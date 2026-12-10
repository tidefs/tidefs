# Singleton WRITE and close attribution

**The close tail waited on FUSE `FLUSH`, not handle `RELEASE`.** All 128
four-client close calls contained their own successful `FLUSH` reply.
In 125 of those cases, the `RELEASE` reply had not started when the caller
finished close. In the four runs with admission diagnostics, 15 of the
16 slowest closes (the four slowest per run) parked that exact `FLUSH`
request on the Pool's existing file-barrier wait. This happened with the
selector continuation on **and** off. It is not evidence that the new
continuation made the release handler slower.

## Measurement

The workload and runtime match the [completed selector bracket](SELECTOR-TIMING.md#after-separating-handle-registration): sixteen precreated files, each reopened
and written in 64 KiB with full `fsync` and close, on a fresh preallocated
512 MiB raw member file over ext4. Each row reopened read-only and compared
all bytes twice. No behavior, pool policy or durability boundary changed.

The Linux tracing shim records the request ID, opcode and timestamp after
`read(/dev/fuse)`, and timestamps its corresponding `writev` reply. It
also records the `pread64`, `pwrite64`, `fsync` and `fdatasync` call windows
on just the fixture member in the owner and provider. The runner records
monotonic application syscall windows; the summarizer matches one exact
request and successful reply per phase/inode, and joins the optional
barrier-park diagnostic by request ID. The trace contains timing and call
metadata, not user data. The shim and the additional logging perturb
scheduling: these are diagnostic rows, not new performance acceptance rows.

| Instrumented sample | Four-client runs | `FLUSH` reply p95 from ingress | Close p95 at caller | Parked `FLUSH` in slowest four closes per row |
| --- | ---: | ---: | ---: | ---: |
| Continuation on, boundary trace only | 2 | 645–871 ms | 789–1,042 ms | Not traced |
| Continuation off, boundary trace only | 2 | 29–432 ms | 344–433 ms | Not traced |
| Continuation on, with route diagnostics | 2 | 551–554 ms | 554–653 ms | 8/8 |
| Continuation off, with route diagnostics | 2 | 241–434 ms | 435–636 ms | 7/8 |

Some slow closes also waited before the owner read the request. For the
slowest four closes per run with the continuation on, 24–43% of their
aggregate application time elapsed before FUSE userspace consumed the
request. A `parked` diagnostic proves the request entered the barrier
queue, not how long it spent there or why any particular preceding
operation was slow. The two one-client controls had sub-2-ms
`FLUSH` ingress-to-reply p95, without another writer holding the frontier.

For WRITE, 92–99% of the aggregate application time of the four slowest
requests in each four-client row elapsed after userspace read the request
and before it attempted the reply. That interval can include detached
body/receipt waits, work on other requests, owner dispatch and host
scheduling. It is not a direct measurement of execution time for that WRITE.

The observed member calls covered 44–58% of the four-client write window
by union of elapsed intervals (owner alone 36–49%; provider alone 8–15%).
Calls can overlap, can run for another request and can include guest
scheduling delay. The owner itself still issued 167–251 member
`fsync`/`fdatasync` calls for the sixteen application writes, excluding
the final directory sync. That count does not establish that any individual
barrier is redundant. Neither greater provider concurrency nor faster
`RELEASE` by itself accounts for the observed wait.

## Next validation

Test a clean `FLUSH` fast path only if the owner can prove that the exact
handle/inode has no unflushed data or same-inode work to wait for. Preserve
writeback dirty ownership, the failed-owner/expired-writer fences, and
close-time POSIX lock release. Use dirty and clean `FLUSH` under the same
held receipt/selector, and verify exact recovery. Separately attribute
owner member barriers to their call sites before considering any
coalescing. Keep the matched OpenZFS gate open.

## Reproduction

Use `compare.py --phase-trace <new-directory>` with the pinned CLI/provider
and the same private `/run/tidefs` namespace as the prior bracket. Add
`--routing` for the admission join. Run `summarize_trace.py <row-dir> ...`
after the owner and provider have exited. The successful kernel reply is
joined by the FUSE unique ID; the trace does not infer a reply from an
application counter. No host-wide tracing or package changes are needed.

| Artifact | Revision or SHA-256 |
| --- | --- |
| Runtime source | `497a2e4b278a4c85f04aa2247e77adeeda7b0d8c` |
| CLI | `a5aa113e688b2e1058d2a265a9b241fe9a23f631ccb5401afcda2774c2981a26` |
| Provider | `dbb569cdc57b31a246c63b9a6cfd28a1b21178394d54f88dfacf7ffe085d9380` |
| Boundary runner source | `2aa0174c86b2cee09d95fe06cd72de033e6f94b7` |
| Routed runner and summarizer | `ff92a0e0b6de3cf1b72d7331cb066d180b3fc2b8` |
| Six boundary-row summaries | `d42379389b03b7f3ac7a4ef4d87ebbca945069abc8d5212ce7e3ebc759f5f46e` |
| Four routed-row summaries | `9e8269f530bd763649e14f29d45480dc6816cd65cd7f4c8905a5c84f12768a9c` |
