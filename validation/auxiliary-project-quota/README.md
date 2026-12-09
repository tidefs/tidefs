# Kernel project limits on canonical auxiliary packs

Run only in a disposable Linux guest with ublk, loop devices, and ext4
project quotas. The test requires root with `CAP_SYS_RESOURCE`,
`unshare`, `mkfs.ext4`, `chattr`, a C compiler, and Python 3. Use a new
scratch path on admitted local backing and a pinned `tidefsctl` binary:

```sh
TIDEFS_TEST_ISOLATED_UBLK=1 unshare --mount --propagation private \
  sh validation/auxiliary-project-quota/run.sh \
  /absolute/path/to/tidefsctl /absolute/path/to/new-scratch
```

The runner creates a private ext4 loop image for two auxiliary pack
directories. The authoritative members live outside that image. Each
directory has its own project ID and hard limit. The runner checks that
the TideFS process leader still has `CAP_SYS_RESOURCE`. The worker, not
the launcher or device owner, must give up its quota override.
It unmounts the loop image on exit; the scratch files and logs remain.

The first directory's 16 KiB ceiling covers one 12 KiB pack plus the
directory block, but not a replacement while the first pack remains.
On quota refusal the worker withdraws its stale installed copy and leaves
the refused view uncached. Holding that old pack open keeps the project
charged at 16 KiB after unlink. Closing it lowers the charge to 4 KiB;
a later committed root installs at the same limit without reattaching.
The second directory can refresh its pack on the same filesystem.
Holding its retired pack open keeps the project's charge at 28 KiB
after unlink; closing that descriptor lowers it to 16 KiB. Both devices
return exact direct reads while attached and after independent read-only
reopen. The first worker reports `EDQUOT` on clean detach, not an error
from the authoritative write path.

The runner then kills a follow owner while its direct descriptor is open
and its verified pack fills the project. A fresh device must serve the
member's data with zero pack hits, leave the old pack's inode and bytes
unchanged, and report `EDQUOT` without crediting a retirement. The other
attachment stays live and refreshes on its original device. Both members
must reopen with the latest exact data. This is a process kill, not a
power cut or a filesystem remount.

This verifies an external allocation boundary on one ext4 configuration.
It does not configure or attest quotas inside TideFS, measure the effect
of a saturated shared device, or qualify physical NVMe.
