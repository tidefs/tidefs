# Mounted rename and timestamp updates after a final member sync error

Run this test in a disposable Linux FUSE guest with a `tidefsctl` build that
retains x86-64 ELF symbols. The test needs root, `/dev/fuse`, loop devices,
Python 3, a C compiler, GNU `nm`, `objdump` and `readelf`, and 2 GiB of private
scratch space. Use a separate mount namespace. Do not run it alongside another
loop test. On private tmpfs, `--sparse-fixtures` skips preallocation.

```sh
for profile in strict writeback; do
  sudo unshare --mount --propagation private \
    python3 validation/mounted-rename-final-sync/run.py \
    /absolute/path/to/tidefsctl /absolute/path/to/private-scratch \
    --coherency "$profile"
done
```

The fault arm injects one `EIO` into a member sync under the final carrier
barrier of a Linux FUSE rename, not the preceding commit. The same owner must
return `EIO` for the rename, subsequent directory `fsync`, a second rename,
and explicit timestamp updates by pathname and by descriptor. After the
owner is killed, a fresh read-only import must recover the first rename and
retain the original timestamps on the other file, with exact inode numbers
and file contents. `--timestamp-reference` expects the old adapter to report
success for both timestamp calls without persisting the changes.

The clean arm checks both timestamp calls and explicitly syncs the file. The
new timestamps and an acknowledged rename must survive owner loss. This
checks sync-error handling and owner loss, not physical power loss.

Add `--replacement` to each invocation to replace an occupied name.
The fixture keeps the displaced inode open, with and without another
hard link. After an acknowledged rename, the descriptor still reads the
old inode and the destination reads the moved file. In the fault arms,
the final barrier returns `EIO` after the root was selected, and the same
owner refuses another rename and directory sync. Each arm kills the owner
before closing the displaced descriptor, then checks the exact namespace,
inode numbers, link counts and bytes on a fresh read-only mount. The
success marker is `MOUNTED-RENAME-REPLACEMENT-PASS`.
