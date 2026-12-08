# Sparse extent recovery after FUSE owner loss

In disposable Linux with `/dev/fuse`, mount privileges, `findmnt`,
`fusermount3`, and Python 3, run:

```sh
python3 validation/sparse-extent-reopen/run.py "$installed_tidefsctl" "$private_scratch"
```

The runner creates a new file-backed Pool. It writes and syncs widely spaced
blocks in 24 files, takes a snapshot, then exports and reopens with a 4 KiB default. It checks the
old bytes and sparse seeks before editing, overwrites one block in each file and
writes another into a hole. After syncing the files and directories it kills
only its FUSE owner, unmounts the disconnected filesystem and reopens the
Pool. It checks every live and retained byte, including holes, and verifies
live inode identity, size, and sparse allocation. The original files use 128 KiB chunks; `SEEK_DATA` and `SEEK_HOLE` distinguish the filled range from
holes that remain, before and after recovery. The checks include EOF errors
and the descriptor offset after success or failure. The runner repeats the
live checks and snapshot scrub after clean export and read-only reopen. It
then invokes `snapshot rollback --devices` after clean export. Two fresh
mounts verify the restored data. The first, read-only mount also checks
inode identity, restored hole boundaries, the retained snapshot, and that
a file created after the snapshot is gone. The runner leaves logs and the
sparse member in private scratch. This tests owner-process loss and a clean
rollback, not a cut during rollback, hardware power loss, or FIEMAP.
