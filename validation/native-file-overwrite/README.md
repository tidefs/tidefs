# Durable overwrite comparison: native TideFS and OpenZFS

In a disposable Linux KVM host, supply a kernel, a TideFS VFS module and
OpenZFS `spl.ko` and `zfs.ko` for **that kernel**, static BusyBox, installed
`tidefsctl`, and the extracted distribution OpenZFS tools and libraries
(`sbin/zfs`, `sbin/zpool`, `lib/x86_64-linux-gnu`). The host also needs
Python 3, QEMU, `mkfs.ext4`, `cpio`, `gzip`, and a C compiler with static libc.

```sh
python3 validation/native-file-overwrite/run.py \
    "$cli" "$kernel" "$busybox" "$vfs" "$spl" "$zfs" "$zfs_userspace" "$new_scratch"
```

Each trial starts with a fresh 128 MiB ext4 scratch disk and a 64 MiB
regular-file member or file vdev. A single thread rotates among twelve
4,032-byte files for 96 `pwrite` and `fsync` pairs, after one untimed warm
pass. Both arms run in identical guests, alternating three times each.
OpenZFS uses standard sync, 4 KiB records and ashift, no compression or
dedup, and no atime updates. The host kills each VM after the last `fsync`
and starts a clean kernel with the same disk. The verifier checks all file
bytes and lengths via FUSE or OpenZFS. A missing acknowledgment, kernel
warning, or failed or absent readback rejects the sample.

The fixture reports batch throughput, syscall-pair p95, and lower virtio disk
counters. The latter exclude setup and may not include deferred OpenZFS
checkpoint work. This small, single-thread comparison isolates the admitted
native overwrite path. It does not cover larger files, sustained reclaim,
xfstests, mismatched kernel builds, or physical-loss recovery.
