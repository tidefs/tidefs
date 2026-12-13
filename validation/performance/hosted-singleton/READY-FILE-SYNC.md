# No-wait batching of ready file syncs saved no root selections

The ordinary local FUSE owner already shared one selected root across
consecutive file syncs in the sampled workload. A no-wait batch of up to
four distinct, consecutive ready `FSYNC` requests could not remove a
selection in any of the twelve unpaused runs, or in the held two-request
control. Keep ordinary dispatch for this candidate.

## What the census measures

The mounted `fsync` path can publish all buffered writes already admitted
to the filesystem, not just the requesting inode. The adapter flushes the
requesting file first; `prepare_mounted_commit` then calls
`flush_all_write_buffers`. Once the owner selects the root and finishes
its durability work, a later file whose state is already covered can use
the existing clean path. This sharing does not require the kernel to have
sent both sync requests before the first one starts.

The trace polls the real FUSE descriptor with timeout zero after receiving
an `FSYNC` and before dispatch. It never consumes the next request or
changes its dispatch order. A sampled edge qualifies only if the descriptor
was readable and the next observed frame was an `FSYNC` for a distinct
measured inode. The analysis stops at a different opcode, a repeated inode,
or four requests. This is a conservative proxy for a ready prefix: `poll`
does not identify the next frame, and the stock owner dispatches before
reading that frame. It is not a trace of a batching implementation.

The trace joins kernel request IDs to successful replies and counts each
new selector generation once, only when all three selector slots were
written during one call. It rejects short selector writes and reports
unclassified generations separately; there were none. For each imagined
prefix it subtracts one selection only when that prefix contains two
separately selecting calls. The held control makes the first request wait
for actual kernel readability after both files have been written. It tests
the tracer, not ordinary latency or a candidate gather delay.

## Mounted disposition

Each unpaused run wrote 24 precreated files on a fresh 256 MiB raw singleton.
Each client wrote a full 64 KiB image and called `fsync` on the same
handle. The test killed the owner after the file syncs, without a final
directory sync or export. Every fresh read-only mount returned the exact
file set, bytes, and guard twice. The held control did the same with two
files, repeated in a separate smoke run.

| Clients | Runs | Measured syncs | Ready-prefix widths and counts | Selections by run | Removable selections |
| ---: | ---: | ---: | --- | --- | ---: |
| 1 | 3 | 72 | 1: 72 | 24 / 24 / 24 | 0 |
| 2 | 3 | 72 | 1: 72 | 12 / 12 / 12 | 0 |
| 4 | 3 | 72 | 1: 36, 2: 6, 4: 6 | 12 / 16 / 6 | 0 |
| 8 | 3 | 72 | 1: 38, 2: 6, 3: 2, 4: 4 | 8 / 9 / 9 | 0 |
| 2, held | 1 | 2 | 2: 1 | 1 | 0 |

Across the unpaused runs, all 168 measured selections took place during
file syncs. At four and eight clients, the descriptor often became
readable before dispatch, but the next frame could be a write, open,
close flush, release, or metadata operation. Do not cross those operations
merely to widen the batch. The census does not count physical flushes,
measure performance, or qualify another layout or workload. Owner loss
is not power loss.

## Reproduction pins

Run `validation/mounted-ready-file-sync/run.py CLI SHIM SCRATCH ordinary CLIENTS`
in a private Linux mount namespace on disposable scratch with a private
`/run/tidefs` tmpfs. For the readiness control, use `held 2`. Build `SHIM`
from the adjacent `trace.c` with
`cc -O2 -Wall -Wextra -Werror -fPIC -shared trace.c -ldl -o trace.so`.

| Input | Revision or SHA-256 |
| --- | --- |
| TideFS source | `20b75f3b6a890150c36181543ee2ca845f2dbe39` |
| Release CLI | `dc783f2dc69e45fdf05f644025a3f69e280ab7167df359af1ea1f4d17545cbca` |
| Fixture | `faac39fa603808669deac3a91351e35cfb7b1ac98b92d760a56d127919acf7c3` |
| Trace shim | `52397f3d5ca40b8ae9b9bbab6ff2f94a98fd9f70238d67487578015b0d0b5a5b` |
| Census log | `28fa306d250c28cc279d266b7dbe804bc49b7c72acdeda0d19898c4da24b92fc` |
| Linux | `7.0.0-44-generic` |
