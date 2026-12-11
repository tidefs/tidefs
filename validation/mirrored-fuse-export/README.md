# Clean export of a quiescent FUSE mirror

Run in an isolated Linux QA guest with FUSE, loop devices, util-linux,
Python 3, and at least 3 GiB free in a private scratch directory. The fault
arm also needs GNU binutils, a C compiler and an unstripped, dynamically
linked default `tidefsctl` package.

```sh
sudo unshare --mount --propagation private python3 -I \
  validation/mirrored-fuse-export/run.py "$CLI" "$SCRATCH"
sudo unshare --mount --propagation private python3 -I \
  validation/mirrored-fuse-export/run.py "$CLI" "$SCRATCH" --fail-barrier
```

Both arms create two fresh, fully allocated 1 GiB members. Twenty-four
updates copy a file, sync it, replace the previous destination, and sync
the directory on the ordinary Writeback FUSE mount. Clean export must
return after the live owner drains, leave the labels `EXPORTED`, and
allow an exact read-only reopen. The second arm rejects one real member
barrier in `close_selected_filesystem`, not a sync in a foreground request
or the label write. It requires a failed export, labels still `ACTIVE`,
and exact file bytes and inode identities on fresh writable recovery
followed by a successful export. Require `MIRRORED-FUSE-EXPORT-PASS`.

For an export latency comparison, alternate at least three clean runs per
build on the same otherwise idle guest. Report workload and export time
separately. This test does not measure reclaimed space, xfstests or OpenZFS
parity, or simulate physical power loss.
