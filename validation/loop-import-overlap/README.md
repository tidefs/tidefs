# Refuse overlapping Pool members on Linux

Run on a disposable Linux host with FUSE, `losetup`, and Python 3 as root.
Use the installed default `tidefsctl` and a private empty scratch directory:

```sh
scratch=$(mktemp -d)
python3 -I validation/loop-import-overlap/run.py /path/to/installed/tidefsctl "$scratch"
```

The fixture creates a two-member 96 MiB mirror, acknowledges a file and its
directory with `fsync`, and exports. It copies the members into two windows
of one backing file. The windows overlap by 2 MiB, but both members' labels
are valid and preserve distinct identities. Discovery must report both
labels. With no owner running, writable and read-only background
`pool import --json` must report both overlapping paths without creating a
mountpoint or import claim, or changing the backing image. A fresh read-only
background import of the adjacent pair must recover the synced file.

While the Pool is mounted on the original disjoint members, a
background `pool import --json` must refuse the overlapping paths in either
order without replacing the owner, changing its claim, or writing to the
overlapping image. Supplying the original paths must return the same owner.
Explicit `pool status` and `pool integrity-check` also refuse the overlapping
paths in either order, without reporting the owner's health, PID, or verifier
result. Both commands still work by name or with the original disjoint paths.
The recorded claim, file contents, and all three backing images stay unchanged.
Dataset, filesystem, and volume listing apply the same check before falling
back to live inventory. Overlapping explicit inputs return no inventory rows;
name-only and original disjoint inputs return the same live rows.
Explicit normal and forced `pool export` refuse the overlapping paths too,
leaving the owner, mount, claim inode and contents, and all backing bytes
unchanged. Export using the original disjoint paths stops the owner normally.
With a writable mount on the original members, `snapshot list` and `snapshot
hold` refuse both orders of the overlapping paths. The owner, claim, hold
count, and backing bytes stay unchanged. The disjoint roster can list and
place a hold; after export it returns the committed hold count.

A writable remount checks that `filesystem get` and `volume create` also
refuse overlapping paths in either order. The claim, catalog, synced file,
and overlapping input image stay unchanged. `filesystem get` works by name
or on the exact roster, and `volume create` succeeds on that roster after
both refusals.
`pool get` and `pool list-props` likewise refuse overlapping inputs in either
order and still report properties by name or with the original paths. A
writable owner refuses `pool set` on the overlapping paths without changing
the property, claim, or backing images. The same update with the original
disjoint paths succeeds.
Writable and read-only foreground imports, with the member order reversed,
must refuse the overlap without creating a runtime directory, mounting,
publishing an import claim, or changing the backing image. Adjacent windows
containing the original members must import, return the exact acknowledged
bytes, and export. A second
read-only mount checks the same bytes and member identities. Offline forced
export and both destroy variants must refuse the overlap and leave the image
unchanged. Offline Pool status, dataset listing, and integrity checking must
also refuse the overlap, release the import claim, and leave the image
unchanged. On adjacent ranges, status reports `ONLINE`, listing returns the
root dataset, and integrity passes without changing the image. With only one
adjacent member supplied, offline status reports `DEGRADED`. Forced export
must accept the adjacent pair. Destroy with
`--zero-superblock` must then zero both label copies on each adjacent member.
The fixture destroys only the adjacent copies it created.

With a `tidefsctl` built with the `block-volume` feature, append
`--block-attach` to that command. The additional check targets a missing
volume. It verifies that disjoint paths reach the owner, but overlapping
paths are refused in both orders before owner routing or standalone setup.
It does not require or qualify a successful native ublk attach.

The test uses disposable file-backed loops with independently checked kernel
geometry. It does not simulate physical power loss or stacked block devices.
