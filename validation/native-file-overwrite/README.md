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

### Attribute latency in a diagnostic module

Build the regular native module and CLI from the same unmodified source.
To build a second module for profiling, run `python3 profile-module.py
<source-root>` (using the script in this directory) and apply its output
with `patch -p1` to a separate copy of the exact source. The script refuses
unmatched instrumentation sites. Do not install the profiling module as a
product module.

Pass `--prefix-control --profile-vfs <profiled-module>` in addition to the
regular module path. The runner interleaves three unmodified controls with
instrumented sparse and prefix arms. Each cold recovery uses the regular
initramfs rather than the profiling image. In each profiled run the guest
collects worker timings in tracefs, and dumps the trace to the console
only after the timed writes and file sync calls. Run `python3 phases.py
<artifacts>` to validate all write rows and aggregate the timed portion.

The three lower `vfs_fsync` intervals are data, backup descriptor, and
primary descriptor, in that order. They are wall times, not exclusive
physical disk service. Worker CPU overlaps measured intervals and must
not be added to them. The other-worker residual includes graph checks
and any time not assigned to a lower call. The outside-worker residual
includes the application, VFS, and the separate file `fsync`; queue and
wake times are broken out. Use the unmodified controls and the previous
`--drain` comparison for throughput conclusions, not the trace alone.

To separate graph inspection from the rest of the worker, generate the
patch with `graph-module.py` instead of `profile-module.py`. The graph
patch includes the worker probes; do not apply both patches. After the
same comparison, run `python3 phases.py --graph <artifacts>`. The graph
report separates the predecessor check, predicted inspection before
publication, and fresh inspection after publication. `memo` includes the
nested `digest` span on misses; subtract `digest` before estimating memo
lookup and copying costs. `outside` counts reads and digest calls outside
the three inspections. These are diagnostic wall times, not additive CPU
or physical I/O measurements.

## Ordinary named Pool path

Add `--ordinary` to run a separate comparison on the current ordinary
Pool format. Both arms use the same 256 MiB range starting 1 MiB into a fresh
raw image. OpenZFS opens a pre-created partition; TideFS sees the range as
a whole virtual device because native custody refuses partition aliases.
Each arm seeds and exports one 4 KiB file before the measured boot (TideFS
via FUSE). The measuring guest reopens the existing filesystem, then runs 96
512-byte `O_DSYNC` overwrites and `fdatasync` calls without remounting. The
batch includes native range-log rollovers; two of the eight file sectors
are never overwritten. The host kills QEMU after the final acknowledgment.
Cold native VFS and FUSE both check the recovered TideFS file; the OpenZFS
arm uses cold OpenZFS import and verifies the same bytes and length.

This mode also requires `sfdisk` on the host. It compares synchronous call
latency and throughput, not the cost
of final export or long-run storage maintenance. It does not replace
xfstests, the canonical comparison, or a physical power-cut test.
