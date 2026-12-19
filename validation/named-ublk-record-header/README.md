# Damaged indexed record headers on a named ublk volume

Run as root in an isolated Linux QA guest with ublk, loop devices, and Python
3. Use a CLI built with `block-volume`, an existing `/run/tidefs` directory,
and a disposable scratch directory. Pass absolute paths:

```sh
unshare --mount --propagation private sh -eu -c '
  mount -t tmpfs -o size=8m,mode=755 tmpfs /run/tidefs
  trap "umount /run/tidefs" EXIT
  python3 -I -u "$1" "$2" "$3"
' sh "$PWD/validation/named-ublk-record-header/run.py" /path/to/tidefsctl /scratch
```

The fixture syncs two independent ranges through a named ublk device and
sets `access.readonly=on`. After each fresh read-only attachment, it changes
just the version or kind of the indexed record that backs the target range.
The target read must fail with `EIO` without copying bytes, the unrelated
range must stay exact, and the reads must not change the damaged member.
The fixture restores the header between cases and checks exact bytes after
a final cold attachment. Success prints `NAMED-UBLK-RECORD-HEADER-PASS`.

This covers Linux read error reporting on an attached singleton. It does
not cover starting with damaged metadata, repair, absent members, clustered
exports, or physical power loss.

## Offline-installed QA package

An empty disconnected receiver verified all 42 closure paths of the
[`15d55f849` QA package](../offline-transfer/README.md#installed-fuse-writeback-remount-and-rename-on-15d55f849).
The unchanged fixture from `f7bffdeef` ran against that installed CLI on
VM102, Linux `7.0.0-44-generic`, using a disposable loop-backed member.
Both the unsupported version and unknown kind returned `EIO` without
modifying the caller's buffer. The guard range remained exact and the
full damaged member stayed unchanged during the reads. Restoring each
field recovered the original member hash, and the final cold attachment
returned both exact ranges. The fixture and wrapper exited 0.

| VM102 artifact | SHA-256 |
| --- | --- |
| Unchanged fixture | `ee0ab6a1389130e2d81e6125778a851b15d68ca58bdc2cdd117e276bd00af955` |
| Installed evidence (21 entries) | `824eea72d1e520791cf6c06df3e875922855a70acd03bcebc1cbcd96c7ced7d0` |
