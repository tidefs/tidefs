# Mounted volume preparation

Use a disposable Linux 7.0 or newer guest with FUSE, `ublk_drv`, and no
other ublk devices. Build `tidefsctl` with `--features block-volume`.
Run the fixture as root in a private mount namespace:

```sh
sudo unshare --mount --propagation private \
  python3 validation/mounted-volume-preparation/run.py /path/to/tidefsctl /var/tmp plain
```

The fixture creates one loop member, mounts its filesystem, and attaches a
named volume through that same owner. It stages a direct block write, then
issues block and file `fsync`. After clean export and reopen it checks the
file and volume bytes, including an untouched block and holes on the volume.

For the concurrency check, first run `instrument.py` against a disposable
source copy before building. It inserts a one-shot gate immediately before
the volume payload hash. Use `serial` on the baseline and `overlap` on the
candidate. The candidate must complete the unrelated FUSE `fsync` while the
hash is held, without returning from the block `fsync`. The baseline waits
for release. Run `plain` again with a build without instrumentation.

This checks one small dirty leaf and an ordinary block `fsync`. It does not
qualify larger maps, standalone or clustered exports, or physical power loss.
