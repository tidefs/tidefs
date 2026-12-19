# Mixed `syncfs` on raw and file-backed scratch members

Run this fixture on a dedicated Linux QA host with KVM. The runner gives
a networkless nested guest one freshly allocated 2 GiB virtio image. It
never imports, mounts or formats an outer-host device. Its only ext4
format targets an exclusively created regular image. Pass a new scratch
directory for each invocation.

Build `tidefs-arena-host`, `tidefs-arena-seed` and `tidefs-arena-mount`
from this branch with `--features tidefs-posix-filesystem-adapter-daemon/arena-qa-raw`.
Also build the mount with default features and place it in `BINARIES`
as `default-arena-mount`. The raw feature admits only the fixture's
`/dev/vda1` with the exact geometry and guest boot marker. The seeder
still creates only a new regular file, which guest init copies to the
scratch partition. The ordinary and default mount paths are unchanged
apart from the refusal wording.

Use Linux 7.3.8, the matching OpenZFS 2.4.5 module closure and userland,
a static BusyBox, Python 3, QEMU, `cpio`, `gzip`, `readelf`, `modinfo`, any
needed module decompressor, `/usr/sbin/mkfs.ext4`, and a C toolchain
that supports static workloads and the shared cut interposer. Run the
one-turn check and the raw recovery checks before the matrix:

```sh
sudo python3 run.py BINARIES bzImage BUSYBOX ZFS_USER ZFS_MODULES NEW_SMOKE --mode smoke
sudo python3 run.py BINARIES bzImage BUSYBOX ZFS_USER ZFS_MODULES NEW_CUTS --mode cuts
sudo python3 run.py BINARIES bzImage BUSYBOX ZFS_USER ZFS_MODULES NEW_MATRIX --mode matrix
```

Each timed turn calls `mkdirat`, sends two ordinary 128 KiB overwrites at
aligned offset zero on held descriptors, and calls `syncfs`. The timed
window includes final settlement. For OpenZFS that includes `zpool sync`
and export. For the arena it includes FUSE teardown and any backing
unmount. Smoke verifies the arena selection before teardown. A fresh
guest checks all names, the two complete live bodies, and retained seed
bytes after each timed run. OpenZFS also performs a scrub.

Both arena arms use the same binary and the same two barriers. They
have identical 8-grain member bytes. The raw partition is exactly
those member bytes; ext4 and OpenZFS use the larger partition. The
outer images, virtual device, kernel and guest resources match. This
isolates the member carrier for the arena; it does not match OpenZFS's
usable occupancy. `raw-results.jsonl` holds the nine matrix rows.
The inherited `results.jsonl` holds the earlier eager comparison.

`cuts.jsonl` records the raw process cuts. The fixture parks the owner
after the witness flush or the first normal copy, observes the three
selector generations, and kills the owner while `syncfs` is blocked.
It preserves that observed image before booting a fresh guest. This is
not a test of what the just-issued normal copy would survive after losing
power. Separate boots reject the default build on the valid block image
and reject a damaged selected root without modifying the image.
