# Sparse extent recovery after FUSE owner loss

In disposable Linux with `/dev/fuse`, mount privileges, `findmnt`,
`fusermount3`, and Python 3, run:

```sh
python3 validation/sparse-extent-reopen/run.py "$installed_tidefsctl" "$private_scratch"
```

The runner creates a new file-backed Pool. It writes and syncs widely spaced
blocks in 24 files, takes a snapshot, overwrites one block in each file and
writes another into a hole. After syncing the files and directories it kills
only its FUSE owner, unmounts the disconnected filesystem and reopens the
Pool. It checks every live and retained byte, including holes, and verifies
live inode identity, size and sparse allocation. It repeats the live checks
and snapshot scrub after clean export and read-only reopen. It leaves logs
and the sparse member in private scratch. This tests owner-process loss, not
hardware power loss.
