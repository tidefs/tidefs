# What still blocks file sync after a hosted append

This report measures the pinned **pre-selected-ledger** private runtime.
The [current native control and selector cuts](NATIVE-GROWTH-CURRENT-SELECTOR.md)
show that TideFS no longer writes filesystem usage after selection on this
workload. The final Store sync remains; there is no equivalent current
hosted trace yet.

Moving the ordinary body onto the host write lane did not remove any
owner-side member sync in the single-client comparison. The four-client
traces show why the remaining work cannot be reduced to the selector:
filesystem counters and the final Store sync accounted for 36 of 60
and 40 of 80 owner syncs, respectively. Neither stage moved to the
provider.

## Matched syscall and FUSE traces

These are five diagnostic runs on the same disposable Linux workload
and executable as [the bounded queue comparison](MOUNTED-ORDINARY-APPEND-WRITE.md#three-waiting-writes).
The timed file window stops before directory sync. In each hosted row,
all 16 ordinary writes issued a physical provider append, one
`fdatasync`, and verified readback of the whole frame. Native routed
none. All five runs checked 1 MiB twice on clean read-only reopen.
Guest steal was about 37%; these are not new throughput acceptance rows.

| Role | Clients | Selector publications | Owner member sync calls | Provider member sync calls |
| --- | ---: | ---: | ---: | ---: |
| Native | 1 | 16 | 224 | 0 |
| Hosted | 1 | 16 | 224 | 16 |
| Native | 4 | 9 | 132 | 0 |
| Hosted, first trace | 4 | 6 | 80 | 16 |
| Hosted, repeat | 4 | 4 | 60 | 16 |

A publication is counted by the two selector copy call sites, not by
an `fsync` request or an assumed batch width. The owner had 14 syncs per
publication in both single-client rows. Do not compare the lower
four-client raw counts as if the number of publications were fixed:
one dirty file sync can include other dirty work, and later syncs can
take the clean path.

| Owner stack phase | Native 1 | Hosted 1 | Native 4 | Hosted 4 | Hosted 4 repeat |
| --- | ---: | ---: | ---: | ---: | ---: |
| Data/extent and small-file dependency batches | 16 | 16 | 15 | 10 | 8 |
| Canonical dependency batch and final dependency drain | 32 | 32 | 18 | 9 | 8 |
| Raw checkpoint prepare and two selector copies | 48 | 48 | 27 | 18 | 12 |
| `commit_space_delta` after root selection | 64 | 64 | 36 | 20 | 16 |
| Final scoped Store sync | 64 | 64 | 36 | 20 | 16 |
| Idle reclaim (not a file sync) | 0 | 0 | 0 | 3 | 0 |

The `commit_space_delta` stack includes the filesystem counter object,
its placement receipt, and strict authority sync. The final scoped sync
includes an initial member `fsync`, an anchor append, and, where dirty,
reclaim and Store accounting appends. These are separate from the
selector and can write new authoritative objects. In the pinned source,
`sync_inode` runs `do_commit` and then `finish_scoped_sync` before
returning success; an uncertain final sync arms the reopen fence even
if the commit has cleared dirty tracking. The provider result has no
authority to satisfy these later operations.

| Hosted row | Last provider readback to WRITE reply, p50 / p95 | Last readback to FSYNC reply, p50 / p95 | Owner sync interval union in FUSE FSYNC window, p50 / p95 |
| --- | ---: | ---: | ---: |
| 1 client | 0.41 / 2.38 ms | 156 / 489 ms | 136 / 368 ms |
| 4 clients | 0.32 / 8.34 ms | 313 / 544 ms | 170 / 333 ms |
| 4 clients, repeat | 0.31 / 88.11 ms | 344 / 853 ms | 122 / 518 ms |

The last readback is the observed member syscall, not the userspace
provider's success reply. The joined interval includes time queued
before the owner reads the `FSYNC` request. The syscall union inside
that request can include work for other files, and it measures elapsed
time, not CPU or exclusive disk time. Percentiles in different columns
are not additive. This rules out the readback-to-WRITE handoff as the
main *median post-readback* cost in these rows; it does not rule out
provider overhead before readback or stalls in its tail.

## Next test

The following was the next test on the old prototype. Use the current
native control above to choose the next implementation.

Start with the exact accounting and reclaim state that must survive a
selected root but precede acknowledgement. Exercise ordinary growing
files, not only already allocated overwrites. Test whether one sealed
checkpoint dependency can cover that state without the later independent
writes. Establish the baseline with read-only checks at the old selector,
each new copy, and before the final sync reply. Compare selected file
bytes, logical and physical usage, accounting debt, and reclaim
exclusion; an uncertain write must still refuse retry or export. Count
syncs per publication and charge any deferred work through checkpoint
and export. Prior work [bypassing fresh Store groups for existing usage
rows](EXISTING-USAGE-ROW.md) did not reduce total four-client syncs, so do
not repeat that change or drop the final barrier just from this census.

## Reproduction

Use the pinned `compare.py` and `trace.c` with `--routing --phase-trace
<new-directory> --sync-stacks`. For hosted rows use `append` with
`--body-only-admission`; for the control use `native`. Resolve member
calls with `summarize_sync_stacks.py` and the pinned Linux binaries. Run
[the append timeline decoder](summarize_hosted_append.py) on the hosted
rows. It requires the complete successful physical syscall sequence for
each of 16 writes, serialized in WRITE reply order, and joins the
same-inode WRITE and FSYNC exchanges by FUSE request ID. It rejects a
failed provider read or an ordering mismatch. This is diagnostic only:
no carrier, barriers, on-disk state, or operator media changed.

| Item | Revision or SHA-256 |
| --- | --- |
| Private runtime and trace fixture | `98a66e826cac627f68093946546b5555eb838f68` |
| Linux `tidefsctl` | `26cf64a5d125228eedca263e8657e9d3bed9dc9e217ef6450500734c94af4701` |
| Linux provider | `1141d4751b4437978ecf2695cb087afab9282e01dd9f54304e0dc711e2765f9e` |
| Retained log and trace manifest | `adb50c83e640a97dc09dcf44c64fde6ccf7dc362b1f168f4a71883783575178b` |
