# Canonical volumes over vhost-user-blk

On little-endian Linux, build `tidefsctl` with `--features block-volume`. Choose a canonical member file, the pool, member and volume IDs (32 hex digits each), and a minimum acceptable root generation. The command serves one VMM and exits on disconnect:

```sh
socket_dir=$(mktemp -d)
tidefsctl block guest-read-only "$pool_id/$volume_id" \
  --canonical-member "$member_id" --device "$member_file" \
  --minimum-generation "$floor" --socket "$socket_dir/volume.sock"
```

To verify a particular committed root, add `--expected-root-digest "$root_digest"`, using `root_digest` from canonical `pool status --json`. The export checks that digest under its shared member lock before creating the socket. A stale digest returns `RootDigestMismatch` even when the generation floor passes. This option checks the recovered tip; it does not select a historical snapshot.

Run the VMM as the same user. The directory must be private, its ancestors must be trusted, and the socket name must be unused. The VMM must keep its single shared RAM mapping and backing file valid for the session. The export holds shared custody of the member and refuses a concurrent TideFS writer. It does not repair or advance the root. A member below the requested generation floor, a wrong volume, or damaged reachable data at open prevents the socket from being created. Live migration, reconnect and writable guest disks are not supported by this command.

## Writable export

To give a guest exclusive write access, specify the digest of the committed root you intend to take over. Opening the writer changes the member even before the guest writes: it publishes the ownership generation. Use `guest-read-only` instead for inspection.

```sh
tidefsctl block guest-writable "$pool_id/$volume_id" \
  --canonical-member "$member_id" --device "$member_file" \
  --minimum-generation "$floor" --expected-root-digest "$root_digest" \
  --socket "$socket_dir/writer.sock"
```

The writer checks the digest, generation floor, volume type, Linux capacity and takeover budget under one exclusive member lock. A stale digest refuses the export without even briefly creating a socket. After admission the writer reserves the socket name, then takes over the member. An occupied name leaves the existing listener and the member unchanged. For a supervisor-supplied file port, both the generation and digest must match before the socket is bound. The port is armed after the bind and before descriptor repair. If it refuses to arm, the backend removes the new socket and leaves the member unchanged. A new socket name alone does not mean the backend is ready to accept the guest. If takeover returns an error, the backend removes its reservation. That cleanup does not roll back a root that was already published. A successful write means the host writer acknowledged the new root; the guest does not need a later flush to make that write survive backend process loss. A negotiated flush rechecks the held root. An error or lost reply does **not** prove the write was rolled back. After a backend crash, use a fresh socket name and inspect the recovered root before opening another writer.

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

The producer writes and flushes through Linux ublk, loses the server, and captures an interrupted takeover. The consumer checks the floor refusal and a stale digest on a separately advanced copy. It watches the directory for even transient socket creation, then opens the original capture with the digest reported by `pool status`. The booted guest has no raw disk fallback: it checks the driver for `/dev/vda`, reports the serial, geometry, queue limits and read-only flag, and hashes all bytes. It unbinds `virtio_blk`, checks that both the disk and driver binding disappear, then binds the same device and repeats the read. The host checks both observations against the ublk producer’s expected hash and serial, not against each other. The test also checks that the backend exits, removes the socket and leaves the member byte-for-byte unchanged.

The [transport proof check](../../proofs/guest-queue/check-block-transport.py) covers the abstract queue start and stop rules, representable sector capacity and aggregate transfer limits. It does not verify the VMM, ancillary FD handling, the kernel or storage hardware.

To check the probe’s verdict without booting a guest, run `python3 proofs/guest-block-driver-rebind/check.py`. It checks that a missing removal, an out-of-order marker or a wrong second digest fails. This tests the verdict, not the device.

To test writer loss with the same disposable setup, run the following **after the ublk producer**. The test takes a private copy of the captured member. An ARM64 guest copies one 4 KiB page to a previously sparse offset using direct I/O, with the disk held open and no `fsync`. After the completion marker, the host kills the backend while the guest is still attached. A second boot reads the recovered volume through a fresh read-only export and compares its full hash to the independently expected image.

The host then takes the volume back through ublk. While the guest writer still holds the member, a host attach must report `MemberBusy`. After the backend exits, the guest’s original root digest must report `RootDigestMismatch` without changing the member. The test attaches with the digest from offline `pool status --json`, checks the full volume through the host block device, and writes and flushes a different page. After a clean device shutdown, both pages must survive reopen. This tests backend process loss, not a power cut or a physical FPGA.

```sh
cargo test --locked -p tidefsctl --features block-volume --test canonical_guest_block \
  completed_guest_write_survives_backend_kill_without_guest_flush -- --exact --ignored --nocapture
```

## Guest flush and machine reset

On a disposable x86-64 Linux host with KVM, supply a kernel with built-in
virtio-blk and virtio PCI, a static BusyBox and an installed TideFS CLI.
Place the new artifact directory on a filesystem that supports canonical
members (ext4, not tmpfs). The runner uses `/dev/shm` for the initramfs and
private sockets, and does not attach a raw drive to either nested guest.

```sh
python3 validation/guest-block/reset.py "$CLI" "$KERNEL" "$BUSYBOX" "$ARTIFACTS"
```

The first guest writes and reads back one exact page and checks that
`fsync` completes a Linux block flush. A second writer must get `MemberBusy`
without creating a socket while the original attachment is live. QEMU then
resets the machine without a guest shutdown. The rebooted kernel must read
the page through the same export, then write a different block, complete a
Linux block flush, and read it back through the replacement queue. After
disconnect, the writer must exit and remove its socket. A fresh read-only
attachment reads the entire volume before and after rebinding its driver;
the runner compares both hashes with an independently generated disk image,
including the holes.

To overlap reset with a second direct write, add `--inflight` and use
an unused artifact directory. This variant needs a dynamically linked CLI
and QEMU with the `vhost_user_write` and `vhost_user_read` trace events.
A test-only shim pauses that write before its first member payload write.
The runner starts reset while the write is paused and checks that the old
queue does not report stop or let a new ring start until the pause is
released. The write can commit without returning to the old guest. Fresh
readback requires all three pages exactly. The root must advance once per
write, not twice for the interrupted request.

To verify handback through Linux ublk, add `--handback-ublk MODULE` with the
matching uncompressed module, or `--handback-ublk builtin` if the kernel has
built-in ublk. The runner boots a separate Linux VM with a read-only ext4
image containing an exact copy of the recovered member. The CLI must refuse
a stale root digest, then attach read-only with the correct digest. The
runner compares a direct read of the entire ublk device against the same
expected byte pattern and requires clean detach and unchanged member bytes.

This exercises synchronous drain before a new queue. It does not inject a
stale callback after stop acknowledgment or cut the host.

## Live slot reuse on a guest block device

`block guest-writable` uses the same bounded node cleaner as a canonical ublk
writer on a format-2 member. The writer reserves the worker before takeover.
Only a verified space refusal can wake it. Virtio reports a refused request as
`IOERR`, not `ENOSPC`; the cleaner does not retry the guest's I/O. Do not treat
an arbitrary guest `EIO` as retryable. Append-only members do not start a worker.

To run the pressure test, compile the probe for the **guest** architecture and
include it in the initrd. Use the same kernel and static BusyBox as above.
Set `TIDEFS_TEST_GUEST_ARCH=x86_64` for an x86-64 kernel with serial console
and virtio-blk support; the default is `aarch64`. Neither VM uses a raw disk.

```sh
"$guest_cc" -O2 -static validation/guest-block/reclaim.c -o "$work/reclaim"
TIDEFS_TEST_GUEST_RECLAIM="$work/reclaim" validation/guest-block/mkinitrd.sh \
  "$busybox" > "$work/probe.cpio.gz"
export TIDEFS_TEST_GUEST_KERNEL="$kernel" TIDEFS_TEST_GUEST_INITRD="$work/probe.cpio.gz"
cargo test --locked -p tidefsctl --features block-volume --test canonical_guest_block \
  reclaim::guest_writer_reuses_slots_on_the_original_linux_block_fd -- --exact --ignored --nocapture
```

The guest verifies the last acknowledged page on every refusal and reads back
all 64 overwrites through one direct descriptor. The host checks a previously
occupied slot, fixed member size, exactly 64 write publications after takeover,
and every byte of the live and captured volumes after the guest disconnects.

To check recovery from the captured format-4 image after member slot reuse,
run `authority::cold_pack_is_required_before_publishing_the_guest_disk` in the
same `canonical_guest_block` test binary with `--ignored --exact --nocapture`.
Use a private `TMPDIR` on a local filesystem with fs-verity enabled and put
`fsverity` on `PATH`. The kernel/initrd variables are the same as above. The
test restores private fixtures, checks refusal before socket publication, then
reads the complete disk before and after rebinding the guest driver. No root
permissions or raw devices are needed once the filesystem is available.

`authority::inherited_pack_stays_pinned_during_live_guest_writer_reuse` uses the
same captured format-4 member and fs-verity setup. Include the direct writer
probe in the initrd as for the pressure test. The guest keeps one descriptor,
overwrites the first page 64 times, and reads the page backed by the sealed
pack after each successful write. The host checks refusal before socket
publication, exclusive custody, fixed member size, reuse of occupied slots,
unchanged pack bytes, and exact final live and snapshot contents. This checks
reuse while carrying a packed row, not publication of a new packed row.

## Clustered writer and fenced handoff

`block cluster-guest --deployment PATH --holder ID --private-key PATH
--state-dir PATH --socket PATH` uses the same public deployment as the
voters and managed Linux ublk writer. Use a fresh absolute vhost-user-blk
socket in an owner-only directory. The holder does not open member media.
The CLI reserves the socket before starting the holder. A socket pathname
does not mean the backend is ready: wait for the CLI's `writer serving`
message before starting the VMM. One Linux VMM may connect; the guest disk
handles aligned 4 KiB data requests and flushes.

The supervisor must fence the old VMM and all other consumers before writing
the printed `quiesced ...` line to the holder's stdin. A dropped socket,
queue reset, or driver unbind is not a sufficient fence. If a write is
unresolved or the fence is not confirmed, the CLI does not return the grant.

`cluster.py CLI ARM64_KERNEL INITRD NEW_LOG_DIR` creates a disposable Pool
and three CLI voters on separate copies of the member using private loopback
addresses, then boots Linux with only the vhost-user-blk disk. Use a disposable
Linux test host with mount namespace support and `/run/tidefs/import`
available; run as root with that directory isolated in a private mount
namespace. Build the initrd from this checkout with `mkinitrd.sh` and a matching
static BusyBox. The fixture checks direct writes and real guest flushes on
both sides of a leader process kill, driver rebind, exact blocks and a hole
in a fresh VMM, and committed grant return. `--no-confirm` instead checks
that a second holder is refused and removes its reservation. This does not
substitute for cross-kernel voter cuts, clustered guest performance, or
in-flight QMP reset.

### Check a lost quorum block card handback

Run `cluster.py --litex-card PROFILE --litex-card-lost-return CLI KERNEL NEW_LOG_DIR`
as root in a private mount and loopback-only network namespace. Use the
installed `tidefsctl` from `PROFILE`, an x86-64 kernel with built-in
virtio-blk and virtio-fs, and the Linux carrier dependencies from the
[LiteX test guide](../../gateware/frame/README.md). Omit the initrd argument.
Choose a short absolute log path: the fixture places private scratch
directories beside it, and the successor's Unix socket must fit there.

The fixture drops the committed handback before the card manager receives
it. It checks refusal for a wrong session and holder, then recovers the
exact receipt and reads the synced data after a cold boot. Use
`--litex-card-lost-commit` instead to lose the write completion itself and
check that recovery and a new writer are refused.

### Refuse a guest socket before acquiring a writer grant

Run `cluster.py` with `--socket-refusal`. After a guest writes and flushes
both pages and the writer returns its grant, a third identity supplies a
pathname that Linux cannot bind as a Unix socket. The runner checks that
the failure leaves no activation marker and does not change the confirmed
quorum index, grants, or ticket. A fresh guest reads both exact pages and
the hole, then the holder returns its grant. On x86-64, set
`TIDEFS_TEST_GUEST_ARCH=x86_64` and use an x86-64 kernel and matching BusyBox.

#### Independent signed guest socket refusal

The [disconnected install of `tidefs/tidefs@963aab361`](../offline-transfer/README.md#offline-verified-963aab361)
refused the unbindable path before activating the holder. Quorum stayed at
applied index 7, with neither a grant nor a ticket. The original guest
had written and flushed a page on each side of a leader process stop.
A fresh Linux 7.3.8 guest read both exact pages and the intervening hole;
its holder returned the grant at committed index 10. The three voters
were processes on one host. This does not test independent voter kernels
or the no-fence arm.

Rocq and `rocqchk` checked `BlockGuestSocket`: a failed bind spends no
activation or grant, a reservation does not authorize service, and a
serving guest still requires a fence before return. Carrier log SHA-256:
`11afbc51f27c6d3b64f8e48ba4a5163e04d1b3bd02c05574ba6b74ac0b9aacc1`. Combined model and run log SHA-256:
`f41f5dc2246423833771d5add026ee2549451173d6f76daf90b2787dd5f74422`.

### Independent voter kernels and minority refusal

Run in a disposable x86-64 Linux host with KVM, a writable ext4-backed test
directory, `ip` with bridge/TAP support, and `/run/tidefs/import` present.
Use an x86-64 voter kernel with built-in virtio-net, virtio-blk, and ext4,
and build the guest initramfs above with an ARM64 static BusyBox. Give the
harness an empty private network namespace and a private mount namespace:

```sh
sudo unshare --mount --propagation private --net \
    python3 validation/guest-block/cluster-nodes.py \
    CLI X86_VOTER_KERNEL X86_STATIC_BUSYBOX ARM64_KERNEL ARM64_INITRD NEW_LOG_DIR
```

Each voter has its own journal, member, and Linux boot ID. The harness kills
the elected voter's QEMU after a guest flush. It checks a second flush and
driver rebind, then checks the exact two pages and zero hole from a fresh
guest after the failed voter reopens. In the minority phase it disables two
voter links before sending the guest's direct write. The write itself must
return `EIO`; a failed subsequent flush would not suffice. The voters then
restart on their original media. The recovered majority must deny a new
holder specifically because the old grant is busy, not because of a stale
activation or a transport error. This drill does not resolve that grant,
read the failed range after the partition, or inject a lost reply after
commit.

Add `--receipt-cut` before the positional arguments to run a separate
lost-reply test. The private relay forwards TLS without decrypting it. It
lets the first write complete, then drops the second write's full reply,
checking its length against the first. The guest must flush successfully;
the trace must show a receipt lookup after the cut and exactly two write
submissions total. After the old guest exits and its grant return commits,
the fixture kills all three voter VMs, reopens the same disks, and checks
both 4 KiB pages and the unwritten hole from a fresh guest. This test loses
the reply while the leader is running; it does not kill the leader during
an ambiguous write or restart the old holder.

Add `--cut-receipt-leader` to `--receipt-cut` to withhold the second
write's full reply, stop the elected voter's VM, and only then let the
holder see the missing reply. Require a receipt lookup to a survivor,
exactly two write submissions total, successful guest write and flush,
and exact cold readback. This cuts the leader after the complete reply
reaches the test relay, not before the leader forms a committed reply.

Add `--receipt-cut --host-ublk` to test handoff in both directions. The x86
kernel must include ublk. After voter restart, a separate Linux host VM with
no member disks attaches the same volume through `block attach-writer`.
It checks both guest pages and the zero hole through `/dev/ublkb0`, writes a
third page with direct I/O, and calls `fsync`. The kernel reports this device
as write-through, so `fsync` need not emit a separate cache-flush request.
The host exits only after Linux removes the block device and the quorum
acknowledges the grant return. A new ARM64 guest checks all three pages and
the zero hole through vhost-user-blk. This is orderly carrier handoff after
voter failure, not a cut of the ublk host during its write.

### Native block under the same quorum

Use the exact packaged Linux kernel and matching uncompressed TideFS block
module; stock Linux without the direct-only hooks is not equivalent. Run in
a disposable Linux VM with nested KVM, root, static BusyBox and GCC, and a
private mount and network namespace. The runner seeds three sparse members
and three journals, runs separate voter/holder kernels, and uses no physical
member. For example, starting in a private namespace with a private `/run`:

```sh
python3 -IB validation/guest-block/native-nodes.py \
    "$CLI" "$KERNEL" "$BUSYBOX" "$BLOCK_KO" "$LOGS"
```

Use a new log path per run and a fresh network namespace per arm. Pass
`--minority read`, `--minority write`, `--holder-death`, `--lost-reply`,
`--origin`, or `--recall --mailbox-header
crates/tidefs-block-kmod/cluster_mailbox.h` for separate fault histories.
The recall fixture pauses the holder after staging, not the kernel's stop
path. It must observe authenticated recall before allowing publication to
resume. The fault fixtures do not authorize deployment, member mutation on
other systems, or transfer on an unconfirmed physical fence.

## Ordinary local Pool handoff

Use `block guest` for a named local Pool volume. Export the Pool and stop
any host attachment first. Give the command the full roster of local
members and a fresh absolute socket path in a directory you own with
mode `0700`. Run the VMM under the same uid as the server. In a separate
terminal, point the VMM at the socket with one vhost-user-blk queue.

```sh
tidefsctl block guest tank/data --socket /path/to/private/tidefs.sock --devices /dev/member
```

The guest sees the volume's effective `access.readonly` mode, including
inheritance. A writable guest gets stable completion for each aligned
4 KiB write; guest flushes use the same Pool barrier. The volume and its
mode stay pinned until the single-peer session ends. Shut down the VMM
before returning the volume to the host. A guest machine reset can rebind
the queue through its existing connection; a disconnected VMM needs a
new export. This command does not attach to an existing mounted owner or
perform distributed fencing.

The installed check runs in a disposable Linux host with ublk, KVM, a
static BusyBox, and a guest kernel with built-in virtio-blk and virtio PCI.
Use an unused artifact path on ext4 and isolate `/run/tidefs` from other
owners. The test seeds with ublk, checks direct and inherited read-only
exports, resets a writable guest, and checks exact bytes after ublk reopens
the original volume. The host rejects a second export while the guest owns
the Pool. This is not a physical power-cut test.

```sh
python3 -I validation/guest-block/named.py "$CLI" "$KERNEL" "$BUSYBOX" "$ARTIFACTS"
```

Use a new artifact directory for each fault case:

- `--inflight` pauses the second write at its member payload, then resets the
  guest. The old queue must not acknowledge stop or allow a replacement queue
  while the write is held. The replacement queue and cold ublk readback must
  see the drained write, even though the old guest never received its result.
- `--failed-barrier` returns `EIO` at the first member sync after writing the
  second payload. The test arms a kernel syscall filter on the publishing
  thread and exact member descriptor, so it also catches a direct
  `fdatasync` syscall. Linux must receive `EIO` on the direct write. The
  guest owner stops and leaves the labels active. Both normal selectors
  must still agree on the predecessor, and a fresh named ublk attach must
  recover the acknowledged page without the failed second write.
- `--failed-selector` fails the second normal selector write. The shim
  checks that the first normal selector matches the prepared witness and
  reads that normal selector back without syncing it. Linux must receive
  `EIO` and the guest owner must stop. The two normal copies must show the
  successor and predecessor generations. A fresh named ublk attach must
  recover the exact selected successor despite the error. This is I/O error
  recovery on a live host, not a claim that the first selector had crossed
  the publication barrier or would survive power loss.

The fault cases use a test-only shim and a dynamically linked CLI on a
little-endian Linux host. The reset case also uses QEMU's
`vhost_user_write` and `vhost_user_read` trace events.

## Matched OpenZFS comparison for the ordinary guest volume

Run in a disposable Linux host as root, with KVM, loop devices, and OpenZFS
loaded. Use a private ext4 test directory with at least 192 MiB free, a
separate empty log directory, and a private `/run/tidefs`. Provide a QEMU
build with both the `vhost-user-blk-pci` frontend and the `vhost-user-blk`
QMP block export. Provide OpenZFS `zfs` and `zpool` in the same `sbin`
directory, `../lib/udev/zvol_id`, and normal `/dev/zd*` creation. If using
unpacked distribution packages, set their runtime library path first.

```sh
python3 -I -u validation/guest-block/measure.py \
  "$CLI" "$KERNEL" "$BUSYBOX" "$MEDIA_DIR" "$LOG_DIR" "$ZFS_SBIN"
```

The comparison alternates three runs on each backend. Each run creates a
fresh singleton Pool on a disposable 192 MiB loop member, plus an 8 MiB
volume. In the same single-vCPU Linux guest, the probe seeds and reads a
256-page working set, then times 4,096 direct 4 KiB operations at queue
depth one: 3,072 reads, 1,024 random overwrites, and 256 `fsync` calls
(one after each group of 16 operations). Both carriers must submit all 256
Linux device flushes. OpenZFS uses `sync=always` to match TideFS's durable
write completion. The runner reports per-operation latency separately and
includes the barriers in batch throughput. After orderly export and reopen,
a fresh guest compares all bytes, including holes, to the expected image.
This is a small warm-working-set comparison, not a power-cut test or a
substitute for release qualification on persistent physical storage.
