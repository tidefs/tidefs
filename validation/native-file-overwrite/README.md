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

Use `--prewritten-control` to replace the OpenZFS arm with a second TideFS
arm. After seeding through FUSE, that arm writes the entire member image
to a new ext4 file, syncs it, and compares the SHA-256 of every member byte
before handing it to native VFS. This isolates ext4's first-write cost for
unwritten extents. It is not a native mount option, is not a procedure for
live pools, and pays for a full member rewrite outside the timed interval.

Use `--zero-create` to alternate ordinary TideFS, TideFS created with
`--zero`, and OpenZFS. The runner reports TideFS pool creation time,
allocated member sectors, and lower I/O during creation separately from
steady overwrites. It also checks that a second `--zero` create refuses an
existing member without changing any bytes. `--zero-failure` uses an ext4
image too small for initialization, cuts after `ENOSPC`, and verifies that
the entire partial file reads as zeros and cannot be opened as a pool after
a cold boot.

Use `--prefix-control` to compare sparse TideFS, an 8 MiB prepared prefix,
and OpenZFS. After seeding through FUSE and while the scratch member is
closed, the fixture reads the prefix and writes the identical bytes back to
that range. It syncs the member, confirms that ext4 allocated less than
16 MiB, and checks the full member hash against the pre-write hash. This
isolates the cost of first writes into sparse ext4 blocks without writing
all 64 MiB. It is not a procedure for modifying a live member.

Run once without `--drain` for the cut after the final file acknowledgement
and once with `--drain` for the same workload plus a final stable boundary.
TideFS executes `sync -f /mnt`; OpenZFS executes `zpool sync nativebench`.
Both then execute `sync -f /work` before the cut and recover on the same
media. The workload and drain clocks share one monotonic start. The
separate preparation time and lower I/O cover the prefix write and sync,
not the fixture's copying into RAM or hashing for verification. The `whole
plus preparation` estimate adds that write-and-sync time back to the batch
and drain, not pool creation or verifier work.
