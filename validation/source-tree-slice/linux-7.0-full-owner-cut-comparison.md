# Full Linux 7.0 source archive after an owner and guest cut

The default local TideFS FUSE mount from `tidefs/tidefs@b119c3df` and
OpenZFS 2.2.2 (`2.2.2-0ubuntu9.5`) both recovered the full archive after
all file and directory `fsync` calls returned. TideFS took 702.51 s through
that boundary, compared with 23.76 s for OpenZFS. TideFS passed the
correctness check and missed both the 600 s workload limit and OpenZFS parity.
These are single-arm observations, not medians or estimates of a regression.

| Phase | TideFS (s) | OpenZFS (s) |
| --- | ---: | ---: |
| Extract | 592.64 | 19.26 |
| Explicit file sync | 106.26 | 4.21 |
| Explicit directory sync | 3.61 | 0.28 |
| Extract through final sync | 702.51 | 23.76 |
| Fresh writable import to readiness | 73.69 | 3.43 |
| First list / `lstat` / read | 31.09 / 25.06 / 123.76 | 19.47 / 7.36 / 89.56 |
| Second list / `lstat` / read | 23.86 / 20.63 / 114.18 | 12.48 / 3.11 / 85.64 |

Both arms used the same archive, GNU tar 1.35, Linux `6.8.0-147-generic`,
and a fresh 12 GiB raw backing image with the same partition layout. The
QEMU guests used two vCPUs, 2 GiB of RAM, `cache=none`, and `aio=threads`.
TideFS used the default buffered FUSE profile with atime updates disabled.
OpenZFS used `sync=standard` with compression and atime updates disabled.
Neither arm added a pre-close sync to tar. Matching the application sync
boundary does not match the two filesystems' ordinary-close error semantics.

The checker synced all 92,939 regular files and 6,109 directories, including
the root. After the last directory sync, it killed the TideFS owner using its
PID file descriptor, observed exit 137, and killed the write guest without
exporting the pool. It also killed the OpenZFS write guest after the final
sync. A separate writable import ran each readback twice and exported cleanly.
Each pass matched all 99,132 paths, types, modes, sizes, 85 symlink targets,
and 1,568,394,719 file bytes. A separate check found no archive modification
time mismatches before the cut or on either pass. The first read followed
listing and metadata checks; there was no intervening cache purge. The cut
tests process and guest loss, not physical power loss.

| Input or result | SHA-256 |
| --- | --- |
| Full Linux 7.0 archive | `71767481d9ccac15ba209c5f082e2d4b1c144f99019acd2a5569f2599b86b349` |
| Archive metadata and byte oracle | `332a942df83ad3d06fb28b005112f57a89e06e495520374c9fd8237add6bd1f8` |
| Exact byte readback digest, both backends and passes | `3d987b282b9356d41b8540a935a1f813d86f8ae2ea0b6a9766f0460bf8bd4523` |
| Installed TideFS CLI | `1ce2f1a185d4bf24e2d2fba846d02d44b68d9b9c6b8837b90cdcbf888d4edc4a` |
| TideFS full run log | `89baab294912d6c2be235110a79df22f1c5b5273dd232bf6cdd65dde24241b14` |
| OpenZFS full run log | `f7e2b12a11f5e9cf2206cfb6dbc9c83f49dfc7080c80de9f9565b312930c9085` |
