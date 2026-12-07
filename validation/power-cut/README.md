# M2 durable operation and correspondence checks

From a clean checkout in an authorized Linux test environment, run:

```sh
VERUS="$VERUS" validation/power-cut/check-m2.sh "$KOIKA_COQ_DIR" \
  "$KERNEL" "$BUSYBOX" "$UBLK_KO" "$ARTIFACTS"
```

Use the kernel and module described below. Place the new artifact directory
outside the checkout. Install the pinned tools in the [frame checker](../../gateware/frame/README.md#recheck)
and [rotation proof](../../openspec/changes/design-verified-tidefs/pool-recovery.md),
including both Rust toolchains and cached Cargo dependencies for the offline
build. Use a fresh checkout for the run and do not edit it while checks run.
The runner builds `tidefsctl`, runs the four VM boots, checks the production
rotation guard and receipt emitter, and runs the frame circuit correspondence
suite. Read `result` for the process exit code and `run.log` for details. The
run records the Git revision, tool versions, and input and media digests.

This is the VM and first correspondence run, not physical power-cut or FPGA
acceptance. The receipt proof assumes the stated fence and operation binding.
It does not qualify a physical drive or verify the full filesystem, cluster or
board integration.

## Run just the mounted recovery test

Run in an authorized Linux test environment with QEMU TCG, Python 3.11+,
`cpio`, `gzip`, `readelf`, `mkfs.ext4`, a C toolchain, and a trusted x86-64 kernel with
ext4, FUSE, virtio-blk, io_uring and support for the supplied ublk module.
Set `CLI` to the installed `tidefsUblkRuntime` binary for a package check,
or build it from the same checkout with `--features block-volume` for a
development check. The runner stages the executable, its recorded ELF
interpreter and libraries without patching the binary. Supply static
BusyBox and the matching uncompressed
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
physical drive. The recovery test alone does not check proof/circuit correspondence, install
the supplied executable, or qualify a complete release.
