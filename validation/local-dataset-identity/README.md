# Local named dataset identity

Run `python3 -I validation/local-dataset-identity/run.py /path/to/installed/tidefsctl`
on a disposable Linux guest with `/dev/fuse`, a private `/run/tidefs`, and
`TMPDIR` on a filesystem that admits TideFS file-backed members.

The fixture creates a named filesystem and volume offline and renames both
through a live FUSE owner. It checks that an open file survives refused
forced destruction and that synced contents survive rename. Destroy reports
the stored identity of each retired dataset. Recreating the original names
under the live owner and again after cold reopen must yield distinct IDs.
This does not cover snapshot or clone IDs, clustered creation, or power loss.
