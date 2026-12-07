# Mounted recovery at two virtual-machine cuts

Run in an authorized Linux test environment with QEMU TCG, Python 3.11+,
`cpio`, `gzip`, `mkfs.ext4`, a C toolchain, and a trusted x86-64 kernel with
ext4, FUSE, virtio-blk, io_uring and support for the supplied ublk module.
Build the CLI from the same checkout with `--features block-volume` (or
`clustered-block`). Supply static BusyBox and the matching uncompressed
`ublk_drv.ko`. The command does not need host root, mount host media, or load a
module on the host. It creates a new private artifact directory and a 64 MiB
scratch image; do not point it at an existing disk or artifact directory.

```sh
python3 validation/power-cut/run.py "$CLI" "$KERNEL" "$BUSYBOX" "$UBLK_KO" "$ARTIFACTS"
```

1. In a fresh VM, write through an actual canonical FUSE mount. Sync the
   staged file, replace the destination, sync the directory and verify both
   the new name and the original open inode. Separately write two patterned
   blocks through the canonical ublk export. Check that `fsync` increments
   Linux's block flush counter. Kill QEMU after both acknowledgements, with no
   guest shutdown, unmount or detach.
2. Reuse that disk in a fresh VM. In each real CLI writer takeover, the
   injected `pwrite` wrapper persists the first 88 bytes of the actual next
   backup root descriptor. It verifies the changed prefix and preserved
   suffix and stalls without returning to TideFS. Kill QEMU again only after
   both stalls. No wrapper is present in any other phase.
3. Boot the twice-interrupted disk. Recover through fresh writable FUSE and
   ublk attachments. Check the absent staged name, the exact replacement
   bytes, both volume blocks and a previously unwritten range. Drain both
   attachments normally.
4. Copy the file member. Mount the copy, prime an open descriptor, and flip
   exactly one byte of its live data frame out of band. The second read must
   fail with `EIO` without returning a byte. A fresh mount of the copy must
   also fail with `DigestMismatch`.

Retain console logs, both post-cut raw images and the SHA-256 list. The run
on `8b0560b` in the Proxmox Linux development guest retained them under
`~/build/native7/m2-power.D4ztmT/run`. QEMU used `cache=none` at the virtual
block boundary. This covers abrupt loss of the nested machine and a
persisted torn descriptor, not power removal from the Proxmox host or a
physical drive. It does not discharge the M2 proof/circuit correspondence
requirement or run from a release package.
