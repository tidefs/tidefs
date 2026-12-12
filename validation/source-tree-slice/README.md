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

## Attribute the cost of a small mirrored extraction

A synthetic 320-path archive reproduced the foreground gap on the same
Linux `7.0.0-44-generic` guest. This is not the selftests slice. It has
256 files (64 empty), 32 directories, 32 symlinks, and 3,071,392 file
bytes. Three alternating pairs used fresh preallocated 384 MiB member
files, two per mirror. TideFS used its default local FUSE path. OpenZFS
used standard sync, checksums on, and compression, deduplication, and
atime updates off. Both ran `tar -xpf`, explicitly synced each file
and directory, exported cleanly, and passed two exact reopen checks.

| Median of three untraced runs | TideFS | OpenZFS |
| --- | ---: | ---: |
| Extract | 1.368 s | 0.065 s |
| Extract through explicit sync | 1.638 s | 0.100 s |
| Clean export | 0.097 s | 0.039 s |

In two separate traced TideFS runs, every nonempty file close contained
one `fdatasync` on each member; empty file closes contained none. The
192 data closes took 1.71–1.75 s in each trace, of which 0.60–0.61 s
was inside those member barriers. The 32 symlink creates took another
1.06–1.07 s and contained 302 `fdatasync` and 148 `fsync` calls across
the two members in each run. File opens, writes, and metadata calls
also contributed. Tracing inflated extraction time; use these traces
to locate work, not to estimate untraced speedups.

The file close path showed no duplicate data barrier per member to
remove. Start with symlink creation: check whether the target and
creation attributes can share one publication, keeping inode number
reservation, ownership and ACL inheritance, the mirror acknowledgment
floor, and error reporting. Require exact recovery and fault checks
before claiming a gain. The application sync schedule was matched, not
the durability or error guarantees of ordinary close. These results do
not qualify either filesystem for equivalent failure recovery or the
full archive workload.

| Artifact | Revision or SHA-256 |
| --- | --- |
| TideFS CLI source | `tidefs/tidefs@d3bf37251` |
| Synthetic archive | `2c6f1540ca22f701b5b627a7fca38962426f281d92b629cf7cd7da2975190985` |
| Timing and exact reopen log | `d51bcae7105ebd8fadd117ae0dbf620998451bce8a53d55d31afe0d24c827fcf` |
| Tar and member syscall traces | `1a223f7b69ff6036027418c72ae844646e241f11d6e6ac546440ba300e5ad365` |
