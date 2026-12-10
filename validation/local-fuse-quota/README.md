# Local FUSE quota refusal

Run `python3 -I validation/local-fuse-quota/run.py /path/to/installed/tidefsctl`
on a disposable Linux guest with `/dev/fuse`, a private `/run/tidefs`, and
`TMPDIR` on a filesystem that accepts TideFS file-backed members.

The fixture mounts a limited filesystem and an unlimited sibling under one
Pool owner. It checks that a logical quota returns `EDQUOT` on preallocation
and write, while an oversized reservation on the sibling returns `ENOSPC`.
The accepted bytes and the quota refusal must survive export and reopen.

On an authorized guest with Linux loop and FUSE support, add
`--loop --inherited` to test a real block member. This creates a fresh loop
from a temporary sparse image, gives the quota to the child's parent, then
kills the owner after acknowledged sync. Fresh import must preserve the
exact accepted bytes, repeat `EDQUOT` on the child, and return `ENOSPC` on the
unlimited filesystem. The default file-member case still uses clean export.
