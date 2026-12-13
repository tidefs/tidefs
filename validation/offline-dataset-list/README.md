# Inspect exported datasets without writing members

Run the check as root in a disposable Linux guest with Python 3.11 or newer,
`strace`, mount namespaces, and `/dev/fuse`:

```sh
sudo python3 validation/offline-dataset-list/run.py /path/to/tidefsctl
```

The fixture creates a singleton and a mirror on private files. It checks
the exported dataset, filesystem, and volume lists for exact names and runs
`pool integrity-check`. After publishing the import claim, each command
must open each member exactly once, read-only, and leave the images unchanged.
An imported read-only owner provides the live mountpoint. Hiding only its
routing endpoint must make the CLI refuse rather than reopen members behind
that owner.
