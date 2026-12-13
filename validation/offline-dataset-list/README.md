# List exported datasets without writing members

Run the check as root in a disposable Linux guest with Python 3.11 or newer,
`strace`, mount namespaces, and `/dev/fuse`:

```sh
sudo python3 validation/offline-dataset-list/run.py /path/to/tidefsctl
```

The fixture creates a singleton and a mirror on private files. It checks
the exported dataset, filesystem, and volume lists for exact names, read-only
member opens, and unchanged images. An imported read-only owner provides the
live mountpoint. Hiding only its routing endpoint must make the CLI refuse
rather than reopen members behind that owner.
