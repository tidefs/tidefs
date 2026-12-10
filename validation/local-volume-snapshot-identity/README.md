# Local volume snapshot identity

Run `python3 -I -u validation/local-volume-snapshot-identity/run.py /path/to/installed/bin/tidefsctl`
as root in an isolated Linux guest with ublk, FUSE, and disposable ext4
scratch space (`TMPDIR`). Use a private `/run/tidefs` for live owner records.
The fixture creates a sparse file-backed Pool. It never uses an existing
block device as a Pool member.

The fixture takes three snapshots at the same name, destroying each before
the next cut. It checks each GUID and source generation through `snapshot get`.
It also renames the source, exports and reimports the Pool, then verifies that
the retained snapshot still has the same GUID and restores the synced bytes
through ublk. The three cuts must have distinct GUIDs.

To reproduce the old behavior, run with `--expect-name-reuse` against the
old package. The test then requires all three GUIDs to match. This fixture
does not qualify filesystem snapshot identity, clustered checkpoints, or
physical power-loss recovery.
