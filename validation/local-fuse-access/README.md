# Local FUSE read-only property changes

Run this fixture as root in a disposable Linux VM with FUSE, `fusermount3`,
`findmnt`, and writable scratch on a filesystem that supports loop devices.
Use `TMPDIR` to select the scratch directory. The fixture creates sparse
members and private pool names. Run it in a separate mount namespace with
its own `/run/tidefs` to avoid touching other live owners.

```sh
python3 -I validation/local-fuse-access/run.py /path/to/installed/bin/tidefsctl
```

A primary FUSE mount owns the Pool. The fixture attaches a child filesystem
through ordinary `filesystem mount`, keeps a writable file description open,
and attempts to set the child's `access.readonly` both locally and through
its unmounted parent. Both changes must fail without changing the property
or interrupting writes under the original policy. A path that merely shares
the parent's spelling prefix is unaffected by this guard.

After detaching the child, the change succeeds. A fresh mount and a cold
Pool reopen preserve the synced file but refuse a writable open with
`EROFS`. Setting or clearing the property while the child is mounted
read-only must also fail. Clearing it after detach restores write access.
Use `--expect-stale-mode` only for the negative control: the affected
package accepted the change and still let the open writer sync new bytes.
This fixture does not test native, guest, or clustered carriers.
