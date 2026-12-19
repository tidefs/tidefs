# Back up a local filesystem snapshot to an independent archive

This procedure copies the file tree of one retained snapshot to a new local
Pool on Linux. It does not import a TideFS stream or clone a Pool. It does not
copy Pool properties, dataset settings, volume data, other snapshots, holds,
bookmarks, or encryption keys. Save those separately if needed.

## Save the archive

1. Sync the source filesystem, take a snapshot, and export the source Pool.
   Supply the complete source member roster and the same root authentication
   key used to mount that filesystem.
2. In one terminal, mount the retained snapshot at an empty mount directory:

   ```sh
   tidefsctl snapshot export SOURCE@SAVED /mnt/source-snapshot --devices SOURCE_MEMBER
   ```

   For a named filesystem, use `SOURCE/FILESYSTEM@SAVED` instead. Keep this
   command running while creating the archive.
3. In a second terminal, create a **new directory on independent backup
   storage**. Use GNU tar with ACL and extended-attribute support. Archive
   the mounted contents, not the directory containing the mount. Run these
   commands in the new backup directory and keep the archive and checksum
   only if all commands succeed:

   ```sh
   tar --format=pax --sparse --acls --xattrs --xattrs-include='user.*' \
     -cf backup.tar -C /mnt/source-snapshot . &&
     sha256sum backup.tar > backup.tar.sha256 &&
     sync -f backup.tar
   ```

   Keep the archive and checksum together. The checksum detects accidental
   changes when the checksum itself is trusted; it does not authenticate an
   archive from an untrusted source. Protect the backup storage as you would
   the original data.
4. Run `umount /mnt/source-snapshot` and wait for `snapshot export` to exit.
   This releases the source Pool claim. Keep the original Pool until you have
   verified the backup by restoring it.

## Restore into an empty filesystem

1. Verify the archive before changing the destination. Run from the backup
   directory and stop if verification fails:

   ```sh
   sha256sum -c backup.tar.sha256
   ```

2. Create and mount an empty destination Pool using **different** members.
   Supply the destination's own root authentication key. Extract only a
   trusted archive, while the destination is mounted and empty:

   ```sh
   tar --same-permissions --acls --xattrs --xattrs-include='user.*' \
     -xf backup.tar -C /mnt/destination &&
     sync -f /mnt/destination
   ```

   Run with enough privilege to restore the saved ACLs, and keep numeric
   user and group identities consistent between source and destination.
   Extraction is not atomic. If it fails, do not treat the partial tree as
   restored. Retry into an empty filesystem.
3. Export the destination, reopen it read-only, and check expected file
   contents and metadata against the backup. If access depends on an ACL,
   check the affected users' access rather than relying on mode bits alone.
   After exporting the destination
   again, `tidefsctl pool integrity-check DESTINATION --devices DEST_MEMBER`
   checks its selected root filesystem, not the archive or the entire Pool.

## Reproduce the Linux check

Use a disposable Linux host with `/dev/fuse`, root, Python 3.11 or newer,
GNU tar with ACL and extended-attribute support, GNU coreutils, and `setpriv`
from util-linux. Run with a private mount namespace and
an empty private `/run`. Pass a fresh scratch path and an absolute path to the
`tidefsctl` being tested. The check creates two disposable file-backed Pools
and removes **only the source member it creates** after saving the archive.
It uses synthetic root keys and never runs on supplied member paths.

```sh
unshare --mount --propagation private sh -ec '
  mount -t tmpfs -o size=32m tmpfs /run
  mkdir -p /run/tidefs
  exec python3 "$1" "$2" "$3"
' sh "$PWD/validation/snapshot-archive-restore/run.py" /path/to/tidefsctl /path/to/new-scratch
```

## Verified on Linux FUSE

The original file-tree check passed twice with the default development
`tidefsctl` built offline
from `a2f1987256429a081cae747b4fb9936a7dec661b`, on Linux `6.8.0-147-generic`
with GNU tar 1.35. Each run used a new file-backed singleton source and a
new file-backed singleton destination. The archive was 160 KiB for the test
file tree, which included an 8 MiB sparse file. The source member stayed
unchanged during backup. The fixture removed it before creating the
destination, whose Pool UUID and root key differed from the source's.

The destination reopened read-only after a clean unmount and owner exit. It
returned the saved file bytes and permission bits, an empty file and
directory, the relative symlink, the same hard-link relationship, and the
sparse hole. The changes made to the live source after the snapshot did not
appear. Offline integrity passed without changing the destination member.
A wrong source key refused before creating the projection, and a damaged
copy of the archive failed the original checksum. The archive and the
source member in this disposable fixture shared one host disk; this checks
independence from source Pool media, not survival of host disk failure.

### ACLs and user extended attributes

On development revision `3a1310b641bb7a6563e9a4d0b3ed2ffc1b13dea8` with the
same Linux release and GNU tar version, the retained projection kept a
file access ACL, a directory default ACL, and binary `user.*` values after
those attributes were removed from the live source. With the flags above,
the restored Pool returned the exact ACL and attribute values after
read-only reopen. The named user could read the saved file; an unrelated
user could not. A new child inherited the default ACL and enforced the
same distinction.

The `--plain` control omits the archive metadata flags. It recovered the
same contents and mode bits, but lost the ACLs and attributes. Neither user
could read the restored file, and both could read a newly created child.
Archive and extraction need the metadata flags; mode bits alone did not
show either access change.

The checks cover the root filesystem and a clean reopen. They do not
establish numeric ownership or timestamp fidelity, privileged xattrs,
power-loss recovery, or readiness of a signed release.

## Offline single-file extraction after a killed process

Run as root on isolated Linux with FUSE, a dynamically linked `tidefsctl`,
Python 3, a C compiler, and an ext4 scratch directory outside the checkout.
The script creates and removes its own file-backed Pool. It does not open
any existing Pool or kill an existing owner.

```sh
probe=$PWD/validation/snapshot-archive-restore
cc -std=c17 -O2 -Wall -Wextra -Werror -fPIC -shared \
  -o "$SCRATCH/extract-cut.so" "$probe/extract-cut.c" -ldl
unshare --mount --propagation private sh -ec '
  mount -t tmpfs -o size=32m tmpfs /run
  mkdir /run/tidefs
  exec python3 -B "$1" "$2" "$3" "$3/extract-cut.so"
' sh "$probe/extract_cut.py" "$CLI" "$SCRATCH"
```

The helper stops only the offline extractor, just after its first write of
retained data. The runner verifies the stop and kills the extractor before
it can publish. Use `--stock` on the Python command to verify the older
behavior: the final name is absent, but a hidden directory holds partial
data. With unnamed staging, neither entry remains. The import claim is
independent of the output. A diagnostic retry must refuse until explicit
`pool export --devices` clears the dead process's claim. The runner checks
an existing file and one created during staging, then verifies a new output
with exact bytes, sparse allocation, and unchanged source-member bytes.

Destinations that do not support unnamed staging keep the named fallback
and may retain its private stage after a kill. The test does not cover
interrupted directory sync, power loss, live export, or snapshot send.
