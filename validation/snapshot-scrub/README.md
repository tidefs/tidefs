# Retained local filesystem snapshot scrub

In disposable Linux with `/dev/fuse`, mount/unmount permissions, `findmnt`,
`fusermount3`, and Python 3, run:

```sh
python3 validation/snapshot-scrub/run.py "$installed_tidefsctl" "$private_scratch"
```

Add `--offline` to also run `snapshot scrub --devices` on the exported member
before and after the corruption. It requires the same authenticated transaction
as the live report for healthy snapshots, refuses the damaged and missing
snapshots, and verifies that the image and exported labels stay unchanged.

The runner creates a new sparse file member; it accepts no existing device or
Pool. It checks read-only root and named-filesystem snapshots, including two
mounted filesystems with the same snapshot name. After clean export it flips
one byte in an old-only payload and remounts read-only. The live file, live
scrub and the other filesystem's snapshot must still pass; the damaged
snapshot must fail in JSON and text, without writing the member. Named and
inventory `pool status` must still report the live identity and physical
capacity, while marking the failed filesystem capacity measurement unavailable.
The runner
leaves the sparse member and logs in the scratch directory.

## Independent signed live and exported scrub

The [disconnected install of `tidefs/tidefs@963aab361`](../offline-transfer/README.md#offline-verified-963aab361)
ran with `--offline` through real FUSE mounts on stock Linux
`6.8.0-147-generic`. Live and exported scrub agreed on the exact retained
transaction for each healthy snapshot. After a byte changed in the old
root snapshot's payload, scrub refused that snapshot. The current file,
Pool scrub, and the child filesystem's same-name snapshot still passed.
The scrub did not change member bytes. Exported scans still reported
`EXPORTED`, and live status retained physical member identity and capacity.

Rocq and `rocqchk` checked `RetainedSnapshotScrub`: exported success
requires an exact authenticated transaction, a damaged retained root
cannot fall back to the live root, and scrub does not change published
state. This is a singleton corruption test, not repair or device rebuild.
Carrier log SHA-256: `8ad05c5139cae628c9afc65979603d348d031ad5878c2a64a97412adef450141`. Combined model
and run log SHA-256: `181b6af00808f475928d7983b408270eae501e8160e5131cbc3d3a21e1331b39`.
