# Sealing hosted ordinary writes in the Pool owner's drain

The [ordinary hosted write port](CURRENT-HOSTED-ORDINARY-WRITE.md) put
real mounted writes on shared host workers, but added an extra sync for
every body. This private trial removed that worker sync while preserving
the owner's dependency and publication barriers. Four-client throughput
and latency improved; one client still lost to native TideFS. The
runtime stays private.

## Ownership and durability

The worker writes and compares one immutable body/receipt pair plus its
stop header, then returns a terminal result. The ordinary `write()` can
acknowledge the verified bytes, but does not make the staged body a
durable filesystem edit. The owner retains bounded debt: two exact
record-location and digest witnesses per write, at most eight writes.
The next qualifying barrier on the same member must finish and read back
every witness before clearing that debt. The canonical selector refuses
outstanding debt, and an uncertain barrier or readback fences mutation.
The file `fsync()` still takes the existing final Store barrier. The
worker opcode is distinct from the original separately synced request;
the trial changes no inventory, selector or filesystem wire format.

This path covers ordinary buffered, non-sync opens into empty files on a
direct plain development-file singleton. It does not qualify `O_SYNC`,
`O_DSYNC`, writeback-cached mounts, other member topologies, sustained
append across checkpoints or hosted reads. `HostedOwnerDrain.v` models
why a worker receipt cannot discharge debt and why a failed owner
barrier cannot become success on retry. It is not a storage proof.

## Mounted fault and process cuts

With the owner-drain opcode, cuts before the worker returned its result
and after `write()` returned but before file `fsync()` both retained the
exact predecessor and three unchanged selector copies. A worker readback
mismatch also kept the predecessor and refused subsequent mutation. Only
the file-sync control selected the successor. Each cold read-only
reopen left the member unchanged.

A separate test got ordinary `write()` success for two pre-existing
files, verified the live bytes, and observed no selector change yet. It
then injected `EIO` into an actual owner member `fdatasync()` before
selection. The first file's `fsync()`, its retry, and the other file's
`fsync()` all returned `EIO`. Cold reopen recovered both empty files and
the exact guard. The no-fault control recovered both complete bodies.
Neither test reopened writable to manufacture success. These were
process cuts and error injection, not power-loss tests.

## Matched measurement

The same TideFS executable ran native, worker-synced and owner-drained
roles. Each workload used 16 ordinary 64 KiB writes into precreated files,
with per-file `fsync()` and close, a directory sync, and two byte-exact
1 MiB read passes after read-only reopen. Three untraced runs per arm and
client count were interleaved with OpenZFS 2.2.2; all 24 runs passed the
byte check and measured no guest steal. This is a short file-backed test,
not a claim about sustained media behavior.

| Clients | Mode | Median MiB/s | Median file p95 |
| ---: | --- | ---: | ---: |
| 1 | Native TideFS | 6.812 | 9.96 ms |
| 1 | Worker-synced | 5.937 | 11.23 ms |
| 1 | Owner-drained | 6.273 | 10.87 ms |
| 1 | OpenZFS | 26.650 | 2.82 ms |
| 4 | Native TideFS | 10.177 | 26.93 ms |
| 4 | Worker-synced | 10.763 | 23.76 ms |
| 4 | Owner-drained | 12.888 | 19.80 ms |
| 4 | OpenZFS | 49.258 | 6.32 ms |

In separate traces, all 16 candidate bodies reached the worker at both
client counts. The worker's `fdatasync()` count fell from 16 to zero.
Compared with the worker-synced mode, owner sync counts stayed at 80 and
24 and owner append counts stayed at 80 and 24. Four clients had 12 queued
write arrivals and 12 queued file syncs in both hosted traces; this is not
proof of independent same-mount worker execution.

The [write-only follow-up](HOSTED-WRITE-ONLY.md) removed the worker's
pre-barrier byte comparison without removing the owner's post-barrier
verification. The latter is necessary in this design: a worker's
pre-barrier read does not prove what the owner subsequently sealed. Any
change to when verification happens needs an exact successor and
failure-retry control. The single-client regression, the remaining
OpenZFS gap, and independent same-mount and read-lane gates still rule out
promotion of this prototype.

| Item | Revision or SHA-256 |
| --- | --- |
| Private runtime and timing fixture | `ecf87a630fe5116042ed55d65da3f2b304342cd6` |
| Mounted owner-barrier failure fixture | `8cdca02d5d6bd867c9081f2ea89ebaee66964ee0` |
| Linux `tidefsctl` | `274512c8e7a399af91dafbdf8522dec7b8f0981dd85dc9c5cb1bef9397622f8d` |
| Linux `tidefs-host-io` | `c9415d553b9c98d8b06c4d17c4ab5985ffc3124cca7274b10af026d51a0f2a75` |
| Retained log and trace manifest | `96130d4aae6e6478821a7a91ce3a7407b288030a6499b2178ae611fc994fd3e8` |
