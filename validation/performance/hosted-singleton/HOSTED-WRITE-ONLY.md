# Moving the hosted body comparison after the owner barrier

The [owner-drain trial](HOSTED-OWNER-DRAIN.md) kept two reads of every
hosted body: a byte comparison in the worker and exact verification by
the Pool owner after its member barrier. This follow-up removed the first
read, not the second. It helped at four clients but did not clear the
single-client or OpenZFS gates. The runtime remains private.

## What the worker acknowledges

All hosted modes use the same sealed input and shared worker service. The
new opcode accepts only a complete positioned write. A short write or a
lost result cannot install the reserved records or fall back to another
writer. The ordinary FUSE `write()` reply is backed by the owner's exact
dirty buffer. The trial excludes writes that would flush at the configured
buffer threshold, along with synchronous opens and other shapes excluded
by the original host route.

The raw body and placement receipt are still debt until the owner runs
its existing member barrier and verifies both exact record witnesses.
The canonical selector still refuses outstanding debt. The final file
`fsync()` and on-disk wire formats are unchanged. This does not move verification
of the selected data onto the host read lane.

## Recovery and failure checks

On a disposable Linux FUSE mount, two successful ordinary writes were
visible byte-exact through separate read handles before a file barrier;
none of the three selector copies had changed. The no-fault control
reopened both new files exactly. An injected owner barrier failure and a
corrupt read of the exact staged body after a successful barrier both
returned `EIO` to the original `fsync()`, its retry, and the other file's
`fsync()`. The old selection and both empty predecessor files survived.
A physical short write returned `EIO` before the ordinary write reply;
the file stayed empty live and on reopen, and later syncs were fenced.
Read-only reopen did not modify any of the images.

Separate process cuts before the worker result and after `write()` but
before `fsync()` recovered the predecessor. Only the successful `fsync()`
control selected and recovered its successor. These are not power-loss
or sustained-checkpoint tests.

## Matched measurement

The same executable ran all TideFS modes. The workload used a 512 MiB
file-backed singleton and 16 ordinary 64 KiB writes into precreated files,
with per-file `fsync()` and close, then a directory sync. Each result is
the median of three untraced runs interleaved with OpenZFS 2.2.2. All 30
timing runs and eight separate traced runs verified 1 MiB twice after
read-only reopen.

| Clients | Mode | Median MiB/s | Median file p95 |
| ---: | --- | ---: | ---: |
| 1 | Native TideFS | 6.592 | 10.41 ms |
| 1 | Worker-synced | 5.558 | 12.23 ms |
| 1 | Owner-drained, worker comparison | 5.776 | 15.61 ms |
| 1 | Owner-drained, positioned write only | 5.911 | 12.91 ms |
| 1 | OpenZFS | 26.119 | 2.56 ms |
| 4 | Native TideFS | 9.487 | 30.14 ms |
| 4 | Worker-synced | 10.771 | 23.67 ms |
| 4 | Owner-drained, worker comparison | 11.281 | 25.84 ms |
| 4 | Owner-drained, positioned write only | 13.129 | 19.34 ms |
| 4 | OpenZFS | 47.292 | 6.64 ms |

Both owner-drained variants sent all 16 bodies to the worker in either
client-count trace. The write-only variant eliminated 80 worker member
reads (1,062,288 bytes), with no change in timed owner sync counts (80
and 24) and no worker member syncs. Worker read syscalls in the compared
traces took only 0.29 and 0.28 ms in aggregate. The four-client throughput
and latency change cannot be attributed entirely to time in those calls;
the short run also includes handoffs and scheduling. Input staging and
handoff were held constant, not independently timed.

The [shared read trial](HOSTED-OPEN-VIEW-READ.md) later showed qualified
ordinary read progress but did not change the write result. Independent
same-mount write worker execution remains open. At four clients,
OpenZFS was still 3.6 times as fast, and at one client the candidate still
trailed native TideFS. Keep the port private.

| Item | Revision or SHA-256 |
| --- | --- |
| Private runtime | `f690b1e0650827d94ca5916b44bd76074340b373` |
| Timing and process-cut fixture | `07d179a541f85de4b19bad8896ccaf4171a48c91` |
| Mounted failure fixture | `6a707be1a2144f8b0e79d4a5a7d58a904f50b1f1` |
| Linux `tidefsctl` | `fe37f0f45427b03f2f6496079c5e11c2ed196626590eeaf74cd632a74f106313` |
| Linux `tidefs-host-io` | `4aa8a8d85fda036b57c9481709c446ef8d3779d16f6d09f4a637c0d1fe1f2f82` |
| Retained log and trace manifest | `00089cf6fa2d2ee7704e33d45bd9ec5dfd0d09f17ebfe8d253b18bc11eb48653` |
