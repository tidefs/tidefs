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
| `persist_state_with_runtime_at_transaction_and_snapshot_rewrites` | `PoolRuntime::publish_metadata_with_roots_and_reclaim` | The old live sparse file and the live-only file remain. |
| `PoolRuntime::publish_metadata_with_roots_and_reclaim` | `PoolImportOwner::export`, after filesystem close and before the success reply | The restored sparse file replaces the old live view and the live-only file is absent. |

The helper joins the killed process. A third, untraced case requires the
normal success reply and the same restored state. Fresh read-only FUSE
mounts check both the live and retained snapshot views after each case,
including exact bytes, file size, inode identity, directory entries, and
hole boundaries. Require `INSTALLED-OFFLINE-ROLLBACK-CUTS-PASS`.

These are owner-process cuts, not cuts inside a receipt write, whole-machine
cuts, or physical power removal. The helper does not edit Pool media or
bypass the normal open, authorization, publication, or recovery paths.
