# Native block handoff and durable overwrite comparison

`run.py --compare-zvol` alternates three native TideFS and three OpenZFS
zvol runs. It verifies the whole 8 MiB volume on a fresh boot after each
QEMU kill. It prints each arm's throughput and p95 write latency, plus
lower disk counters sampled around the write interval. The counters exclude
work deferred past the final `fdatasync`. This is a focused single-member
overwrite test, not a steady-state or physical-power test.

Use a disposable Linux KVM guest with a kernel that supports all three
modules: TideFS native block, ublk, and OpenZFS (including SPL). Pass
uncompressed module files built for the guest kernel. For Ubuntu's
`7.0.0-44-generic` this run used the distro's `ublk_drv`, `spl`, and `zfs`
modules and an external TideFS build against the installed headers:

```sh
release=7.0.0-44-generic
make -C "/lib/modules/$release/build" \
    M="$PWD/crates/tidefs-block-kmod" MO="$scratch/kmod" \
    CC=/usr/bin/x86_64-linux-gnu-gcc-13 RUSTC=/usr/bin/rustc-1.91 \
    RUSTC_BOOTSTRAP=1 KRUSTFLAGS="-L/usr/src/linux-lib-rust-$release/rust" modules
```

On an amd64 Ubuntu build guest, extract `zfsutils-linux`, `libzfs4linux`,
`libzpool5linux`, `libnvpair3linux`, and `libuutil3linux` packages into one
scratch directory and pass it as `--zfs-userspace`. No host pool or loaded
ZFS module is needed; the runner stages the tools and modules into the
initramfs. Supply the actual guest boot image, installed CLI, and a new
artifact directory:

```sh
python3 validation/ublk-to-native/run.py \
    "$cli" "$kernel" "$busybox" "$scratch/kmod/tidefs_block_kmod.ko" \
    "$modules/ublk_drv.ko" "$artifacts" --accel kvm --compare-zvol \
    --spl "$modules/spl.ko" --zfs "$modules/zfs.ko" \
    --zfs-userspace "$zfs_root"
```

Both arms use fresh, separate scratch images, the same guest limits, the
same 64 MiB file vdev or member size, and the same seeded pages. Each
consumer issues 48 aligned `O_DIRECT|O_DSYNC` overwrites followed by
`fdatasync`. The zvol uses `sync=standard`, a 4 KiB volblocksize, and no
compression or deduplication. No clean export occurs before the cut.

Add `--replayable` to compare the bounded replayable native writer with
OpenZFS. After a VM cut, ublk replays the original member and verifies the
whole volume. The timed requests and OpenZFS setup are unchanged.

To measure deferred work separately, add `--checkpoint-after-ack` and use
new artifacts. The zvol arm runs `zpool sync` and syncs the ext4 mount. The
append-only TideFS arm only needs the backing ext4 sync because its write
receipt already includes the root checkpoint. The replayable TideFS arm
unloads the native module, then requires read-only `pool status` to refuse
the pending intent window. Its separate timed interval includes the ublk
ownership handoff (which folds that window), graceful adapter shutdown, and
ext4 sync. This is the cost of the available handoff, not isolated seal
latency. A fresh boot checks all 2,048 sectors on both replayable comparison
arms; TideFS must reopen read-only through the native module at the digest
of the clean checkpoint without running ublk recovery. Use the cut runs
for independent VM-loss evidence.

For barrier attribution on the same large native workload, use
`--profile native-flush-trace` instead of `--compare-zvol` and omit the
ZFS flags. The scratch kernel needs tracefs, the function tracer, and the
`block_rq_issue` tracepoint. The runner separates the 48 writes and the
explicit final `fdatasync`, checks the publication and standalone call
counts, and reconciles the backing requests with diskstats. It verifies
every byte and hole; do not use traced latency as a performance result.

For a standalone lower-I/O error, use `--profile native-flush-error`
with `--dmsetup /usr/sbin/dmsetup` and `--dm-flakey` pointing to an
uncompressed module built for the guest kernel. This profile needs
built-in device mapper. It temporarily fails writes/flushes **inside the
nested guest only**, below an ext4 member whose native writes already
completed. It requires `EIO` at `fdatasync`, then verifies that native
reads and flushes stay fenced after the lower device is restored. ublk
reopens the same member and checks the acknowledged bytes and holes.
