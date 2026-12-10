# Recreate the Linux 7.0 selftests archive slice

Start with the trusted, uncompressed upstream `linux-7.0.tar`. Use Python
3.11 or later and an existing private scratch directory outside the checkout.
The script verifies the input SHA-256, preserves the subtree's directory
modes, links and file bytes, and verifies the resulting archive and oracle
against the exact inputs used in the earlier mirror comparison:

```sh
bash validation/source-tree-slice/prepare.sh "$LINUX_TAR" "$SCRATCH"
```

The reported directory contains `selftests.tar` and `selftests.json`. Use the
same files on both backends with `scripts/tidefs-source-tree-check.py`.
The slice has 5,198 paths and 25,128,021 file bytes. Recreating it neither
runs the mounted comparison nor qualifies the full Linux source workload.

The [16,384-file archive prefix comparison](linux-7.0-prefix-16384-comparison.md) records a separate input, OpenZFS timings, and TideFS owner-cut and close-fault checks.

## Check recovery after losing the TideFS mount owner

Use a disposable local FUSE mount on a regular member file and a private
mountpoint that no other process will replace. Use the same archive and
oracle for extraction, sync, and verification. Keep both outside the
mount. This is a process-loss test, not a power-loss test.

Start `tidefsctl pool import POOL --foreground --mountpoint MOUNTPOINT
--devices MEMBER` in the background and keep its child PID. Once the mount is ready and the
archive is extracted, run the checker with that PID, executable, and member:

```sh
python3 scripts/tidefs-source-tree-check.py sync-cut "$oracle" "$mountpoint" \
  --owner-pid "$owner" --tidefsctl "$ctl" --member-file "$member"
```

The checker opens a Linux PIDFD, checks the mount namespace, command,
executable and held member, and sends `SIGKILL` only after every file and
then directory sync succeeds, including the mount root. Treat a nonzero
checker status, a missing `owner_cut: true` result, or an unexpected owner
exit as a failed test. Wait for the child to exit from `SIGKILL`, unmount
the dead FUSE mount, and rerun the foreground import against the same member.
Run `verify` once, with its default two exact passes. Use
ordinary `sync`, not `sync-cut`, for an OpenZFS clean-export reference.
