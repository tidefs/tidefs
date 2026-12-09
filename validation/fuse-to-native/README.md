# Canonical FUSE and native Linux VFS handoff

Start with the installed `tidefsctl`, its native VFS module and the kernel
that module was built for. In a disposable Linux KVM host, run:

```sh
python3 validation/fuse-to-native/run.py \
    "$cli" "$kernel" "$busybox" "$vfs" "$new_scratch" \
    --accel kvm --neighbor-ublk builtin --descriptor-cut backup
```

Run again with a fresh scratch directory and `--descriptor-cut primary`.
The host needs static BusyBox, Python 3, QEMU, `mkfs.ext4`, `debugfs`, `cpio`,
`gzip`, and a C compiler with static libc. Replace `builtin` with the
matching ublk module path if ublk is a module.

The fixture zero-initializes one append-only ext4 file with the installed
CLI, creates the test inode and its hard link through FUSE, and verifies
an indexed ublk volume on the same member. A Unix socket serves only the
scratch disk. After native mount and seed sync it withholds the first
(backup) or second (primary) descriptor write and leaves the request
unanswered until the host kills QEMU. The disk endpoint honors flush and
FUA on preceding requests. The installed native module is not instrumented.

The host compares the before and after member images: exactly five new
frames, with either no new descriptor or the exact successor in the backup
slot. The cold FUSE mount is read-only and requires the expected digest.
It checks bytes, inode and hard links, then the host compares the whole
member again to verify that cold readback did not repair or mutate it.
The test does not model a partial sector write or physical power loss.
`--native-overwrite` without `--descriptor-cut` is a separate cut after
acknowledged `fsync`; without either flag the fixture checks read-only
handoff and corruption refusal.
