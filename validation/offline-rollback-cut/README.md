# Offline filesystem rollback across owner loss

Run this test as root on an isolated x86-64 Linux QA guest with FUSE, loop
support, Python 3, util-linux, `fusermount3`, and a C compiler and binutils.
Use an installed, unstripped Nix `tidefsctl` and a private scratch directory
outside the checkout. The runner creates three disposable 512 MiB loop
members, one per case, and keeps the failed case's image and logs.

```sh
cc -std=c17 -O2 -Wall -Wextra -Werror \
  -o "$SCRATCH/cut-at-symbol" validation/offline-rollback-cut/cut-at-symbol.c
unshare --mount --propagation private python3 -I \
  validation/offline-rollback-cut/run.py "$CLI" "$SCRATCH/cut-at-symbol" "$SCRATCH"
```

Each case exports a Pool with an acknowledged sparse file, a retained
snapshot of its earlier contents, and an acknowledged live-only file.
The offline `snapshot rollback --devices` command runs in the same way as
an operator invocation. The helper arms at a function entry, then sends
`SIGKILL` at the second entry. If the installed CLI skips either entry, the
case fails rather than treating an uninterrupted command as evidence.

| Arm at entry to | Cut at entry to | Exact recovery required |
| --- | --- | --- |
| `persist_state_with_runtime_at_transaction_and_snapshot_rewrites` | `PoolRuntime::try_publish_combined_filesystem_checkpoint` | The old live sparse file and the live-only file remain. |
| `PoolRuntime::try_publish_combined_filesystem_checkpoint` | `PoolImportOwner::export_offline`, after filesystem close and before the success reply | The restored sparse file replaces the old live view and the live-only file is absent. |

The helper joins the killed process. A third, untraced case requires the
normal success reply and the same restored state. A fresh read-only
`pool import` verifies the live view before any recovery export. After
either cut, a writable import verifies the same view and exports the
Pool. The retained view is mounted read-only with `snapshot export`,
which requires exported labels. Both FUSE views check exact bytes, file
size, inode identity, directory entries, and hole boundaries. Require
`INSTALLED-OFFLINE-ROLLBACK-CUTS-PASS`. The cut points cover the ordinary
singleton's combined checkpoint and the synchronous offline export;
a missed symbol is not evidence about another checkpoint path.

These are owner-process cuts, not cuts inside a receipt write, whole-machine
cuts, or physical power removal. The helper does not edit Pool media or
bypass the normal open, authorization, publication, or recovery paths.

On December 14, 2026, the disconnected QA-signed `tidefs/tidefs@fab4ade97`
CLI passed these three cases with FUSE on the Linux `6.8.0-147-generic`
receiver. That kernel is not the package's Linux 7.3.8 test kernel.
The signed manifest SHA-256 is `d5b71a9ef08c2b2461f54c1e9e385a0526a1e5916db4362c378e76d1dd8a2ed1`;
the run log SHA-256 is `cb92670806da65605a1280b9543e122788e250a5260a5e29aac30e2470c576a1`.
