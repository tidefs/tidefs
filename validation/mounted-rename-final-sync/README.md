# Mounted rename after a final member sync error

Run this test in a disposable Linux FUSE guest with an installed `tidefsctl`
that retains x86-64 ELF symbols. The test needs root, `/dev/fuse`, loop
devices, Python 3, a C compiler, GNU `nm`, `objdump` and `readelf`, and at
least 2 GiB of private scratch space. It refuses to run if it cannot identify
the final call to `Pool::sync_all` after the rename commit.
Use a separate mount namespace. Do not run it alongside another loop test.

```sh
sudo unshare --mount --propagation private \
  python3 validation/mounted-rename-final-sync/run.py \
  /absolute/path/to/tidefsctl /absolute/path/to/private-scratch
```

The fault arm injects one `EIO` into a member sync under the final Pool barrier
of an actual Linux rename. It does not fault the preceding commit. The rename
must return `EIO`, and the same owner must refuse directory `fsync` and another
rename. After killing the owner, a fresh read-only mount must recover the
selected first rename without the second one, with exact inode numbers and
file contents.

A separate mount checks that an acknowledged rename survives owner loss with no
later sync. Pass `--unfenced-reference` on an older build to confirm that the
same single fault allowed both retry operations and the second rename to survive
reopen. This tests sync-error handling and owner loss, not physical power loss.
