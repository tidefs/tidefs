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

## Sparse seeks before writeback reaches the daemon

Run in the same disposable Linux environment, with ext4 scratch and a
fresh private tmpfs at `/run`:

```sh
python3 validation/sparse-extent-reopen/dirty_seek.py "$installed_tidefsctl" "$private_scratch"
```

A second, read-only descriptor must read the new bytes and find them with
`SEEK_DATA`, including after unlink while both descriptors remain open.
The fixture also checks the next hole, the file offset after successful
and refused seeks, `ENXIO` at EOF, and a disjoint hole. It writes with
`pwrite` on all profiles and also uses shared `mmap` on ext4 and FUSE
writeback. Allocation granularity need not match ext4.

On Linux `6.8.0-147-generic` at `156074f7bb`, ext4 and Strict FUSE found
the data immediately. FUSE writeback returned `ENXIO` for `SEEK_DATA` and
the queried offset for `SEEK_HOLE` while the reader could already see the
new bytes. Writer `fsync` made both seeks agree. To reproduce the gap, add
`--expect-kernel-only`. Background writeback can make individual attempts
agree before `fsync`; this diagnostic requires a stale observation both
before and after unlink in at least one of three attempts for each write
method. Without the flag, the fixture requires immediate agreement.

Linux 6.8 [`fuse_file_llseek` and `fuse_lseek`][fuse-seek] forward the file
handle, offset, and seek mode without a prior page writeback. TideFS
consults the manifest and writes its engine has received; that view does
not include pages still dirty only in the kernel. A complete fix needs
kernel participation to account for those pages or order their delivery
before the seek. Do not solve this by treating all files as dense or by
turning off writeback. Until then, applications that require a sparse map
of their latest edits should sync the writer and exclude concurrent writes
while collecting it. This does not claim that seeks alone make data durable.

[fuse-seek]: https://github.com/torvalds/linux/blob/v6.8/fs/fuse/file.c#L2506-L2570
