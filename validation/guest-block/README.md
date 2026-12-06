# Read-only canonical volumes over vhost-user-blk

On little-endian Linux, build `tidefsctl` with `--features block-volume`. Choose a canonical member file, the pool, member and volume IDs (32 hex digits each), and a minimum acceptable root generation. The command serves one VMM and exits on disconnect:

```sh
socket_dir=$(mktemp -d)
tidefsctl block guest-read-only "$pool_id/$volume_id" \
  --canonical-member "$member_id" --device "$member_file" \
  --minimum-generation "$floor" --socket "$socket_dir/volume.sock"
```

Run the VMM as the same user. The directory must be private, its ancestors must be trusted, and the socket name must be unused. The VMM must keep its single shared RAM mapping and backing file valid for the session. The export holds shared custody of the member and refuses a concurrent TideFS writer. It does not repair or advance the root. A member below the requested generation floor, a wrong volume, or damaged reachable data at open prevents the socket from being created. Live migration, reconnect and writable guest disks are not supported by this command.

## Reproduce the driver test

Use a disposable Linux host or VM with working ublk, io_uring, `prlimit`, an ext4 scratch directory for `TMPDIR`, and **no existing ublk exports**. QEMU needs `qemu-system-aarch64` with TCG and `vhost-user-blk-pci`. Supply an ARM64 kernel with initramfs, PL011 console, devtmpfs, sysfs, PCI and virtio-blk support, and a matching static ARM64 BusyBox. If drivers are modules, pass the matching uncompressed `.ko` files to `mkinitrd.sh` after BusyBox in dependency order. The builder needs `cpio` and `gzip`; the host probe uses `timeout` and `sha256sum`.

```sh
work=$(mktemp -d)
validation/guest-block/mkinitrd.sh "$busybox" > "$work/probe.cpio.gz"  # built-in drivers
export TIDEFS_TEST_GUEST_KERNEL="$kernel" TIDEFS_TEST_GUEST_INITRD="$work/probe.cpio.gz"
export TIDEFS_TEST_GUEST_PROBE="$PWD/validation/guest-block/probe.sh"
export TIDEFS_TEST_CUT_IMAGE="$work/fresh-member.img" TIDEFS_TEST_ISOLATED_UBLK=1
cargo test --locked -p tidefsctl --features block-volume --test canonical_block \
  acknowledged_block_write_survives_server_loss_and_torn_takeover -- --exact --ignored
cargo test --locked -p tidefsctl --features block-volume --test canonical_guest_block \
  fresh_ublk_cut_reopens_on_the_guest_driver -- --exact --ignored --nocapture
```

The producer writes and flushes through Linux ublk, loses the server, and captures an interrupted takeover. The consumer first refuses a floor above the recovered generation, then opens the capture at that generation. The booted guest has no raw disk fallback: it checks the driver for `/dev/vda`, reports the serial, geometry, queue limits and read-only flag, and hashes all bytes. It unbinds `virtio_blk`, checks that both the disk and driver binding disappear, then binds the same device and repeats the read. The host checks both observations against the ublk producer’s expected hash and serial, not against each other. The test also checks that the backend exits, removes the socket and leaves the member byte-for-byte unchanged.

The [transport proof check](../../proofs/guest-queue/check-block-transport.py) covers the abstract queue start and stop rules, representable sector capacity and aggregate transfer limits. It does not verify the VMM, ancillary FD handling, the kernel or storage hardware.

To check the probe’s verdict without booting a guest, run `python3 proofs/guest-block-driver-rebind/check.py`. It checks that a missing removal, an out-of-order marker or a wrong second digest fails. This tests the verdict, not the device.
