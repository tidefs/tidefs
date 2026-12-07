# Two-disk pack publication power cuts

Run this on disposable x86-64 Linux. The harness kills QEMU, not the host. It
creates two fresh 64 MiB image files for each cut, formats them as independent
ext4 filesystems, and preserves both images and console logs. It accepts no
existing disk or device path. Allow at least 768 MiB for images plus build and
initrd space. The cold boot uses the same two images without reformatting.

Build `canonical_block` (`cargo test --locked -p tidefsctl --features
block-volume --test canonical_block --no-run`) and use its matching
`tidefsctl` binary. The CLI must be passed by the absolute path recorded at
compile time. Use a matching Linux kernel and `ublk_drv` module, with built-in
virtio-pci, virtio-blk, ext4, fs-verity, devtmpfs and fanotify permission
events. Build the initrd with a static BusyBox, static C compiler runtime,
`cpio`, `gzip` and (for compressed modules) `zstd`:

```sh
validation/pack-power/mkinitrd.sh "$cli" "$test_binary" "$busybox" "$module" "$work/initrd.gz"
python3 validation/pack-power/run.py "$kernel" "$work/initrd.gz" "$work"
```

The runner needs QEMU, `mkfs.ext4`, a private writable scratch directory, and
access to KVM (or pass `--accel tcg`). Leave room for one 1536 MiB guest plus
QEMU overhead. This keeps the kernel’s boot allocations from competing with
a large debug initrd. All TideFS and fanotify operations run
inside the test guest. Before publication the helper holds a permission event
on the staging or final inode; it does not change the pack or member. A third
cut waits for the real node job to complete. Run all three cuts on both the
single-frame format-4 writer and a format-5 writer preparing a two-frame pack. Each cold boot must admit the
exact pre-cut root, keep the same surviving inode, and recover the expected
live and snapshot data. Virtual power loss discards the guest and its caches;
it does not simulate failure of the physical host's drive or flush hardware.

Pass `--replayable` instead to cut a local ublk write immediately before its
first root descriptor store, then run a separate VM cut after successful
`O_DIRECT` write and sync. The first boot blocks the real daemon at the
selected descriptor offset only; it does not simulate a successful write.
The two cold boots check different expected roots, compare the live volume
and snapshot byte-for-byte, and perform another write through ublk. The
partial-persistence matrix and post-acknowledgment media corruption are
separate tests in `tidefs-local-member`, not claimed by this VM experiment.
