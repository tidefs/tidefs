# Mounted virtiofs regressions

Run this opt-in test to check a mounted TideFS read through an ARM64 Linux guest. The test creates a disposable TideFS member in a private directory, serves it through a separate [`tidefs-virtiofs-worker` process](../../proofs/virtiofs-worker-handoff/README.md), and starts QEMU with no network or disk. The guest mounts `tidefs-ro` read-only and checks that opening `/mnt/absent` fails with `ENOENT`. On the same mount, it reads the six bytes in `/mnt/other`, then uses BusyBox `cat` to copy `/mnt/records` to the initramfs. It compares all 4,032 bytes against an independently generated binary file. A guest helper then seeks to an embedded NUL, reads it back, finds the hole at EOF, and checks for `ENXIO` when either seek starts at or beyond EOF. On `/mnt/other`, it reads one byte, calls `fsync` and `fdatasync` on the same descriptor, and checks that the next read returns the remaining five bytes. Before unmounting, the guest calls `listxattr` on `/mnt` and `/mnt/other`. It expects a size of zero and no change to the supplied name buffer. It then checks that `getxattr` returns `ENODATA` for `user.absent` on both paths, without writing a value.

QEMU 8.2.2 requests `GET_FEATURES` again after enabling the second queue.
The active worker returns the same device feature bits it offered during setup;
the query does not change either queue or permit feature renegotiation.

## Run on a Linux host

Use a trusted ARM64 kernel with initramfs, PL011 console, procfs, sysfs, devtmpfs, PCI and virtiofs support. Supply a matching ARM64 static BusyBox with `sh`, `mount`, `umount`, `insmod`, `awk`, `dd`, `cat`, `cmp` and `poweroff`. If the kernel uses modules, supply uncompressed `.ko` files for the PCI host, virtio PCI, FUSE, virtiofs and their dependencies in load order. The initramfs builder needs Python 3 with gzip support and a C compiler with static libc for ARM64 Linux. It uses `aarch64-linux-gnu-gcc` by default. To use another compiler, set `GUEST_CC` to its executable or to a wrapper script. On native ARM64 Linux with static libc installed, `GUEST_CC=cc` works.

To reproduce the compressed image, use the same BusyBox, helper binaries,
module bytes and module order, and the same Python/zlib compressor. The builder
assigns archive paths, modes, inode numbers and timestamps rather than copying
them from the temporary directory. It does not make different compilers produce
identical helper binaries. To check the packaging without booting a guest, run
`python3 validation/guest-virtiofs/test-initrd.py`. The [Rocq checker](../../proofs/virtiofs-probe-initrd/check.py)
checks the archive model and compares its manifest and header layout with the
writer; it does not verify the compressor or Linux's initramfs loader.

The host needs the Rust workspace toolchain, Linux memfd and eventfd support, procfs and `qemu-system-aarch64` with the `vhost-user-fs-pci` device. TCG does not require KVM. Use a short `TMPDIR` path without commas on a filesystem that supports the temporary TideFS member; the tested host used ext4. The test neither downloads assets nor asks for root.

```sh
probe_dir=$(mktemp -d)
validation/guest-virtiofs/mkinitrd.sh "$busybox" > "$probe_dir/initrd.gz"
# If needed, append the modules to the builder's argument list after "$busybox".
TIDEFS_PROBE_KERNEL="$kernel" TIDEFS_PROBE_INITRD="$probe_dir/initrd.gz" \
  cargo test --locked -p tidefs-guest-ring --features canonical-lookup \
  --test mounted_virtiofs -- --ignored --exact linux::mount_read_unmount --nocapture
```

Set `TIDEFS_PROBE_QEMU` to use a specific QEMU binary. Remove the generated initrd when finished. Look for **one passed test**: the mounted case is Linux-only and is ignored unless selected. Omit `--ignored` and the test name to run the acceptance check and, on Linux, the worker handoff rejection test without QEMU. Cargo supplies the worker executable; when copying the test to another Linux machine, also copy the matching worker and point `TIDEFS_PROBE_WORKER` at it.

With the same assets, select `linux::refuse_retained_root_before_serving_guest_files` to check a stale expected digest. The worker must exit with `RootDigestMismatch` without returning queue positions or serving file bytes. A guest-side mount marker is not a successful file read.

## What counts as a pass

The host requires fifteen guest observations in order: read-only mount, rejected mutation attempts, `ENOENT` for the missing name, six-byte `dd` match, binary `cat` match, successful data and hole seeks, successful file sync and continued read, empty attribute lists, `ENODATA` for `user.absent`, matching filesystem space on the root and a file, an exact `ls -1 /mnt` listing (`other` and `records`), successful directory sync and enumeration on the same descriptor, matching owner and non-owner access results, successful unmount, and successful guest init completion. It separately requires a successful backend result with queue positions, a zero QEMU exit and empty QEMU stderr. A missing, extra or out-of-order probe marker fails the test. The host gives QEMU 45 seconds; a timeout aborts the run rather than treating an incomplete transcript as a pass. On failure it reports the backend result, QEMU status, diagnostic stream and guest serial output.

If the worker reports `setup control deadline expired`, read the text after the
colon. For example, `reading frame header` means the worker received the first
byte and observed the deadline before it finished the header. `waiting for
frame start` can refer to *any* setup frame, not just the first one. These
messages identify where the worker observed expiry, not why the peer was slow.
The worker has one ten-second setup budget after socket handoff; receiving a
message does not restart it. The host’s 45-second test timeout is separate.

Before reading the fixture, the guest attempts a write-only open, truncation,
exclusive creation, rename, and unlink. Each must return `-1` with `EROFS`
(read-only filesystem). A successful call or a different error fails the test.
This checks what applications observe on the read-only mount. It does not show
which requests the guest kernel forwards to the worker.

After mounting, the guest waits on the serial console. The host tries a writer
import of the same disposable member. Only `MemberBusy` lets the guest
continue. After unmount, process exit, and the byte comparison, the host
retries the import and requires success. The order matters: a successful
writer import can change ownership records. These checks cover writers that
use the TideFS import path, not programs that bypass the member lock.

The host also compares the entire 3 MiB member before starting the probe and
after the worker and QEMU exit. A changed byte, a different length, or a failed
read fails the test even if all guest checks pass. The comparison includes
unused space and both label areas, not just the two files visible to the guest.
It checks the bytes at those two points; it cannot detect an intervening write
that restored the original bytes.

The `statvfs` check uses a fixture with a 1 MiB data area and two distinct
files. The guest checks for 256 blocks of 4,096 bytes, zero blocks available
for writing, and 53 free inode slots out of 56 total (including the root).
The host independently recovers the member and compares the guest’s free-block
count with the committed append frontier. It rejects missing, duplicate, or
incorrect counts even if QEMU exits successfully. These figures describe the
fixture, not the host filesystem or a per-dataset quota.

On the writable fixture, the overwrite, hard-link, and exclusive-create probes
sample space before changing the filesystem and again after `fsync`. Both
free-frame reports must match independent allocator recoveries: the fixture
before mount and the member after worker loss. Available frames equal free
frames on this writable fixture. An overwrite or hard link leaves the free
inode count unchanged; creating a file consumes one inode slot.

The `access(2)` probe runs first as the mount owner (UID and GID 0). It checks
read and search on the root, existence and read access on the file, and the
exact errors for execute (`EACCES`), write (`EROFS`), and a missing name
(`ENOENT`). The same process clears its supplementary groups and switches to
UID and GID 65534. It must still be able to read `/bin/busybox` outside the
mount, but both the mounted root and file must deny read access with `EACCES`.
The [access model](../../proofs/virtiofs-mounted-access/AccessProbe.v) supplies
the test cases and the return-value and errno checks. This tests what the guest
observes, not whether Linux sends a `FUSE_ACCESS` request to the worker.

The [Rocq model](../../proofs/virtiofs-mount-probe/MountProbe.v) checks the pass rule. The [conformance checker](../../proofs/virtiofs-lookup-reply/check.py) compares the expected trace and pass decision with the Rust test, and the `open` result predicate with the C helper that runs in the guest. The model assumes a trusted probe initramfs; it does not prove the guest, QEMU, or filesystem implementation.

The positive run used QEMU 7.2.22 and Linux 6.1.0-50-arm64. The missing-name check rejected both a successful open of `/mnt/other` and `ENOTDIR` for `/mnt/other/child`. In a separate negative control, changing only the final expected byte of `/mnt/records` made the second `cmp` fail at byte 4,032. The harness rejected the run even though QEMU exited zero. This covers two read patterns on a read-only mount, not arbitrary file sizes, guests without `FUSE_MAX_PAGES`, or writable mounts.

## Mounted unlink

`--expected-root-digest DIGEST` pins a read-only session. To edit, use a single `--allow-OP DIGEST` or `--allow-ops OP[,OP...] DIGEST`. Valid operations are `create`, `link`, `rename`, `resize`, `unlink`, and `write`. The worker passes that exact set to the guest file handlers only after the common member layer checks the selected root under lock. A retained predecessor cannot activate the export. A Linux mount marker alone is not a storage reply.

With the same kernel, worker, and freshly built initramfs as the read-only test, run:

```sh
cargo test --locked -p tidefs-guest-ring --features canonical-lookup --test mounted_virtiofs \
  linux::mount_unlink_sync_recover -- --exact --ignored --nocapture
```

This test creates a fresh member. It explicitly grants the worker permission to unlink files from the selected root, then mounts it `rw` in the guest. The guest opens `other`, unlinks it, checks `ENOENT` on a new open, reads the original six bytes from the still-open descriptor, and syncs the directory. After unmount and worker exit, a host reader verifies the deletion and all 4,032 bytes of `records`. This test covers a normally completed operation and clean shutdown. It does not exercise a crash, concurrent namespace writers, or general writable mounts.

## Rename and worker loss

`linux::refuse_retained_root_before_guest_rename` starts the worker with `--allow-rename` and the digest of the immediately preceding root. Both copies of that root are still valid. The worker must return `RootDigestMismatch` without reporting final queue positions or changing any member bytes.

With the same disposable guest and worker, run:

```sh
cargo test --locked -p tidefs-guest-ring --features canonical-lookup --test mounted_virtiofs \
  linux::synced_guest_replace_survives_worker_loss -- --exact --ignored --nocapture
```

The guest holds both files open. It observes `EPERM` on explicit unlink and `EEXIST` on `RENAME_NOREPLACE`, then replaces `other` with `records`. A new open of `other` resolves to the source inode; the original descriptor for `other` still reads `second`. After the directory `fsync` completes, the guest reports success and stays mounted. The host sends `SIGKILL` to the worker before stopping QEMU. An independent host reader then requires exactly one name (`other`) and checks all 4,032 recovered bytes. The cut is backend process loss, not a physical power cut. The unlink-only mounted test separately checks that rename returns `EPERM`.

## File write and worker loss

With the same disposable kernel, initramfs, and worker, run:

```sh
cargo test --locked -p tidefs-guest-ring --features canonical-lookup --test mounted_virtiofs \
  linux::synced_guest_file_write_survives_worker_loss -- --exact --ignored --nocapture
```

The guest opens `records` for reading and writing, overwrites 97 bytes at offset 193, calls `fsync`, and reads the new bytes back through the same descriptor. It keeps the descriptor open and the filesystem mounted. Only after the success marker does the host kill the worker. A fresh host reader compares the entire 4,032-byte file, including its unchanged prefix and suffix, and checks the contents and name of its neighbor. This test does not simulate loss of host power or failure during an unacknowledged write.

`linux::alias_write_reaches_the_old_descriptor_but_not_an_equal_content_neighbor` opens two independent files with the same initial bytes, adds a hard link to one, and removes its original name. It writes through the surviving alias. The original descriptor must read the updated bytes, and the independent file must remain unchanged. After `fsync` on the original descriptor and the directory, a fresh reader checks the namespace and contents following worker loss.

`linux::refused_overwrite_leaves_four_frames_for_a_hard_link` starts with nine
free frames. An overwrite uses five. A second overwrite must return `ENOSPC`
without changing the readable bytes or the four remaining frames. A hard link
must then use those four frames successfully. With no frames left, `ftruncate`
to the current size succeeds; shrink and grow both return `ENOSPC`. The open
file still reads the six committed bytes and can be synced. After directory `fsync` and
worker loss, the reader checks both names, the last successful file contents,
and the exhausted append frontier. The frame counts apply to this fixture.

## File shrink, regrowth, and worker loss

`linux::refuse_retained_root_before_guest_resize` supplies a valid but superseded root to the resize worker. It requires `RootDigestMismatch`, no final queue positions, and an unchanged member. FUSE and virtiofs use the same verified file contents for resize; authorization and the live-handle checks belong to each adapter.

Use the same kernel, initramfs, and worker as the file-write test:

```sh
cargo test --locked -p tidefs-guest-ring --features canonical-lookup --test mounted_virtiofs \
  linux::synced_guest_regrowth_survives_worker_loss -- --exact --ignored --nocapture
```

The guest seeks to offset 311, shrinks the 4,032-byte `records` file to 157 bytes, and regrows it to 1,027. It checks the size at both steps, EOF after shrink, and the unchanged descriptor offset. After `fsync`, the guest checks the retained prefix and all 870 new bytes. The host then kills the worker without close or unmount and independently verifies the same file and its unchanged neighbor. The test also rejects path-based `truncate` and data writes under the resize grant. This is a worker-loss test, not a power-loss test.

## Hard link and worker loss

With the same disposable kernel, initramfs, and worker:

```sh
cargo test --locked -p tidefs-guest-ring --features canonical-lookup --test mounted_virtiofs \
  linux::synced_guest_hard_link_survives_worker_loss -- --exact --ignored --nocapture
```

The guest links `records` as `alias` and checks both open descriptors for the same inode, a link count of two, and identical contents. Linking over `other` returns `EEXIST`, and unlinking `alias` is refused. After the guest calls `fsync` on the parent directory, the host kills the worker without unmounting. A new host reader checks all three names, the shared inode and its 4,032 bytes, and the unchanged neighboring file.

`linux::hard_links_share_a_lookup_row_but_need_directory_space` uses the `link,unlink` grant and a one-inode lookup budget. Looking up the second file must return `ENOMEM`, but adding twelve names for the existing inode must succeed. With all fourteen directory names occupied, the next link must return `ENOSPC` and leave the name absent and the link count unchanged. The guest removes the original name, retries through an alias, and reads the six original bytes through both the original descriptor and the new name. After directory `fsync` and worker loss a fresh reader checks the thirteen aliases and the neighboring file. Guest `fstatvfs` must still report unused frames and 53 free inode slots at this directory limit; the refused link consumes neither. The host checks the frame counts against recovery before and after the probe. The fourteen-name bound is specific to the format-1 names leaf.

## Staged replacement at two worker-loss boundaries

Run both tests with the same kernel, initramfs, and worker:

```sh
for probe in synced_staging_file_does_not_replace_destination synced_install_preserves_old_open_reader; do
  cargo test --locked -p tidefs-guest-ring --features canonical-lookup --test mounted_virtiofs \
    "linux::$probe" -- --exact --ignored --nocapture || exit 1
done
```

Each guest starts with two distinct files and the `resize,write,rename` grant. It truncates the staging file to zero, writes 1,301 bytes in two writes, and calls `fsync` on that file. In the first run the worker is killed here: both names must recover, with the old destination and the complete new staging contents. In the second run the guest renames the staging file over the destination and syncs the directory. A new open must see the replacement, while an already-open descriptor still reads the old bytes with a link count of zero. After worker loss only the installed name and new bytes may recover. Both runs also check that the guest cannot directly link or unlink. These tests do not cut host power or interrupt the rename in flight.

## Exclusive create and worker loss

With the same disposable kernel, initramfs, and worker:

```sh
cargo test --locked -p tidefs-guest-ring --features canonical-lookup --test mounted_virtiofs \
  linux::exclusive_guest_create_survives_worker_loss -- --exact --ignored --nocapture
```

The guest creates `fresh` with `O_CREAT|O_EXCL|O_RDWR` on a `create,write` export. It checks the empty file's mode and link count, writes 811 bytes using the returned descriptor, and verifies that repeating the exclusive open fails with `EEXIST`. A separate open sees the same inode and all 811 bytes. After the guest syncs the file and parent directory, the host kills the worker without close or unmount. An independent host reader verifies the new name and contents and both original files.

## Create with a full lookup table

`linux::full_lookup_table_refuses_create_before_publishing_the_name` fills the worker's eight lookup slots, then unlinks one file while keeping its descriptor open. An exclusive create must return `ENOMEM`. After closing the detached descriptor, the guest checks that the refused name is absent and retries. The retry must succeed and survive directory `fsync` and worker loss. At capacity, a repeat lookup of a held inode must succeed, a missing name must return `ENOENT`, and a live name without a lookup row must return `ENOMEM`. After another slot is freed, the guest must read the previously refused file's original bytes. This checks the lookup limit, not a full handle table or a full disk.

## Detached file under pin-table pressure

With the `create,unlink` grant, `linux::detached_inode_survives_guest_pin_table_pressure` holds an unlinked file open while the guest creates, closes, and unlinks 130 other inodes. This exceeds the 128-slot pin table without requiring 130 simultaneous descriptors. The guest then reuses the original name and checks that the old descriptor still reads the original bytes with a link count of zero. After file and directory `fsync` and worker loss, the reader must find the empty replacement and the unchanged neighbor, but no temporary name.

This exercises reuse of **in-memory pin slots** under pressure. It does not require immediate reclamation on close or demonstrate reuse of on-disk frames.

## Guest-to-host FUSE handoff

The host needs `/dev/fuse`, `fusermount3` or `fusermount` on `PATH`, and permission to mount in its private test directory. Use the same guest assets as above, rebuild the initramfs from this checkout, and point `TIDEFS_PROBE_TIDEFSCTL` at a `tidefsctl` built for the host:

```sh
export TIDEFS_PROBE_TIDEFSCTL=/absolute/path/to/tidefsctl
cargo test --locked -p tidefs-guest-ring --features canonical-lookup --test mounted_virtiofs \
  linux::guest_to_host_fuse_exact_root_handoff -- --exact --ignored --nocapture
```

While the guest holds the writer lock, a host `tidefsctl filesystem probe-canonical-fuse --canonical-edit` must fail with `MemberBusy`. The guest then creates `fresh`, writes 811 bytes, syncs the file and parent directory, closes its descriptors, and unmounts. Using the released generation as its floor, both read-only and edit mounts first try the pre-guest digest: each must get `RootDigestMismatch` and leave the member byte-for-byte unchanged. A read-only mount with the released digest must read the same inode and bytes, reject a write-open, and exclude a competing host editor. After it unmounts without changing the member, the host editor must still be able to take over using that same digest. The host updates that inode, syncs it, renames it to `from-host`, syncs the parent, and unmounts. A fresh reader checks the name, inode, all bytes, and both neighboring files on the same member. This is a sequential handoff, not concurrent write sharing.

## Guest reset and host FUSE reopen

Use an x86-64 Linux host with KVM and QEMU for x86-64 and ARM64. Supply an
ARM64 guest kernel and static BusyBox as above, plus an x86-64 kernel with
FUSE, ext4 and virtio-block built in and an x86-64 static BusyBox. The runner
also needs Python 3.11 or later, `cpio`, `gzip`, `mkfs.ext4`, `readelf`, and an
ARM64 cross-compiler with static libc. Keep the output directory on an
admitted filesystem such as ext4; the default scratch directory is `/dev/shm`.

```sh
python3 validation/guest-virtiofs/reset.py \
  "$package/bin/tidefsctl" "$package/bin/tidefs-virtiofs-worker" \
  "$arm64_kernel" "$arm64_busybox" "$host_kernel" "$host_busybox" \
  "$new_output_dir" --guest-virtiofs "$arm64_virtiofs_module"
```

Omit `--guest-virtiofs` if the ARM64 kernel has built-in virtiofs. The guest
creates a file and syncs it and its parent directory before the runner
resets QEMU. The reset case requires both the QMP acknowledgment and Linux
reboot, and the old worker must exit with final queue positions while QEMU
is still alive. QEMU 8.2.2 cannot restart virtiofs on the stopped connection;
the runner starts a fresh worker and QEMU, not a reconnect. The new guest
and a separate Linux host FUSE mount must both return the expected bytes.
FUSE must also refuse the pre-reset root digest and leave the member
unchanged when it unmounts. No post-stop callback is injected by this test.

Add `--inflight` to hold a second write in the worker after the first file
and directory sync. This mode needs `cc` to build a test-only interposer.
The runner observes QEMU's queue-disable request, checks that stop has not
been acknowledged, then releases the write. It requires both stop replies,
no syscall result on the old guest console, and the exact updated contents
through both fresh guest virtiofs and host FUSE. The second write is not
replayed; its bytes are read from the recovered member. This mode exercises
synchronous drain, not a callback injected after the worker has stopped.

Add `--successor` with `--inflight` to check a new writable attachment.
After both old queues stop and the old worker and QEMU exit, the runner
zeros the same guest RAM and hands it to a new QEMU and worker. The new
writable guest checks the exact recovered first file, creates a second
file and syncs it and its parent. A fresh read-only guest and the pinned
host FUSE mount check the exact two-file namespace and both payloads.
This tests reuse after drain and process exit, not migration, concurrent
access, or a late callback injected after stop.

Use `--worker-loss payload --successor` or `--worker-loss committed
--successor` instead of `--inflight` to test abrupt loss of the worker.
The test holds a second guest write either before the first payload write
or after the primary root's `fsync` completes. It kills the worker without
releasing the gate, then waits for the old QEMU to exit before scrubbing and
reusing its RAM. Neither case may return a successful second write to the
old guest. In the first case, the entire member must be unchanged. In the
second, both root copies must name the exact successor and only its new
frames may change besides the descriptor pair. The new writable guest
checks the selected bytes and syncs a new file. Fresh read-only virtiofs
and pinned FUSE must both return the exact two-file namespace. This is a
local process-loss test, not a physical power cut or a DMA test.

Use `--sync-write dsync` or `--sync-write sync` to exercise a writable
Linux descriptor opened with `O_DSYNC` or `O_SYNC`. The guest first syncs
the original file and directory. It then checks that synchronous append
is refused and overwrites 64 bytes through the synchronous descriptor.
After the write and readback return, the runner kills the worker without
closing that descriptor or explicitly syncing the second write. Fresh
read-only virtiofs and pinned FUSE must both return the overwritten bytes.

## Ordinary named Pool filesystem handback

`filesystem guest` attaches an ordinary local filesystem, not the pinned
member format exercised above. Use one exclusive Pool and a Linux
little-endian supervisor that authorizes one local QEMU process. The
supervisor passes a connected vhost-user socket and the matching sealed
RAM memfd in a `TFS1` `SCM_RIGHTS` packet on stdin. Pass the VMM PID and
exact RAM base, length, and optional file offset explicitly. For QEMU,
select `queue-size=16` and one request queue; do not enable DAX, migration,
or memory slots beyond the single authorized region. The supervisor
selects a guest UID and primary GID (root by default). Guest PIDs do not
identify host processes, and guest supplementary groups are not imported.

To test the installed command, run as root in an isolated Linux test
host with `/dev/fuse`, the ARM64 inputs above, and a private ext4 test
filesystem as `TMPDIR`. The test uses synthetic members only. It also
requires a private `/run/tidefs` that no production service uses.

```sh
python3 validation/guest-virtiofs/named.py \
  "$package/bin/tidefsctl" "$arm64_kernel" "$arm64_busybox" \
  "$new_output_dir" --guest-virtiofs "$arm64_virtiofs_module"
```

Omit `--guest-virtiofs` if the guest kernel has built-in virtiofs. The
runner verifies exact file bytes and mode bits from host to guest and
back, file and directory `fsync`, and refusal of a second Pool import.
For inherited `access.readonly`, the guest must return `EROFS` and leave
the entire member unchanged. The final run kills QEMU after it reports
both syncs, checks that the backend refuses clean export, then cold-opens
the filesystem with `pool import --foreground` and verifies the writes.
This tests VMM process loss, not an interrupted storage barrier, physical
power loss, or a full guest POSIX/performance qualification.

Add `--inflight-reset` to run a second, distinct history with the same
installed CLI. A test-only interposer holds the second guest write at the
member after a file and directory sync. The runner requests a QMP reset,
observes queue disable, then releases the write. It requires both queue
stop replies and a Linux reboot, with no second write result reported by
the old guest and no new ring on the old connection. The old backend must
exit and refuse clean detach because it did not receive `FUSE_DESTROY`.

A fresh host FUSE import verifies the entire changed file and unchanged
neighbors. After host export, a new QEMU and backend use the same zeroed
RAM memfd. The replacement guest verifies the drained file and syncs a
new one, then unmounts. A second host FUSE reopen checks both files.
This covers fenced replacement, not same-connection restart or an injected
post-stop callback. QEMU 8.2.2 reports vhost restart errors on the old
connection after reset; the fixture does not expect it to remount there.

### Repeat with the packaged x86-64 kernel

Use the same isolated host and private ext4 test directory described
above, with `/dev/kvm`, QEMU for x86-64, a static BusyBox and a native C
compiler. Point at the CLI and kernel from the same installed QA profile:

```sh
python3 validation/guest-virtiofs/named.py \
  "$profile/bin/tidefsctl" "$profile/bzImage" /usr/bin/busybox \
  "$new_output_dir" --guest-x86-kvm --inflight-reset
```

Both this command and the ARM64 control passed using the signed
`67ddb6080` runtime and the updated fixture. Tests checked exact bytes
and modes after handback, unchanged media on inherited read-only,
second-owner refusal, and exact cold FUSE recovery after VMM loss.
When QMP reset met an in-flight write, neither queue acknowledged stop
before it drained. The old backend refused clean export; a new guest
using the scrubbed RAM verified the drained write, synced a new file,
and handed the exact contents back to host FUSE.

The first x86-64 boot appended the readiness marker to a partial
firmware line. The fixture now starts the marker on its own line;
the exact reset and readback assertions did not change. This covers
local software reset, not physical DMA or power loss.

| Retained evidence | SHA-256 |
| --- | --- |
| x86-64 and ARM64 check list | `6769c4ae0d6221ccfe23cec5701e6cb34ee15d9ff3c87379cf00f75b2422f79a` |
| Tested fixture diff | `b37cecd6b75f164edf730f930b382138f3293c3560d88b2570b5e9e25ab9f661` |
| QA-disk copy manifest | `8aea4589b8808dc914a35a9db5ae397d225cc0ac0f4276761306eb52755d0742` |
