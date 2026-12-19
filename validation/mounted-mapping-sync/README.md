# File sync after read-only FUSE recovery

Run this regression with the Linux `tidefsctl` binary, `/dev/fuse`,
`fusermount3`, and Python 3.11 or later. Use a disposable environment with
mount privileges and an initially empty `/run/tidefs` private to each row.
The runner creates a new sparse regular-file member in the scratch directory.
It does not use a system block device. The optional C hook fails one `fsync`
or `fdatasync` on that exact member file, after the test has synced its guard
and predecessor. Only the test's writable owner loads the hook.

From the repository root, with absolute paths for the CLI and scratch:

```sh
fixture="$PWD/validation/mounted-mapping-sync"
cc -O2 -Wall -Wextra -Werror -fPIC -shared "$fixture/fault.c" \
    -o "$scratch/fault.so" -ldl
for profile in strict writeback; do
  for cache in off on; do
    unshare --mount --propagation private sh -eu -c '
      mkdir -m 700 -p /run/tidefs
      mount -t tmpfs -o size=32m,nosuid,nodev tmpfs /run/tidefs
      exec timeout 45s python3 -I -B "$@"
    ' -- "$fixture/run.py" "$cli" "$scratch" "$profile" "$cache"
  done
done
```

Repeat the two Writeback rows with `"$scratch/fault.so"` as the last
argument to `run.py` inside the same private namespace. The runner retains
its sparse member and owner logs in scratch.

Writeback must preserve the page-boundary edit and the partial last-page
edit after `MS_SYNC` and owner `SIGKILL`, without retaining a `MAP_PRIVATE`
edit. With the injected member-sync error, `MS_SYNC` and a subsequent
file `fsync` must return `EIO`; cold reopen must return the predecessor
instead. Strict uses direct opens and must refuse the writable shared
mapping with `ENODEV`, with no change to the file.

All rows reopen through the ordinary read-only import. File `fsync` and
`fdatasync` must succeed on the valid read-only handle, as directory sync
already does. Opening for write must still return `EROFS`, and export
must leave the whole member unchanged. The mount and the file handles
are real Linux FUSE objects. This test covers a process cut, not power
loss or a native kernel mount.

On VM104 (Linux `7.0.0-44-generic`), all six candidate rows passed.
The stock control reached read-only recovery, then failed file `fsync`
with `EROFS`. An ext4 mount reopened read-only on the same host accepted
both sync calls. The release build used the repository toolchain and the
changed adapter; the two existing unreachable-pattern warnings in
`live_owner.rs` were outside the changed path.

| Artifact | SHA-256 |
| --- | --- |
| Release candidate CLI | `a02fec89ca82ca8c819445cea5f485743fa739b0564d24b032b8001d56c43f29` |
| Stock regression failure | `9ac376b158cb5e74dcdbcf045e9bcb188386eefb4f9076d652a7a323c9c730d1` |
| Candidate six-row run | `2e77b5a666087c859e86fb3d64489d88c8dfb8711a623aebb93639ed0b75ca91` |
| Read-only ext4 control | `d05b36a7ba0d4a328b8cef1aa1faca154dbc57c1318190f125c96c83d976d6d0` |
| Rocq compile and kernel check | `028c8f49fbae48ce3d2157c4fc70e7365ec811a36aa2f6ea05708feed1750ce6` |
