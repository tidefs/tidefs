# tidefs-posix-filesystem-adapter-daemon

Library carrier connecting Linux FUSE requests to the TideFS VFS engine and
Pool-backed local filesystem. Operators reach it through `tidefsctl pool
mount`; this package's binary is not a second mount entrypoint.

The local Linux session parks replies in
[`foreground.rs`](src/fuse_vfs_adapter/foreground.rs). The imported
Pool, not the individual session, owns the host I/O registration. See
[request and publication ownership](../../docs/design/foreground-storage-redesign.md#what-crosses-the-process-boundary)
for the boundary between the shared workers and `tidefsd`.

## Authority

Use this README for orientation only. Current behavior and status live in:

- source handlers under `src/` and mounted/runtime tests under `tests/`;
- FUSE boundary policy in `docs/FUSE_ADAPTER_CONTRACT_ASSUMPTIONS.md`;
- workflow and artifact authority in `docs/GITHUB_CI.md`;
- ongoing work in the [product backlog](../../docs/PRODUCT_BACKLOG.md).

Do not use this app README as an operation matrix, xfstests scorecard, errno
table, writeback/cache capability manual, or runtime proof.

## Developer Entry Points

For a two-step lifecycle, use `tidefsctl pool create --no-mount` followed by
`tidefsctl pool import <pool> --devices <member>...`. The package binary retains only focused development
diagnostics; it does not create, import, or mount a filesystem.

Current entry-point commands live in `docs/GETTING_STARTED.md`; CI lane and
artifact authority lives in `docs/GITHUB_CI.md`; xfstests dispatch and artifact
details live in `docs/XFSTESTS_DISPATCH_CONTRACT.md`. Local scoreboard behavior
remains source-owned by the adapter and validation crates. Validation scope and
required GitHub Actions lanes belong in the issue or pull request that changes
the adapter behavior.

## File space operations

`fallocate` needs a writable descriptor. To punch a hole without changing the
file size, use `PUNCH_HOLE | KEEP_SIZE`. Adding `COLLAPSE_RANGE` does not
select one operation over the other: TideFS rejects the combination with
`EOPNOTSUPP` and leaves the file unchanged. The local engine accepts collapse
and insert as separate operations; the Linux FUSE adapter does not expose them.
See the [mode admission model](../../proofs/mount-admission/FallocateAdmission.v)
and the [descriptor and file-state tests](tests/fallocate_punch_hole_integration.rs).

On a regular file, a negative offset or nonpositive length returns `EINVAL`,
including for a read-only descriptor. For an otherwise admissible request,
an exclusive end beyond `i64::MAX` returns `EFBIG`. These errors leave the
file unchanged. The [range model](../../proofs/mount-admission/FallocateRange.v)
checks the signed ABI limit, not the filesystem’s maximum file size.

## Range copies

`copy_file_range` returns `EBADF` if the destination descriptor has `O_APPEND`,
including for a zero-length copy or an explicit destination offset at EOF. The
restriction applies to the destination, not to a readable source. Opening
another writable descriptor for the same inode does not change the first
descriptor's mode. If writeback cannot identify the destination handle and
an append writer is open, it rejects the copy rather than choosing a different
writer. See the [destination admission model](../../proofs/mount-admission/CopyDestination.v).

Two descriptors can refer to the same inode through different hard links. For
`copy_file_range`, the engine limits the copy to bytes before the original
source EOF, then rejects intersecting ranges with `EINVAL`. Adjacent ranges
are valid. For example, copying eight bytes from offset 12 to offset 16 in a
16-byte file appends four bytes; the newly appended bytes are not a source for
the rest of the request. See the [interval model](../../proofs/mount-admission/CopyInterval.v)
and [hard-link tests](tests/copy_file_range_smoke.rs).

If a later read or write fails, a range copy returns the number of bytes the
destination already accepted. Bytes read into an unwritten batch do not count.
If the first write cannot fit, the copy returns `ENOSPC` and neither file
position advances. The [progress model](../../proofs/mount-admission/CopyProgress.v)
checks the count; the [mounted copy tests](tests/copy_file_range_smoke.rs)
check the bytes and both descriptor positions. A positive count is not a
crash-durability guarantee.

## Directory-only opens

On a writable mount, opening a regular file with `O_DIRECTORY` returns
`ENOTDIR`, even with `O_TRUNC`. The file keeps its contents and no handle is
allocated. Directory streams use `OPENDIR`; `O_DIRECT` alone doesn't require
a directory.

Linux can reject the pathname before sending a FUSE request. The [mounted
open tests](tests/open_release_smoke.rs) check the syscall result; the direct
engine test checks the inode and handle table. The [target admission
model](../../proofs/mount-admission/FileOpenTarget.v) distinguishes a
rejected open from a successful truncation.

## Clean unmount in tests

The [shared mount fixture](tests/fuse_mount_harness/mod.rs) joins the FUSE
worker before removing or reopening its backing store. A fixed delay after
unmount cannot establish that the worker has finished its final write.
The [unmount model](../../proofs/mount-admission/UnmountOrder.v) checks this
ordering and shows why a remount read must not reuse the previous page cache.

The [mounted sync tests](tests/fuse_sync_smoke.rs) check dirty-page ownership
before unmount: close retains the dirty page, and successful `fsync` on a
reopened descriptor for the same inode retires it. See the [close and fsync
model](../../proofs/mount-admission/CloseBarrier.v). A read after a clean
remount alone cannot distinguish the earlier `fsync` from the final shutdown
sync, and does not establish crash durability.
