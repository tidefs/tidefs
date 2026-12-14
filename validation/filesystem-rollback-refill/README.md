# Refill a local filesystem after snapshot rollback

Run as root on an isolated Linux guest with FUSE, Python 3, util-linux and
enough scratch space for two disposable 128 MiB member images. Use an existing
scratch directory outside the checkout and a `tidefsctl` built with the local
FUSE carrier. No existing Pool or block device is used.

```sh
unshare --mount --propagation private python3 -I \
  validation/filesystem-rollback-refill/run.py "$CLI" "$SCRATCH"
```

Each arm creates a fresh Pool and snapshots a synced 128 KiB witness. It
then writes and syncs a 16 MiB file that the snapshot does not contain. The
three arms keep that file, unlink it and sync the directory, or roll back the
mounted filesystem. Each arm exports and starts a fresh owner, verifies the
witness and snapshot, checks whether the later file should exist, waits three
seconds, then writes unique 1 MiB files until `ENOSPC`. The result counts only
files whose `fsync` returned success. The witness is read again after filling.

## Baseline

One six-arm run on `9ea848117`, Linux 6.8.0-147-generic x86-64, used 128 MiB
file-backed members and the default mounted policy. All byte counts are exact.

| Placement | Action | Available after reopen | After three seconds | Synced refill |
| --- | --- | ---: | ---: | ---: |
| Single | Keep | 112,398,336 | 112,398,336 | 105,906,176 |
| Single | Unlink | 112,062,464 | 112,062,464 | 117,440,512 |
| Single | Roll back | 112,381,952 | 112,381,952 | 105,906,176 |
| Mirror | Keep | 112,377,856 | 112,381,952 | 104,857,600 |
| Mirror | Unlink | 112,242,688 | 112,091,136 | 105,906,176 |
| Mirror | Roll back | 112,353,280 | 112,353,280 | 105,906,176 |

The singleton accepted 11 MiB less refill after rollback than after unlink.
Its rollback and keep arms stopped at the same point. The mirror showed no
difference between unlink and rollback at the 1 MiB step size. These results
measure usable refill under this workload, not reclaimed record bytes or a
bound on reclamation latency. `statvfs` alone did not expose the singleton gap.

CLI SHA-256: `fdd30c70463fc624a307830028d37c3776600acf5347c537845c25e86a8cc487`.
Six-arm log SHA-256: `13aaf543bbb40e5b9ba6714c320f528bb9b1e3832d422a54c8193d37e588adf9`.
