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
keeps the native owner and runs `tidefsctl block checkpoint-native` plus
ext4 sync. The command needs a quiesced volume and a privileged exclusive
block open. It doesn't prohibit new raw writers and it covers only the
prefix ahead of the checkpoint; stop writers before running it and keep
them stopped until unload. Normal block flushes do not fold the window.
A fresh boot checks all 2,048 sectors on both replayable comparison
arms; TideFS must reopen read-only through the native module at the digest
of the clean checkpoint without running ublk recovery. For each clean run,
the comparator reports both the command and the subsequent backing sync,
plus the elapsed time and lower I/O counts for the complete sequence. The
append-only native arm has no separate command and reports only its sync. Use the cut runs
for independent VM-loss evidence.

For barrier attribution on the same large native workload, use
`--profile native-flush-trace` instead of `--compare-zvol` and omit the
ZFS flags. The scratch kernel needs tracefs, the function tracer, and the
`block_rq_issue` tracepoint. The runner separates the 48 writes and the
explicit final `fdatasync`, checks the publication and standalone call
counts, and reconciles the backing requests with diskstats. It verifies
every byte and hole; do not use traced latency as a performance result.

Add `--aio-dsync` to the matched zvol comparison or to `native-replay-trace`
to compare native Linux AIO with `pwrite` on the same kernel. The open flags
are unchanged; each write waits for its own full completion before sending
the next write. Both consumers still issue the final standalone `fdatasync`.
The replay trace counts payload requests with FUA and reconciles flushes;
the untraced comparison verifies the whole volume after a VM cut. This
isolates the Linux submission path without changing TideFS durability.

For a standalone lower-I/O error, use `--profile native-flush-error`
with `--dmsetup /usr/sbin/dmsetup`. Pass `--dm-flakey builtin` if the
guest kernel has `CONFIG_DM_FLAKEY=y`; otherwise pass the uncompressed
matching `dm-flakey.ko` file. This profile needs built-in device mapper. It temporarily fails writes/flushes **inside the
nested guest only**, below an ext4 member whose native writes already
completed. It requires `EIO` at `fdatasync`, then verifies that native
reads and flushes stay fenced after the lower device is restored. ublk
reopens the same member and checks the acknowledged bytes and holes.

With the same fault dependencies, `--profile native-checkpoint-error-cut`
rejects backing writes during the explicit checkpoint, checks that the
kernel writer fences, then kills QEMU. The unchanged pending prefix must
replay through ublk on the next boot and verify the whole volume.

## Ordinary native writes across checkpoints

Use `--compare-ordinary-zvol` in place of `--compare-zvol` to compare the
ordinary raw-member writer with an OpenZFS zvol. TideFS uses a fresh
128 MiB raw virtio device; OpenZFS uses a 128 MiB partition on a fresh
virtio device, prepared by host `sfdisk`. Each arm exposes an 8 MiB data
volume. Both run the same
12,288 direct 4 KiB overwrites, one `fdatasync` per operation. The native
arm must cross span checkpoints during the timed run; both arms verify
all 2,048 blocks after an unclean QEMU stop. The runner reports each of
three alternating samples, the medians, and the spread. This workload
isolates repeated overwrites of one block; it does not measure wider
working sets, mixed traffic, or physical power loss.

Use `--profile ordinary-native-retained-cut` for the separate 64 MiB
reclaim check with a volume snapshot and clone. After the cut, ublk
verifies the live volume, the original clone, and a fresh clone made
from the retained snapshot. `--profile ordinary-native-retained-fault`
repeats these recovery checks after failure to write each span selector.

Use `--profile ordinary-native-mixed-cut` on the same 64 MiB member
with a sibling filesystem. It requires the complete overwrite workload
on one native attachment, and checks the current volume, retained clone,
snapshot and a 128 KiB FUSE file after a VM cut. Use
`--profile ordinary-native-mixed-fault` to fail each span-selector write
in turn and verify the same views at the acknowledged frontier. Use
`--profile ordinary-native-mixed-cycle-cut` for 24 native attachments of
512 writes each. `--profile ordinary-native-mixed-changed-cut` repeats
that test with a synced FUSE rewrite between the fourth and fifth
attachments, and requires the new bytes after the cut.

Add `--ordinary-handoff-checkpoint` to the changed-cut profile to rewrite and
sync distinct FUSE bytes between every attachment. Before each unload the
fixture quiesces I/O and runs `tidefsctl block checkpoint-native`. On the
64 MiB raw singleton, the command selects an inventory that omits verified
obsolete volume records. It does not flush user data or force an inventory
when nothing can be retired. A repeat with no work returns `ENOSPC` and
must leave the whole member unchanged. The fixture checks all 12,288
acknowledgments and cold native, ublk, FUSE, clone and snapshot reads.

Pass the same flag with `--profile ordinary-native-mixed-fault` to fail
both selector writes in separate runs of the explicit checkpoint. The
checkpoint must return `EIO` and fence further native reads, writes and
flushes. After QEMU SIGKILL, the previous 512 acknowledged writes, both
retained views and the sibling FUSE file must still be exact. The ordinary
raw path takes no extra checkpoint on normal block flush or unload. This
is not an OpenZFS comparison or a physical power-loss test.

Run `--profile ordinary-native-mixed-cut --ordinary-wide-catalog` to
exercise 32 additional sibling filesystems on a 128 MiB member. The live
native device must sync 12,288 overwrites of one 4 KiB block. The test
checks that their record bytes exceed member capacity and that both span
selectors agree. After QEMU SIGKILL, separate boots verify the live volume
through native block and ublk, the retained clone and snapshot through
ublk, and the mounted sibling's synced file through read-only FUSE.

`--profile ordinary-native-space-cut` seeds an 8 MiB volume and retained
clone on a 128 MiB member, with enough sibling volumes to exceed the
bound on the number of volume graphs walked for retirement. It stops at
the first 4 KiB `pwrite`
that returns `ENOSPC` and retries it. Both calls must leave lower write
and flush counters unchanged, and the retry must preserve the whole
member digest. A fresh ublk boot must recover the exact acknowledged
volume and retained clone after QEMU SIGKILL. This is not a physical
power-loss test.

### Installed ordinary native diagnostic on `67ddb6080`

A fresh disconnected install used the signed QA CLI, kernel and native
block module (Linux 7.3.8). On one disposable 64 MiB raw member,
12,288 direct 4 KiB overwrites at queue depth one, each followed by
`fdatasync`, completed at 1,317.272 writes/s and 0.743 ms p95. After
`SIGKILL` of QEMU, both native block and ublk verified all 2,048 blocks;
the raw selectors agreed at generation 7. This is one native-only
sample on VM backing, not a paired benchmark or a power-cut result.

The packaged kernel did not provide the tracefs mount required by the
full attribution fixture. A separate diagnostic ran the same consumer
and cold checks, retaining the 48 disk-stat windows but omitting the
function profiler. It issued 61,511 lower writes (605,088 sectors),
5,779 lower reads (46,232 sectors) and 24,609 lower flushes. The median
256-write window issued 512 flushes. The result identifies the remaining
backing traffic, not exclusive time in any publication stage.

The stock Ubuntu 7.0.0-44 comparison stopped before boot. Its kernel
headers lack `GENHD_FL_DIRECT_ONLY` and do not match several other
module APIs. No OpenZFS arm ran and no guarantees were relaxed to make
one run. A matched comparison still needs the same supported kernel for
both arms with OpenZFS modules and userspace built for it. The prior
matched failure remains the performance result.

| Retained evidence | SHA-256 |
| --- | --- |
| Stock Ubuntu compiler log | `1c9d52d373b8457219cbbd87b500eb70c66425f1ad6d1b1480354c1c896a2ea7` |
| Installed native and tracefs attempt check list | `49c36de9765661f96e50602945fd8311c175b1c983d3d8aca7ccefa4099ec816` |
| Disk statistics check list | `3f46a5d7a31c89f2e0ae169f6a42126bdbab93b6d5495e649e9a69889a598d78` |
| QA-disk copy manifest | `4237c75accd4a9ed30ceb48853222b1c0c5f19828ed398aa5144644e21e29308` |

### Installed ordinary native publication faults on `67ddb6080`

A fresh disconnected install used the signed QA CLI, kernel and native
block module. The unmodified source fixture booted 11 times on a single
VM host. QEMU injected `EIO` on the specified lower writes and was killed
after each expected native writer failure. Native did not acknowledge the
failed write and fenced the attachment.

| Injected error | Cold named ublk result |
| --- | --- |
| Generation reservation refill | Exact predecessor; the failed refill left the whole member unchanged. |
| Receipt witness sector | Exact predecessor; the staged suffix changed but the three selector copies did not. |
| First span selector sector at rollover | Exactly 896 acknowledged writes and exact retained clone and snapshot. |
| Second span selector sector at rollover | Exactly 896 acknowledged writes and exact retained clone and snapshot. |

Each named volume check read all 2,048 blocks, including holes. These
are virtual lower-device failure and reopen checks, not physical power
cuts or independent cluster fencing.

Check list SHA-256:
`d4b3d636a7c4f63b0fbfe2e14e490fa14f514ba8095e774aa2a860a570c2ba45`.
QA-disk copy manifest SHA-256:
`826309eb280c693b57ccf056a55ca7954e4db433f66507643016346709980de7`.

### Stock `837133f1f` retained views after native writes and selector errors

The exact offline `837133f1f9399619a0ba1ac12d70bfb579d8d2a4` CLI,
Linux 7.3.8 kernel and byte-matched native block module ran the archived
retained-view profiles. The 64 MiB member already had a clone and a
snapshot when the native writer attempted admission. It refused while
the ublk owner was live. After export it acquired the grant and completed
12,288 synced 4 KiB overwrites; both span selectors settled at generation
8. A fresh native reader verified all 2,048 live blocks after QEMU was
killed after the block flush. A separate ublk boot verified the live
volume, the existing clone and a fresh clone made from the snapshot.

Each fault arm independently returned `EIO` on a rollover selector write
(sector 536 or 544). The writer fenced after 896 acknowledgments in each
arm. After the VM stop, the host checked the expected selector state and
fresh ublk verified the exact acknowledged prefix and both retained
views. These are virtual cuts and device errors, not an electrical-loss
or latency result.

Run the retained-cut and retained-fault profiles in **separate artifact
directories**. The first combined invocation completed the cut profile
but refused to overwrite its existing `ordinary-native-retained-reopen`
console during the fault profile. That refusal was retained; the fault
profile then completed in a new directory without changing the fixture.

| Guest artifact | SHA-256 |
| --- | --- |
| Cut and fault check-list | `519a01ee98980b7f7653f974f50a0ee616fc1351d0374b9092773d35e38cbc70` |
| Exact CLI, kernel and module check-list | `907e7b09f71921f7f6ba00b852624cb1977ede2bb8dfab7435372096ca1b5c37` |

## Sustain mounted ext4 on ordinary ublk

Use `--profile ordinary-ublk-ext4-reuse-cut --ext4-tools /usr/sbin` with
KVM and the same runner inputs as the native ext4 test below. This profile
uses ordinary ublk throughout; it never loads the native module. It seeds
a journaled ext4 filesystem and takes a volume snapshot. A single mount
and file descriptor then perform 4,096 synced 4 KiB replacements of one
block. The test checks the target and an unrelated guard, requires lower
writes totaling more than twice the 64 MiB member size, and checks that
the settled raw span advanced repeatedly to a selected inventory.
Add `--ordinary-ext4-mirror` to run the same workload on a complete mirror
and require those checks on each 64 MiB member.
Use `--ordinary-ext4-mounted strict` or `--ordinary-ext4-mounted writeback`
instead to attach the singleton volume through a live FUSE owner. Those
arms also sync an independent guard through FUSE during setup and check
its data and metadata before the cut, after reopening, and after volume
rollback. They require built-in FUSE in the guest kernel.

QEMU is killed after file and directory `fsync`, without unmount. Another
boot replays the journal, runs `e2fsck -fn`, and verifies both files and
their metadata. A final boot rolls back the retained volume snapshot and
verifies the original files. This is a guest cut, not a physical power-loss
or performance test.

## Mounted ext4 on native block

For an ordinary named raw Pool volume, run `--profile ordinary-ext4-cut
--ext4-tools /usr/sbin`. The test uses Linux whole-device write exclusion
and the native ordinary writer on the same member that ublk exported. A
fresh ublk boot replays the journal, runs `e2fsck`, and verifies both
files. The replayable-volume control below is a different carrier case.

Run the mounted gate with e2fsprogs from the development guest:

```sh
python3 validation/ublk-to-native/run.py \
    "$cli" "$kernel" "$busybox" "$scratch/kmod/tidefs_block_kmod.ko" \
    "$modules/ublk_drv.ko" "$artifacts" --accel kvm \
    --profile native-ext4-cut --ext4-tools /usr/sbin
```

The fixture creates a journaled ext4 filesystem on ublk and puts an
unrelated pattern beyond the end of ext4 to select an indexed volume
without filling ext4's free blocks. It closes ublk before mounting the
same volume through native block. After file and directory `fsync`, the
expected path cuts QEMU without unmounting. A new boot attaches via ublk,
lets Linux recover the ext4 journal, then checks the unmounted filesystem
with `e2fsck -fn` and verifies both files on a read-only mount.

When testing the pre-fix module, add `--expect-native-shape-refusal`
to reproduce the old failure. This mode requires both `EOPNOTSUPP` at
ext4 file `fsync` and a matching native write refusal in the kernel log.
It does not pass the mounted cut gate. Keep the fixture sparse;
pre-filling its free blocks would hide the failure.

To leave the initial ext4 map flat, add `--without-index-seeding`. To
reproduce the old native admission failure, include
`--expect-native-flat-refusal` with that flag. This negative control
requires `EOPNOTSUPP` and no registered native disk. It neither cuts at
an acknowledgment nor counts as a recovery pass.

To require an actual promotion, run `--profile native-flat-promotion-cut`.
The test seeds a flat volume through ublk, crosses the flat row limit
through native block, checkpoints and reopens that root, then cuts QEMU
following one more acknowledged write. Cold ublk must replay that write
and verify the full volume, including holes.

To test ordinary aligned writes that remove chunks, run
`--profile native-zero-cut`. The test writes zeroes with `pwrite`, not
discard or write-zeroes offload. It checks index shrink, flattening, and
cold ublk replay of the final acknowledged zero write. Use
`--expect-native-zero-refusal` only on the pre-fix module; that control
requires `EOPNOTSUPP` and does not count as recovery.

Run `--profile ordinary-native-refusal` to check a clean ordinary Pool's
read-only handoff. The profile seeds three radix leaves through ublk, then
checks every 4 KiB block across ublk reopen and native attach. It checks
the retained bytes of an overwritten span, holes, and a distinct empty
16 MiB volume. The driver must refuse a writable member FD, an unknown
name, a foreign Pool, or a filesystem target. After attach, the kernel
must hold the member with the caller FD closed, refuse upper writes, and
release the lower write exclusion after unload. The profile repeats the
ordinary attach, full read and unload 16 more times before the raw probes.

A cold boot with one surviving receipt witness must read the same data.
Other boots must refuse without modifying media: unfenced Linux write
opens, loss of all selectors, placement digest or generation reservation
damage, Pool root/VolumeRoot/radix map/sparse leaf/data damage, or an older
receipt paired with the intact newer root. The raw adapter must still
refuse to export the Pool member or either individual surviving label.
The profile does not cover ordinary native writes or checkpoint recovery.

Run `--profile ordinary-native-read` to seed and export an ordinary volume
through ublk, then time read-only `/dev/tidefs`. Each of three fresh boots
checks all 2,048 blocks and times 8,192 direct 4 KiB reads from each of a
4 KiB record and a 16 KiB record. A separate boot corrupts the selected
record's body outside the requested block, then corrupts its trailer.
Both direct reads must return `EIO` without copying data, and the same
attachment must read every block exactly after each restoration. The
member hash must match after unload. This isolates verification cost; it
does not compare against OpenZFS or measure cold media throughput.

Run `--profile ordinary-native-write` for the bounded write handback. The
fixture seeds a named 8 MiB ublk volume on a blank 64 MiB block member. It
requires native takeover to refuse an existing lower writer, then loads
with `ordinary_write=1` and drops the caller's member FD. The driver takes
a restricted Linux whole-device writer claim. Verify one aligned 4 KiB
overwrite and `fdatasync`, all 2,048 pages on live native block, and all
2,048 pages through ublk in a fresh boot. Use `--profile
ordinary-native-write-cut` for the same write but have the host kill QEMU
immediately after the flush marker, before unload. Both profiles use the
same ordinary member and format. `--expect-ordinary-native-write-refusal`
is a negative control for the non-writable path; it requires unchanged
member bytes and recovery of the predecessor. No arm demonstrates a
physical power cut or sustained native writes.

Use `--profile ordinary-native-write-repeat-cut` to flush four overwrites
on one attachment and read the complete volume through native block.
The host kills QEMU at the acknowledgment. A fresh guest opens the same
member through named ublk and compares all 2,048 blocks. This test does
not cut physical power or require the native writer to reclaim space.

Use `--profile ordinary-native-range` to time warm 4 KiB and 128 KiB
`O_DIRECT` reads at queue depth one on clean read-only `/dev/tidefs`.
The 8 MiB data volume contains 32 groups of two 64 KiB records and
adjacent holes. ublk writes and syncs the data before the timed boots.
Each boot compares all 2,048 blocks first, then verifies each timed
request, including reads spanning records and holes. The damage boot
corrupts the second backing record after admission; a 128 KiB read must
return `EIO` without changing the caller buffer. Restoring the record
must restore exact readback on the same live device. Each boot checks
that it left the member unchanged. Add `--ordinary-range-stock` with a
pre-range module to require its 4 KiB queue ceiling and skip the fault
case, which requires one 128 KiB block request. This is a local matched
comparison, not an OpenZFS or cold-read benchmark.

Use `--profile ordinary-ublk-scatter` to check the named ublk device
with a 128 KiB request crossing four independently synced allocations,
holes and a map-leaf boundary. The runner checks exact bytes in three
fresh timing boots. Then it corrupts an unrequested page in the fourth
allocation using the disposable backing image. The read must return
`EIO` without changing the caller's buffer. After restoration, a fresh
attach must return the original bytes and holes again.

Pass `--compare-ordinary-read-zvol --accel kvm --spl SPL --zfs ZFS
--zfs-userspace ROOT` instead of `--profile` to run the same warm workload
on native TideFS and an OpenZFS zvol. Both arms use the supplied kernel;
provide modules built for it. `ROOT` must hold matching `sbin/{zpool,zfs}`
and any ZFS libraries not supplied by the system in `lib/x86_64-linux-gnu`.
The runner needs `sfdisk` to create a disposable 128 MiB GPT partition for
OpenZFS. Each pair starts with fresh members, seeds the same volume data
and boots a read-only timing arm. It alternates order over three pairs,
checks both members stayed unchanged, and prints individual IOPS, p95,
medians and spreads. A successful runner exit means the data checks and
sampling completed, not that TideFS met the performance target.

Use `--profile ordinary-native-split` to write 160 large allocations in
one batch, then overwrite alternating pages in a second batch. The real
ublk export checks all 6,144 blocks, including holes, before releasing the
raw member. A fresh guest must read the same bytes from read-only
`/dev/tidefs`. A separate boot corrupts an overwritten page inside the
last still-referenced allocation: native attachment must reject the whole
body and expose no disk. After restoring that byte, a fresh guest must
read all blocks again. Each native boot checks that it left the member
unchanged. This is a read-only handoff check, not a write-throughput test.

Use `--profile ordinary-native-write-prefix` to reconstruct the prepared
append and first-selector states on separate copies of the cut image.
The fixture restores only the exact predecessor selector bytes. Native
writable attach must refuse both without changing the member; after
refusal the lower writer claim must be available again. In the next
step, ublk must read the predecessor if both normal selectors are old,
or the successor if the first normal selector points to the new birth.
This tests cold selection from precise media states, not a cut during
publication.

Use `--profile ordinary-native-write-error` to fail the witness-sector
write through QEMU's `blkdebug` filter. The guest must report the lower
write error, and the same open native disk must reject read, flush and
retry. The host then kills QEMU. The three selector copies must remain
unchanged despite the append, and ublk must read the predecessor from
the same member in a fresh boot. This tests lower I/O failure, not a
physical power cut.

To reproduce the native indexed-height refusal, run `--profile
native-height-refusal`. It seeds a shallow index through ublk, attempts
an in-capacity write past the old index span through the native block
device, and requires `EOPNOTSUPP`. It then checks all blocks and the
unchanged digest before and after reopening through ublk. This profile
is a negative baseline, not a passing product gate.

Use `--profile native-height-cut` to verify index growth. The native
writer checkpoints a write past the old index span. The fixture checks
all blocks, unloads the driver, and opens the exact grown root again.
It then cuts the VM after a second acknowledged write and verifies all
blocks through ublk. `--profile native-height-mixed-cut` also zeroes a
block in the old subtree in the same window that grows the index.

To cut before the native checkpoint, use `--profile
native-height-pending-cut` or `--profile native-height-mixed-pending-cut`.
The cold boot requires a pending intent, replays it through ublk, and
reopens the recovered digest through read-only native block. Both carriers
must return the full expected volume.

To interrupt the next boot during replay, add `--height-recut before` or
`--height-recut after` to either pending-cut profile. The test-only shim
matches the replay of the exact native takeover root. The `before` cut
stops just before the first selector write; the `after` cut stops after
both writes, a successful member `fdatasync`, and exact readback. A third
boot must replay the pending intent or open the already sealed successor,
respectively. This tests VM loss, not physical power loss.

The ordinary native handoff and repeated ext4 reuse profiles require an
unheld full inventory where they assert a checkpoint. A plain span seal,
held workspace, or selected delta does not satisfy that witness. These
checks classify the tip only; the booted consumer still tests replay.
