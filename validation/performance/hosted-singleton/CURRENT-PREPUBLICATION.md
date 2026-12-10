# Combined preparation saves work, but the quiet prefix rarely runs

For ordinary 64 KiB writes followed by full `fsync`, the current
singleton FUSE carrier used fewer member syncs with its combined
filesystem checkpoint than when forced to prepare the metadata and
canonical root separately. Most commits still took the **protected
fallback within the combined route**, not the single-prefix fast path.
Do not use the [older hosted split trace](DEPENDENCY-DRAIN.md) as the
current baseline or reintroduce its separate metadata barrier.

## What the comparison isolates

The source base was `80b605597`, including the existing shared prepare
`e4aeaa34d`. Both TideFS roles ran the same diagnostic-capable binary
through foreground `pool import` with ordinary local FUSE, without a
host foreground provider. The default role left combined preparation
eligible. The control explicitly forced the filesystem's existing split
route. Both wrote 16 precreated files on a fresh preallocated 512 MiB
member, synced each file and the directory, and verified 1 MiB twice on
read-only reopen. No acknowledgement or persistence rule changed.

| Diagnostic row | Selections | Single-prefix / protected / split | Owner member sync calls |
| --- | ---: | ---: | ---: |
| One client, current route | 16 | 1 / 15 / 0 | 222 |
| One client, forced split | 16 | 0 / 0 / 16 | 336 |
| Four clients, current route | 10 | 1 / 9 / 0 | 144 |
| Four clients, forced split | 10 | 0 / 0 / 10 | 215 |

For the one-client row, the split control made 16 metadata-batch
`fdatasync` calls and 16 full member `fsync` calls under the canonical
dependency drain that were absent at those sites with the combined
route. The corresponding four-client counts were 10 and 10. The
protected route still ran the Store drain as needed, and both routes
retained selector and final scoped-sync obligations. The table counts
syscalls, not physical flushes. The total difference is for the full
route; it is not the effect of sharing one prefix.

## Why the fast path refused

Two separate runs traced the member's exact admission predicate. Of 16
selections on one client and eight selections on four clients, one in
each used the single prefix. The other 22 all fit the member's prefix
geometry (13,627–19,890 framed bytes). At that check each had both a
nonempty Store commit group and an open intent transaction; none showed
pending reclaim, receipt, pin, spacemap or checksum work. These refusals
were not a shortage of batch bytes. The two rows reopened byte-exact.

The existing protected route can reuse a matching dependency barrier for
the *initial* member sync when no intervening work changes the frontier.
That still runs the Store tail. The quiet single-prefix predicate is
stronger: it cannot stand in for committing or anchoring an open Store
transaction. Widening the prefix size or dropping the transaction check
would not solve the observed case safely.

## Matched performance

Three interleaved uninstrumented four-client runs per role used the same
workload. The OpenZFS reference was 2.2.2. All nine reopened byte-exact.

| Role | Median MiB/s (min–max) | Median file p95 |
| --- | ---: | ---: |
| Current combined route | 0.652 (0.596–0.847) | 509 ms |
| Forced split | 0.359 (0.337–0.426) | 1,031 ms |
| OpenZFS | 6.038 (3.407–15.161) | 104 ms |

Guest steal ranged from 31% to 41%; these are small samples on one guest,
not release qualification. No fresh process or power-loss cut was made
in this comparison. The existing qualification for exact selection is
not replaced by this clean-reopen test. No runtime change landed.

## Next gate

Keep the current protected quote, preflight and fallback. An experiment
on the common busy path must explicitly carry the pending Store
transaction and its anchor, not treat a successful prefix barrier as
completion of the Store drain. Account for reclaim and usage changes
that can move the frontier, keep one selector owner, and prove that a
short write, barrier failure, owner loss or lost completion cannot
advance the wrong root or admit a clean retry. Measure the actual
remaining append and sync count against the current combined route, not
the forced split. Before enabling a new path require exact preselection,
first-copy and postselection recovery, ordinary same-mount progress,
cross-Pool shared capacity and matched OpenZFS runs. This does not claim
the separate filesystem-accounting or Store-anchor work.

## Reproduction pins

Run `compare.py` at the private fixture inside a disposable Linux
namespace with a private empty tmpfs at `/run/tidefs`, with the pinned
CLI and `/bin/false` for the unused provider argument. Use `native 4` for
both TideFS roles and set `TIDEFS_TEST_FORCE_SPLIT_PREPARE=1` only for the
control. The reference uses `zfs 4`. The route rows use `native 1` or
`native 4`, `--routing --phase-trace <new-directory> --sync-stacks`, and
`TIDEFS_TEST_TRACE_COMBINED_PREPARE=1`. The refusal build adds the member
predicate trace. The first fixture used the retired `pool mount` spelling
and failed before workload; it was corrected to foreground `pool import`.

| Pinned evidence | Revision or SHA-256 |
| --- | --- |
| Source base | `80b605597f99f82bba5c8d7a745f33774ec1add0` |
| Diagnostic runtime | `0af24cd83fc65bbdebcad0450113a62a768eccec` |
| CLI | `8d9e5e25d2040732b16af3b042038c2c443a24adc7a1461bf93724f40e586fdb` |
| Workload and sync trace fixture | `8ded7b76abbb8a6c1744b07995c1735d083e11f5` |
| Refusal diagnostic runtime | `79573fa00bb091a7a14979dccff8fe05474bc9df` |
| Refusal diagnostic CLI | `46db075ca9b9701e7864623da9e86b5eb3c16371ee8ba994f3a4e3f4917f4ea5` |
| Retained log manifest | `8a64632f1e9eb7941ac9f6cea76d40317723b728b43196cf4da272c034c0791c` |
