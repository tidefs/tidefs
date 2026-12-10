# Local volume clone identity

Run this test as root in an isolated Linux test guest with working FUSE and
ublk. Point `TMPDIR` at disposable storage and pass an installed `tidefsctl`:

```sh
python3 validation/local-volume-clone-identity/run.py /path/to/tidefsctl
```

The test uses a newly created file-backed Pool. It writes and syncs a source
block through ublk, takes a snapshot, then writes a different block to its
clone. It destroys and recreates the clone under the same name twice, once
after clean export and reopen. It reads through ublk to check that each new
clone sees the original snapshot, not the previous clone's write, and that
the source stays unchanged. `volume destroy --json` reports the identities
of the three removed clones; they must differ. Use `--expect-name-reuse`
only to reproduce the bug on a baseline install.

This test does not simulate loss of physical power or cover clustered clones.
