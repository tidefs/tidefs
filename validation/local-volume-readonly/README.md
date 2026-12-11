# Local named ublk read-only authority

Run `python3 -I -u validation/local-volume-readonly/run.py /path/to/installed/bin/tidefsctl`
as root in an isolated Linux guest with ublk, FUSE, `blockdev`, and disposable
ext4 scratch space (`TMPDIR`). Use a private `/run/tidefs` for live owner
records. The fixture creates its own sparse file-backed Pool; it never uses
an existing block device as a Pool member.

The fixture reads back a synced canary through ublk, checks the kernel's
disk mode and discard limit, and attempts a write. It covers both a direct
`access.readonly=on` and an inherited value when attaching through FUSE
and through a standalone Pool owner. A local `off` must still permit writes.
For standalone read-only owners, verify the member image before attach,
while serving, and after export. An otherwise writable sibling must also
be read-only, and a live resize must refuse without changing the member.
Mounted property changes and ancestor rename must refuse while a descendant
is attached. After detach, disabling the property must allow a synced write
that survives Pool export and cold standalone reattach.

Use `--expect-write-through` only for the negative control. It requires the
old package to report a writable Linux device and accept and sync changed
bytes. This does not cover clustered, native, or guest block export.
