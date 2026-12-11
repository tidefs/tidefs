# Repeated copies on a full mounted Pool

On an authorized Linux QA guest, provide an installed `tidefsctl` and a private
scratch directory outside the checkout with room for two 288 MiB source trees
and one 256 MiB disposable member. Run in a private mount namespace with
`/dev/fuse`, GNU `cp`, Python 3, `setfacl`, `findmnt` and `fusermount3` available:

```sh
for profile in strict writeback; do
  unshare --mount --propagation private python3 -I \
    validation/fuse-full-copy-reuse/run.py "$CLI" "$SCRATCH" "$profile" || exit
done
```

Every `cp -rf` pass must hit real `ENOSPC`. There is no remount, explicit
sync, or maintenance request between passes. The two sources contain different bytes. Each replacement pass must
reproduce at least each first-pass file length,
including any partially copied prefix, while preserving file metadata, the
inherited ACLs, and an unrelated guard. The runner checks the new bytes, syncs
the files and directories, kills only the owner it started, and verifies the
same image on a fresh writable mount. It then changes and syncs one existing
same-size xattr on the guard. After export and a read-only reopen, the new xattr
must persist and all other checked data and metadata must remain exact. The
runner removes its disposable image and source files and retains the logs.

The success marker is `FUSE-FULL-COPY-REUSE-RECOVERY-PASS`. This is a companion
for the copy workload in pinned `generic/077`, not a pass of that upstream row.
The default checks a singleton raw file-backed member through FUSE. Add
`--loop-member --passes 6` to run six alternating fills on a disposable Linux
loop device instead. That option also requires permission to configure loop
devices, plus `losetup` and `udevadm`. Neither run checks whole-guest power
loss or performance.

To isolate the first replacement, run the same command with `--first-write`
instead of `--passes`. After the first fill, the runner opens one full 4 MiB
file, truncates it and immediately issues one aligned 128 KiB direct write on
the same descriptor. `ENOSPC` or a short write fails the gate. There is no
sleep, sync, second truncate or maintenance action before the write. A
successful run checks the exact new prefix, the metadata and the untouched
files through the same recovery procedure. Its separate success marker,
`FUSE-FIRST-TRUNCATE-WRITE-RECOVERY-PASS`, is not a full-copy result.

Add `--truncate-donor` to `--first-write` to truncate a different full file
before the target. The runner checks that the donor remains empty with its
metadata unchanged through both imports, and still checks the exact target
prefix and untouched files. This is a separate first-activation regression.
