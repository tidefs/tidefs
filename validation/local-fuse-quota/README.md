# Local FUSE quota refusal

Run `python3 -I validation/local-fuse-quota/run.py /path/to/installed/tidefsctl`
on a disposable Linux guest with `/dev/fuse`, a private `/run/tidefs`, and
`TMPDIR` on a filesystem that accepts TideFS file-backed members.

The fixture mounts a limited filesystem and an unlimited sibling under one
Pool owner. It checks that a logical quota returns `EDQUOT` on preallocation
and write, while an oversized reservation on the sibling returns `ENOSPC`.
The accepted bytes and the quota refusal must survive export and reopen.
