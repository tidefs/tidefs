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
