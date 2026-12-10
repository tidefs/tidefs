# The final inode sync covers work after root selection

On the private hosted singleton FUSE carrier, the space-accounting phase
advanced the raw record frontier after selection. The final inode sync
then advanced it again. A hold before that sync stopped a disjoint WRITE
in the kernel, even with both selector copies on the successor. This
isolates a remaining owner boundary; it does not authorize skipping the
sync.

## Attribute the writes

The private diagnostic reads the next raw record sequence around each
phase of `PoolDatasetOwner::finish_commit_tail`, and before and after
`finish_inode_sync`. Both the [dependency drain](DEPENDENCY-DRAIN.md) and
[checkpoint prepare](CHECKPOINT-PREPARE.md) continuations were enabled.
The ordinary workload wrote and synced 16 precreated 64 KiB files, then
synced the directory. Both diagnostic rows verified 1 MiB twice after
read-only reopen. The counts below are observed tail invocations, not a
claim that each file got its own selection in the four-client row.

| Phase | One client, 16 tails | Four clients, 9 tails |
| --- | --- | --- |
| Quota table | No sequence advance | No sequence advance |
| Space delta | +3 on 15 tails; +2 on 1 | +3 on 8 tails; +2 on 1 |
| Orphan index or flags, intent clear, rotation and quorum, background tick, intent trim | No sequence advance | No sequence advance |
| Final inode sync | +3 on all 16 | +3 on all 9 |

`commit_space_delta` writes the independent filesystem counters object
with its receipt. It also queues the dataset's logical and reserved
counters in the primary Store's `SpaceBook`. The matching owner stacks
show the payload and receipt appends and a full receipt-authority sync.
Most tails also synced an append for a pending reclaim entry in that
same authority path. The current final `Pool::sync_all` is not that
receipt-authority sync: its owner stacks include the initial member
`fsync`, a reclaim append on most tails, the commit-root append, the
`SpaceBook` append, and the final Store `fsync`. These are syscall
observations, not counts of physical flushes. An unchanged sequence does
not imply no reads, no CPU work, or no possible writes under different
quota, orphan, intent, or maintenance workloads.

## Hold before final inode sync

The owner held after finishing the filesystem commit tail but before
calling `finish_scoped_sync`. The fixture verified both real selector
slots changed to the same successor (generation +1), and the logs for
that operation showed both hosted continuations. The second ordinary
64 KiB WRITE used an already-open disjoint file. It was waiting in the
kernel: no FUSE ingress, member body write or reply. The original `fsync`
also had not replied. A separate Pool completed its write and `fsync`
through the same provider.

- **Release:** the original sync ran and advanced the next record from
  129 to 132. Both files completed explicit `fsync`, and both files and
  the guard reopened exact after owner kill, with no clean subject export.
- **Owner cut:** the selected file reopened with its complete bytes, the
  disjoint file was empty, and the guard stayed exact. The provider did
  not have to die for takeover. The peer bytes also reopened exactly.

This is a process cut, not power loss, and checks file bytes, not
post-cut accounting or all Store authority. In particular, existing
[accounting cuts](../hosted-ec/ACCOUNTING-CUT.md) show that correct file
bytes can coexist with stale independent counters. A selector result
cannot stand in for the later frontier or its required owner work, and
[the final sync failure fence](../../../proofs/local-root/MountedFinalSync.v)
still applies. No runtime was changed on `master`; these are diagnostic
rows, not a new performance bracket.

## Reproduction pins

Run `validation/host-foreground-io/run.py` at the hold fixture with the
pinned CLI and provider in a disposable Linux mount namespace with a
private `/run/tidefs` tmpfs. The rows are
`detached-file-mounted-selector-drain-final-release` and
`detached-file-mounted-selector-drain-final-cut`. The diagnostic traces
use `compare.py` at the pinned workload, `selector 1` or `selector 4`,
`--clean-flush --routing --phase-trace <new-directory> --sync-stacks`, with
`TIDEFS_TEST_TRACE_FILESYSTEM_TAIL=1`,
`TIDEFS_TEST_DEFER_DEPENDENCY_DRAIN=1`, and
`TIDEFS_TEST_DEFER_CHECKPOINT_PREPARE=1`.

| Pinned evidence | Revision or SHA-256 |
| --- | --- |
| Private runtime plus diagnostics | `69e181302a76fb39dbebbe97c9b22c865f9dfbac` |
| Hold fixture | `951efabc12e2080403cc1792fbe40866a4f20f7b` |
| Workload and sync trace | `5a8efad84` |
| CLI | `434561d47dd29f2cac9c2b35d3fd2347e0a782688995837487998d6ac9385fe9` |
| Provider | `8f99662e7d9675d94aa5f66de9793007de225ea38d7076b24720159d3472342e` |
| Retained log manifest | `0f30a343049491f8e72c06be01d6592f6014160d9295e400789fb5121f4f00a8` |
