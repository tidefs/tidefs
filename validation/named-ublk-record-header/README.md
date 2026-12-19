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
