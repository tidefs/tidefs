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

For the actual bench procedure, use the [physical power-loss test](PHYSICAL.md).
The same fixture can be rehearsed on an emulated NVMe device.

## Run just the mounted recovery test

Run in an authorized Linux test environment with QEMU TCG, Python 3.11+,
`cpio`, `gzip`, `readelf`, `mkfs.ext4`, a C toolchain, and a trusted x86-64 kernel with
ext4, FUSE, virtio-blk, io_uring and support for the supplied ublk module.
Set `CLI` to the installed `tidefsUblkRuntime` binary for a package check,
or build it from the same checkout with `--features block-volume` for a
development check. The runner stages the executable, its recorded ELF
interpreter and libraries without patching the binary. Supply static
BusyBox and the matching uncompressed `ublk_drv.ko`, or pass `builtin`
if ublk is compiled into the guest kernel. The command does not need host
root, mount host media, or load a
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
4. Copy the recovered file and volume members. Mount the file copy read-only
   with FUSE and attach the volume copy to a real read-only ublk device. For
   each, read the expected data, persist a single changed byte in its live
   frame, and read again on the same descriptor (using `O_DIRECT` for ublk).
   The second read must fail with `EIO` and leave the destination buffer
   unchanged. A fresh read-only and a fresh writable FUSE mount must both
   refuse with `DigestMismatch`; so must a fresh writable ublk attachment.
   The refusals must leave no mount or device and must not change the damaged
   copies or the original members.

Retain console logs, both post-cut raw images and the SHA-256 list. The run
on `8b0560b` in the Proxmox Linux development guest retained them under
`~/build/native7/m2-power.D4ztmT/run`. QEMU used `cache=none` at the virtual
block boundary. This covers abrupt loss of the nested machine and a
persisted torn descriptor, not power removal from the Proxmox host or a
physical drive. The recovery test alone does not check proof/circuit correspondence, install
the supplied executable, or qualify a complete release.

## Standalone named ublk: live space reuse and cold recovery

Run the mounted recovery command above on a Linux host with KVM and add
`--ordinary-ublk-reuse`. The fixture creates a 16 MiB raw member. Without
mounting FUSE, it syncs 4,096 direct overwrites and allocates a previously
empty block after write 3,072 through the original ublk descriptor. The
host kills QEMU while the descriptor remains open and checks that both raw
selectors name a checkpoint inventory. A fresh guest verifies the live bytes
and guard, then rolls back the snapshot and verifies its bytes and holes.

Add `--reuse-mirror-readmission` to cut a two-member mirror after one member
installs a new inventory. The harness independently checks the mixed epochs.
Before resuming writes, a fresh guest mounts the Pool through the normal FUSE
owner, takes one member offline and readmits it, then exports the Pool. The
next guest checks the acknowledged bytes, guard, and holes through ublk, then
closes cleanly. The resumed workload must reach 4,096 acknowledged writes and
advance both inventories before the final cold verification and snapshot rollback.

### Check what the raw selectors name

For settled cuts, compare both full `TFRAWSEL` records on each member.
Read `TFRAWDES` at the selected offset **relative to that member**.
Match its generation and stored digest to the selector. A zero length at
byte 72 means an ordinary span seal. The reuse and sustained survivor
checks require an advanced generation and a nonempty inventory within
the member. The cold owner must still authenticate the bytes. A selected
inventory alone does not measure space returned.

Replaying the host check on both members of each saved pair gave:

| Member images | Generation | Inventory bytes per member | Inventory check |
| --- | ---: | ---: | --- |
| 64 MiB refused overwrite cut | 8 | 0 | Reject |
| [160 MiB file grant after export](../local-volume-snapshot-identity/README.md#spend-a-grant-across-the-mounted-mirror-scan-limit) | 20 | 0 | Reject |
| 16 MiB sustained cut | 41 | 12,299 | Pass |

The old check accepted all three. `concurrent-refusal` still checks the
acknowledged prefix on a fresh boot even if the last descriptor was a
seal. Cuts between the two selector writes have separate expectations.

## Native read-only block: clean handoff after an ordinary checkpoint

On a Linux KVM host, add `--ordinary-native-checkpoint BLOCK_KO` to the
recovery command above. Use the native block module from the same package
as the CLI and kernel. The fixture syncs 4,096 overwrites through standalone
ublk on a 16 MiB member, closes the owner, and checks that both selectors
point to a Store inventory. On separate boots from copies of that export,
ublk and native block each compare all 2,048 pages of the live volume,
including the holes. The native reader holds the lower device after the
caller closes its FD, releases it at unload, and leaves the image unchanged.

The fixture also changes one byte in the selected inventory on a disposable
copy. The module must refuse before registering a disk, leave the altered
image unchanged, and release the lower device. Use
`--expect-native-checkpoint-refusal` with the old module to reproduce its
refusal of the clean image. This is not a native write or power-cut test.

## Mounted ublk: a serving queue fails with a block descriptor open

Use the installed `tidefsctl` on a Linux KVM host. Supply an unused
`ARTIFACTS` path, static BusyBox, and a guest kernel and matching ublk
module from the same build. This test needs `DEL_DEV_ASYNC` for the fixed
path. The verified guest kernel is Linux `7.0.0-44-generic`.

```sh
python3 validation/power-cut/run.py "$CLI" "$KERNEL" "$BUSYBOX" "$UBLK_KO" "$ARTIFACTS" --ordinary-ublk-queue-loss check
```

The first boot syncs a FUSE guard and a direct block write on one raw
member. A healthy export must refuse the open block descriptor. The
fixture then fails the serving thread's data-queue poll with `EIO` without
interfering with the ublk control commands. With the original descriptor
still open, attach and export must report the carrier failure, the Pool
must stay `ACTIVE`, and the descriptor must not return payload or accept
writes. Only then does the test close the descriptor and check that the
slot disappears. The second boot checks the guard and all 8 MiB of the
volume, then detaches and exports cleanly.

With the old installed build `6649670b`, use `baseline` instead of `check`
to reproduce the synchronous kernel delete wait and named detach timeout.
Retain both consoles for the fixed run. This tests a fatal userspace
queue error and cold reopen, not physical power loss or throughput.

Use `stop-check` to hold the safe-stop worker from a real named `volume
detach` while the data poll fails. After the worker resumes, detach and
export must fail while the original descriptor stays open. The slot must
disappear once that descriptor closes. The next boot repeats the exact
checks on the synced FUSE file and all 8 MiB of the volume. Use `stop-baseline` on the
installed `d63a3f7a8` control to observe the slot left behind.

Both fault cases and both cold reopens passed on Linux `7.0.0-44-generic`
with the exact installed `8d142fe96` package.

| Evidence | SHA-256 or NAR hash |
| --- | --- |
| Landed source archive | `8e535a28c5187ef51faa0bc4d92c0c71da07df293eadf8b71edf068602d5ed9f` |
| Landed installed CLI | `30e05c5b50e4bb241d2b602caa0698340b27d4ca00703b623331177eeb8e132d` |
| Landed package NAR | `sha256-C+WS2ugFFzsvTrtaSDdHTN1JIP0xG7angr+FYBz90+Q=` |
| Control with detach in progress | `331cd2a793720e1f5f71278cd3b4aada2a80f3d06e4461ec86ed08b89337096f` |
| Landed with detach in progress | `1c1bcdee603807717d61781a6ded5d6d3efc66bd7ce51fee00a5b6270e7daa1d` |
| Landed cold recovery after detach failure | `8b4fde1e4f188fa782a3cefbecf236014ebb28a9c85a4905a9a9ea458f8bf513` |
| Landed queue loss with no detach in progress | `8386d1bece53f7cf9bca3a7d5dfefb8429d1829de7359557a367eb5d67c32854` |
| Landed cold recovery with no detach in progress | `00f8582e10616c8bad2792f1003f9e26ea9165b00542485b9885a3d7992e1f01` |

## FUSE and named ublk: sustained space reuse and cold recovery

```sh
python3 validation/power-cut/run.py "$CLI" "$KERNEL" "$BUSYBOX" "$UBLK_KO" "$ARTIFACTS" --mixed-sustained long
```

The long profile uses one 16 MiB raw member for 65,536 synced 4 KiB
overwrites through the original ublk attachment and 8,192 through the
original FUSE file descriptor. Use `--mixed-sustained short` for 12,288 block
and 1,536 file overwrites. Add `--mixed-sustained-mirror` to either profile
to use two 16 MiB raw members without the singleton scrub option. At block write 8,192,
the consumer also allocates a previously empty block and checks that the
original clone still reads zero there. QEMU is killed after the final
acknowledgement with the file, volume and clone descriptors still open.
The host checks that both selector copies on each member name the same
[inventory](#check-what-the-raw-selectors-name). A fresh guest
verifies live bytes, the clone, and the saved file, then exports, rolls
back the volume snapshot and verifies its bytes and hole. This checks
reuse for a fixed working set under guest loss, not near-full replacement,
physical power loss or OpenZFS throughput.

### Cut before readback with two writers on one mirror

```sh
python3 validation/power-cut/run.py "$CLI" "$KERNEL" "$BUSYBOX" "$UBLK_KO" "$ARTIFACTS" \
  --mixed-sustained concurrent --mixed-sustained-mirror
```

Use this case when changing shared Pool publication. The short and long
controls alternate file and volume writes in one loop and read the results
before the cut. Here two threads run the short trace independently, each
with one outstanding write and `fsync`. They keep the same file, volume
and clone descriptors open. The volume writer still checks the extra
allocation at page 48 and the clone's hole midway through the run.

The host requires `M2:mixed-concurrent-ack 12289 1536 synced overlap=N`.
The first count includes the extra allocation. `N` counts ordinary volume
overwrite intervals in which the consumer observed the file sync count
advance. Zero fails the test. This checks concurrent client progress, not
parallel device service or fairness. The consumer signals after both
writers finish, before final readback or close. The console records the
host delay from reading the complete marker to sending `SIGKILL`, not
the delay from the guest's last sync to loss of power.

The fresh guest also checks the file length and every untouched page of
the live volume and clone. The [matched performance comparison](../../docs/design/adaptive-storage.md#compare-file-and-volume-sync-on-the-same-mirror)
needs a separate clean run with per-writer timing and export costs.

#### Volume overwrite refused before the cut on 64 MiB members

**No cut or recovery result.** On the installed default Nix CLI from
`0c2830283efd52e0237658fe47d61e8f50f6d1a7`, the concurrent writer got
`ENOSPC` from `pwrite` on `/dev/ublkb0`. Linux reported sector 88
(4 KiB page 11), one of the 32 pages synced before the snapshots.
The guest exited 1 without the joint acknowledgement. Neither member
had been removed or damaged. The last visible completed FLUSH had audit
sequence 875. That sequence is not an application write count.

To repeat the same geometry, add `--mixed-sustained-mirror-64m` to the
concurrent mirror command above. It preallocates each new raw image
instead of sparsely truncating it to 16 MiB. The 1 MiB volume, clone,
snapshots and both sync streams are unchanged. The original run used Linux
`7.0.0-44-generic`, QEMU 8.2.2, KVM, two vCPUs, 1 GiB RAM and `cache=none`.
The outer VM still had 30 GiB free. That does not establish available
space inside the Pool.
Keep this failure separate from the [clean runs on 256 MiB partitions](../sustained-mirror-zvol/README.md#three-matched-mixed-trials-on-0c2830283).

| Evidence | SHA-256 |
| --- | --- |
| Installed CLI | `129974bb2b16dbd9bd5aca571f0c064accffae063e15467f67f0be7030c23f28` |
| Failed write console | `b97e7bf25a5c68f35186b0467a782d156a20c94d5e79546bfc55d21c91cf2562` |

#### Cold reopen after a refused file or volume overwrite

```sh
python3 validation/power-cut/run.py "$CLI" "$KERNEL" "$BUSYBOX" "$UBLK_KO" "$ARTIFACTS" \
  --mixed-sustained concurrent-refusal --mixed-sustained-mirror --mixed-sustained-mirror-64m
```

Use this separate profile to test recovery after an early overwrite
refusal. It accepts only `ENOSPC` from `pwrite` before the extra allocation,
not a short write or a failed sync. Both writers finish any in-flight call
before reporting the exact acknowledged counts and which carrier refused.
After the guest cut, a new boot must verify both live prefixes, the saved
file and the clone, then export, roll back and verify the restored volume,
clone and live file before the final export. This does not pass the full
concurrent workload, which still requires both writers to finish.

On the `ae0f63423` release-mode `tidefsctl` built from source with
`block-volume`, the full workload again stopped at `pwrite` with
`ENOSPC` and did not reach the crash marker. A fresh diagnostic pair
refused a volume overwrite after 946 volume and 1,055 file syncs. Both
copies of the inventory selector on each member agreed at epoch 8.
The host killed QEMU with the data descriptors still open. The next
guest verified the live prefixes, saved file and clone and exported
the Pool. Offline rollback still returned `ENOSPC`, so the diagnostic
did not reach its post-rollback check. This was guest loss with
`cache=none`, not physical power loss or a packaged-build result.

| `ae0f63423` evidence | SHA-256 |
| --- | --- |
| Release-mode CLI | `8d5840fa8796c4c749b0772180516616d2ad6f4fec5405a51cedd505f7622250` |
| Full concurrent write console | `6ecbebc59b581aea2e1688f01ba8bf769d039f0f478faa14e5ca65624ca7290b` |
| Diagnostic cut console | `970603f76016ba22ebec6d7488be7178b000de347d0f4dea51a53710baf3e10d` |
| Diagnostic cold console | `00583ac8d7c7d54f979f44e9567c3f082e67d55c5709d88a22916e4801cfbc23` |

A trace on the exported diagnostic pair found 3,000 prior/current Pool
roots and receipts per member. The 1,024-root scan skipped inventory
planning before rollback. The offline path now permits 4,096 births
without raising the serving limit or reducing the recovery reserve.
On a fresh copy of those exact images, a development build of the new
offline command restored the saved volume. The original guest executable
verified both live prefixes before rollback, then the restored volume,
clone and live file after rollback, with both exports succeeding. The
cold console SHA-256 was
`b7ce0124762f93acec002d8fde9eabaf4235b67ed29712e60959b13ae5bf52f7`.
This verifies the previously refused volume pair, not every possible
history or completion of the full mixed overwrite workload.

The signed default install from `tidefs/tidefs@203c9726398109e7f05b2b6946a6f4f5c3c85c12`
passed a fresh 64 MiB raw mirror run with the packaged `7.3.8` kernel and
built-in ublk. The file writer hit `ENOSPC` on `pwrite` after 1,034 file
syncs and 1,011 volume syncs. Both copies of each member's inventory selector
agreed at epoch 8. The host killed QEMU while the descriptors remained open.
The next guest verified both live prefixes, the saved file, and the clone.
It exported, rolled back the volume offline, then verified the restored
volume, unchanged clone and live file before the final clean export.
The [same signed receiver](../offline-transfer/README.md#same-build-election-sync-and-tight-mirror-recovery)
also passed the local install gates and clustered FUSE pending-sync checks.
This verifies recovery after refusal, not completion of the full workload
or physical power-loss durability.

Run log SHA-256:
`a4b94bc35ef0065be85aa9f84ae8cd0a018b5d08d471b900285192343c5b3cbb`.

**After the wider two-path FLUSH change, full pressure still fails.** The
signed default install from `tidefs/tidefs@ce405c21b34a22226baa6fd716a280d2e733fe56`
ran the same full concurrent workload on two fresh 64 MiB raw members
with packaged Linux `7.3.8` and built-in ublk. The file writer hit `ENOSPC`
on `pwrite` before the required 12,289 volume and 1,536 file syncs. The
full workload never reached its VM cut point.

<a id="append-headroom-after-full-mirror-refusal"></a>

**After that shutdown, only 40,558 bytes above reserve remained on each
member.** Read-only inspection verified both identity-bound selector copies,
seven sealed spans, sequential framed records and their production digests
through the zero terminator on both original members. The image hashes were
unchanged. Both members agreed: 2,120,302 contiguous bytes remained after
reserving space for the terminator, of which 2,079,744 bytes were the Store's
metadata and recovery reserve. The 40,558 bytes are an upper bound before
charging new receipts, generation markers, and the next write.

Neither member selected a compact inventory: generation 8 selected an
ordinary sealed-span descriptor, not a reclaimed append window. The
records up to the terminator included 18,590,485 framed bytes of Pool
roots and placement receipts per member. That total includes history;
it is not live or reclaimable bytes. This is a post-shutdown observation,
not the first live admission decision. It does not show which charge failed
or which old ranges could have been reused. The checked `PublicationBudget`,
`ReclaimRunway` and `RawReclaimInventory` models do not supply those runtime
facts. Inspection log SHA-256:
`5c3cd423e79fbfba37bbbdf6a0d0a9ae824727aa9adc6100135e5b13faa01fcf`.
Rocq log SHA-256:
`a5a10ab8fc717c9a8359e8115ceb49946ac7c4b7185a9f1ebfe69146454addd1`.

On another fresh mirror, the refusal arm recorded 1,056 successful file
syncs and 888 successful volume syncs before stopping on file `pwrite`
`ENOSPC`. Both members' inventory selector copies agreed at epoch 8.
After a whole-VM cut with both descriptors open, a fresh guest verified
both synced prefixes, the saved file and the clone. The guest exported,
rolled back the volume offline, then verified the restored volume, the
unchanged clone and the live file before the final clean export.

Rocq checked the wider two-path FLUSH, pinned per-member charge and
acknowledged-pattern models. These do not prove that the pool has reusable
space under simultaneous mounted writes or that a physical device honors
its barriers. See the [same signed receiver](../offline-transfer/README.md#same-build-local-gates-and-tight-mirror-pressure).

| Evidence | SHA-256 |
| --- | --- |
| Full workload writer console | `24fff1c0066e60a16bd22a29f8d8800269d3e6455ddf9608a4842e97f4538be8` |
| Refusal and cold rollback run | `d0cdc6cad688dca29f5833c6eb812d05c9859f67102714db8cf1ca1c510ea061` |
| Rocq checks | `9032b448bfcc16e1b60fc7eee9c140a8f6238d3d94160e4b317328883b8221dc` |

<a id="tight-mirror-after-detached-mirror-edits"></a>

**After detached mirror edit reads, full pressure still fails.** On the
[signed default install of `76cb3a726`](../offline-transfer/README.md#local-recovery-on-signed-76cb3a726),
the unchanged full workload again hit file `pwrite` `ENOSPC` on two 64 MiB
members before the cut marker. The singleton named-pack reuse change does
not cover this mirror.

The separate refusal arm reached 1,112 file and 647 volume syncs before
file `pwrite` refused. Both copies on both members agreed at selector
generation 8. The harness killed QEMU with both writers still open. A
fresh guest verified both synced prefixes, the saved file and the clone,
exported, rolled back the live volume offline, then verified the restored
volume and unchanged clone and live file before the final clean export.
The checked stale-plan and per-member charge models do not establish
that reuse will fund the sustained workload.

| Evidence | SHA-256 |
| --- | --- |
| Full workload writer console | `7174d0b902cd4bee49960f2001bc892fd4809ce35026806f5353ae7a8051ba75` |
| Refusal and cold rollback run | `5ceeef78089ecc31538c0adf3b272248baddae1151c00d55bd30cae2edd33c86` |
| Rocq checks for the mixed run | `adc3a0885060785fc27458b98c0a2044024edd4040974412319fe889f9f1095f` |
| Independent mirror edit and named-pack model checks | `47c3c29e309fe47d28ed21564ad8d1a1199d1fce6455200bb56f7cde27cd1e52` |

**Earlier runs on `0c2830283`: both recovered their last synced bytes;
neither finished the workload.** Two fresh 64 MiB pairs used the
[same installed CLI and guest](#volume-overwrite-refused-before-the-cut-on-64-mib-members).
A private diagnostic changed the consumer, not TideFS. In one run the
file writer got `ENOSPC`. In the other the block writer got it, and
volume rollback also ran out of space after a successful export.

| Refused `pwrite` | File syncs | Volume syncs | Refused key | Recovered key at that offset | Receipt generation on both members |
| --- | ---: | ---: | ---: | ---: | ---: |
| FUSE page 0 | 1,067 | 889 | 132139 | 132138 | 2,969 |
| ublk page 10 | 1,064 | 906 | 66442 | 66410 | 2,979 |

Count only overwrites whose `fsync` returned success. On `pwrite`
returning `ENOSPC`, signal both writers to stop, finish any operation
already underway and join the file thread. Record both counts and the
refused page and pattern key. Keep the descriptors open until the host
kills QEMU on that marker. Neither run reached the extra allocation at
page 48. A short write or failed sync would invalidate this check.

On fresh copies, replay the counts into the expected patterns, not the
Pool. Volume overwrite `i` writes key `65536 + i` to page `i % 32`;
file overwrite `i` writes key `131072 + i` to page zero, starting at
`i = 0`. Both cold boots verified the live 4 KiB file, its saved bytes,
and all 256 pages of each 1 MiB volume and clone before export.

After the file refusal, rollback restored all 256 saved volume pages
and the second export succeeded. After the block refusal, offline
`snapshot rollback` reported `no space left on device`. A new guest
using copies taken **after that failed rollback** verified the same
live data, saved file and clone again. Export succeeded and rollback
failed again. The clone check does not establish that the saved volume
can be restored. The different receipt generations do not identify
which allocation failed.

| Evidence | SHA-256 |
| --- | --- |
| Diagnostic consumer source | `bceaaef5e346f8c1f72b5bde5d2b0ac579e07ea7f6738725169026b01c1ce4ff` |
| File refusal: write console | `a9d3a95c19a5e193ab6178cceb1dbf222a842dee242677b301369963815a2105` |
| File refusal: cold console | `1135678caecc91bd4a0c7891d8dba30d29f148e82fb87d9442c0b3bd4c968478` |
| Block refusal: write console | `0beac5820ca37be25b2fccaaf91b1cdabaacbcc7425c8ca1932d112be0677e89` |
| Block refusal: cold console | `c7f26d2f02f63f5e9fd4c7019e699b35ed92520cb4db34c1d6b7cb98c0ce35fb` |
| Reopen after failed rollback | `47c06916a55693e46a2a7329e2ea4eb0ec512fc83bb52d65007346cae7a89f32` |

#### Which charge the tight mirror refused

**The second publisher ran out of checkpoint workspace before the raw
append tail ran out of credit.** The unmodified release CLI at
`tidefs/tidefs@6a5f2ab4d` reproduced `pwrite` returning `ENOSPC` on the
same 64 MiB pair. The full workload did not reach its crash marker.

A private build at that revision logged only on refusal. On two fresh
pairs, the FUSE writer tried to reserve 7,768 bytes for its first dirty
claim while the ublk writer held 11,940 bytes. No file grant was being
converted. The raw append credit was 39,302 and 61,580 bytes, respectively.
The Pool admitted neither attempt: the tighter two-publisher checkpoint
limit returned zero in both cases. In both runs, reclaim was due but the
mounted mutation was not quiescent and a peer still held its claim. The
filesystem had 6,888 and 6,900 queued entries, respectively. Queue depth
does not show how much space can be returned. These observations locate
the refusing check, not why earlier inventory work did not finish.

In the refusal arm, QEMU was killed after 518 volume and 1,148 file syncs
with both descriptors open. Both members selected inventory generation 8.
A separate boot verified both acknowledged prefixes, the saved file and
the clone, exported, rolled back the volume offline, then verified the
restored state and exported again. This is not completion of the full
workload, a timing result, or evidence that either reserve can be reduced.

| Evidence | SHA-256 |
| --- | --- |
| Unmodified release CLI | `4cfc9fa8c47a0b9e082fabd2efa8c299d835283ee19d921b84e330b4acdfb62b` |
| Unmodified writer console | `109fbef156f3e05091087a822ddbbf4e20a1c4ec71c50ccd35fac3e25109b8ae` |
| Diagnostic CLI | `1d38e8047651e409439e8544c9a970980e85fe1e46c8ef551d63534c8eb6c6ca` |
| Diagnostic full workload console | `3670d0882d39626abf3a3911884bc0d78510da17719fe47eb04b91e037506b01` |
| Diagnostic refusal console | `99411eb5c23204b0a2732ed0aa6062f432345827265830ceb3cd3310a3afb43f` |
| Refusal cold boot console | `431845707ed1cd12c33c5e02e800d916bf93d0620f74b6f43fb031e2e14fef6d` |

#### Why the tight mirror missed its clean reclaim turn

A private trace on `tidefs/tidefs@919f64260` found a clean mounted turn
with no peer claim and 31,118,782 bytes of append credit. Reclaim had
finished its file protection scan and submitted 1,021 candidates. The
first member already had 1,437 canonical roots and 1,437 receipts, above
the online limit of 1,024 for either list. The Pool returned no credit.
The next five captured clean attempts hit the same limit. The refusal
arm still recovered both acknowledged prefixes and completed rollback.

A second private build used the offline 4,096-root limit for this mirror
scan. It changed no writer claim, reserve, media size or selector rule.
Its first inventory installed at Pool generation 1,451, retired 1,023
queued entries and raised append credit from 30,856,859 to 60,014,951
bytes on the same mounted Pool. Both writers then finished: 12,289 volume
and 1,536 file syncs, with 650 overlapping file syncs. After the whole-VM
cut, both members had inventory generation 13. A separate boot verified
the live file and volume, saved file and clone, then checked rollback and
exported cleanly.

The wider scan is not shipped. The result isolates a missed inventory
handoff and shows physical append reuse, not an acceptable scan latency,
an OpenZFS comparison or a named-pack reclamation test.

| Evidence | SHA-256 |
| --- | --- |
| Trace-only release CLI | `0096cf7f832a9235faa27ad895faad1a1332782b1f79c9d443ab734a32585f6b` |
| Trace-only writer console | `ca1c99a6cf0f98d89a795dd18e8cf5fd85514944cb584b0619b0f0f1dabce3a4` |
| Wider-scan release CLI | `b532ea3efc29338734a79cd43c042bd44b578d0cc9a19b89c49e31a099489b5a` |
| Wider-scan writer console | `b45d3310bffd71b14254df9097e37f3773a84f853a47e52cffcb5cd3f768e418` |
| Wider-scan cold console | `73a49ec63cffb3d9eb0442dcf176284bf6ccead69e50ef7dd2b1ba53e9f027a0` |

#### Bounded inventory handoff on the tight mirror

The mounted Pool checks both members' retained canonical roots and
receipts, not the lifetime Pool generation. It can start the existing
scan at 896 births without waiting for byte pressure. A failed early scan
needs 32 more births in the same inventory and roster. The scan still
stops at 1,024 births per history. An outstanding writer claim or an
unrepaired Store selector does not grant an early turn. Both plans must
fit before an early selection starts; the existing placement, reserve
and selector rules still apply. `RawCheckpointRetry.v` checks the bound
and retry rule; `RawCheckpointActivation.v` checks the selector repair
gate under exact-copy and barrier assumptions.

The release CLI built from `tidefs/tidefs@81f11d75e` completed 12,289
volume and 1,536 file syncs on two 64 MiB members, including the new
volume allocation and 627 file syncs observed during volume overwrites.
The original writer descriptors stayed open. Both members reached
inventory generation 20. After QEMU was killed, a separate boot verified
the live file and volume, the saved file and clone, then verified rollback
and exported cleanly.

Run the same `--mixed-sustained concurrent --mixed-sustained-mirror
--mixed-sustained-mirror-64m` test with `--mixed-sustained-inventory-cut
before` or `first` to cut during the first inventory handoff. The before
cut left both members at `2/2`; the first-sync cut left member A at `2/3`
and member B at `2/2`. Each cold boot verified the two acknowledged
streams (810 total syncs), allowing either whole value of the one
in-flight page. Both verified snapshots, rollback and export. These are
local FUSE/ublk crash tests, not timed OpenZFS or named-pack acceptance.

| Evidence | SHA-256 |
| --- | --- |
| Release CLI | `313cfd6351eedcd55af6b24e2c3330b090128f2158a24904f179f0da23ca9c12` |
| Full run writer console | `45f1a3e68f76e0cb713c8b6a8cc75851e4c5a6f373a3a77cac020a42c30ee317` |
| Full run cold console | `2849b732dc36ee01a7960eed7cfb06ef37de5aaecf13b97356bc7ef2a08fea9d` |
| Before-first-write cold console | `4d92b46eb6c146a0149b56065ef801f19b02053d85bf76cec6396aa3e48a1626` |
| After-first-sync cold console | `30a06eadb2c12eb1c4bf092cf22bab0052ee0db1a7ccd932ab82be562ac44647` |

##### Independent signed repeat on two 64 MiB members

The [disconnected receiver on `tidefs/tidefs@37a6ebc6`](../offline-transfer/README.md#signed-receiver-with-early-mirror-inventory-handoff)
repeated all three cuts on installed Linux 7.3.8, with fresh media for
each arm and the original readiness deadline. The full run completed
12,289 volume and 1,536 file syncs, including 808 file syncs observed
during volume overwrites. Both members selected inventory generation 19
before the whole-VM cut with both writer descriptors open.

| Cut | Member A selectors | Member B selectors | Acknowledged syncs before the cut |
| --- | --- | --- | ---: |
| Before the first selector write | 2/2 | 2/2 | 812 |
| After the first selector sync | 2/3 | 2/2 | 810 |

Both interrupted handoffs recovered the acknowledged prefix, allowing
only the old or the complete new value of the one in-flight page. All
three cold boots verified the live and retained data, volume rollback,
and clean export. This verifies local recovery on the combined signed
build, not throughput, physical power loss, or independent failure domains.

| Evidence | SHA-256 |
| --- | --- |
| Full run and cold recovery | `0e37b8258b1aba576d819bb3f098f6b1f35781c16661ad997c5996decbff0aa4` |
| Before-first-write cut and cold recovery | `1489a19a2900313fd53836dbddfc7c2c33f6819b11fe2583c6aa99f990e74504` |
| After-first-sync cut and cold recovery | `00862f6ee12ec6d651c7906bec98bba89c2b6e8bf62833372e5539450397cd62` |

##### Exact reclaim-page split on a signed receiver

A disconnected receiver on `tidefs/tidefs@0fbbd8279a31294c41c88012c610487ecd07dd03`
with packaged Linux 7.3.8 repeated the `first` cut on December 14, 2026.
The fresh guest recovered the exact acknowledged FUSE and ublk prefix
(809 syncs, one more issued), then checked the live data, saved file,
volume clone and rollback. This run copied the two stopped member images
before the cold boot so recovery could not change the evidence.

Read-only inspection verified the identity-bound selector and descriptor
on each member and the selected inventory digest on A. The selectors
were `2/3` on A and `2/2` on B. A's inventory omitted both object slots
for 1,490 immutable root-filesystem reclaim pages. For each page the
peer's current page and receipt frames passed the record digests, the
receipt bound both members and the full page digest, and the digest of
its complete encoding matched A's selected omission. For example, page
`0055f75494558f3e0a5f26859c11d3dd5c8a15538bae6d68dcdc50167c08eeab`
retained receipt generation 9,626 on B.

This establishes the split on the mounted carrier in one member order.
It does not test requesting the same page, a cut during recreation, or
whether a stale retirement can affect the new birth.

| Evidence | SHA-256 |
| --- | --- |
| Signed CLI | `4df7a8e9bb0a18ad41adfe62b2ca1a2ac54547b46d60120b51b20d7cdb87aa4b` |
| Cut and cold recovery | `bff9da4bbcae414e75d3d3eb2a9953eaf280d787f69b31abd9c14bcee9aa08c2` |
| Read-only page and receipt inspection | `b661ee519d0a79a30cba2cd0c366cec2c26bc1e82685929558ac7ab428b3f165` |

###### Signed first inventory cut in both member orders

On the exact QA-signed `tidefs/tidefs@fab4ade97` installation, both
fresh 64 MiB mirrors stopped after one member synced and read back its
first inventory selector, before its mate and the peer selected it.
The read-only inspector used copies taken before cold recovery. It
verified the selected inventory and the full surviving page and receipt
for each split pair.

| First member | Selectors on A | Selectors on B | Acknowledged / issued | Exact split reclaim pages |
| --- | --- | --- | --- | --- |
| A | 2/3 | 2/2 | 796 / 797 | 1,402 |
| B | 2/2 | 2/3 | 808 / 809 | 1,488 |

Each cold boot verified the exact acknowledged FUSE and ublk prefix,
the one in-flight operation's allowed outcome, the retained file and
volume clone, and volume rollback. This qualifies both orientations of
the first cut, not a second cut while recreating a specific page or a
reservation held from the first retirement through recreation.

| Evidence | SHA-256 |
| --- | --- |
| Signed manifest | `d5b71a9ef08c2b2461f54c1e9e385a0526a1e5916db4362c378e76d1dd8a2ed1` |
| A-first cut and cold recovery | `d04c4ab2267f0549df2670041e4b764839e87ce8bfca45ac76537bf980a8f61f` |
| A-first stopped-pair inspection | `cac7fca850524ceebc52d15476f6f45039bbc856e768dc701099f86312789b1e` |
| B-first cut and cold recovery | `cfe41a95bf908366a57f516cc1dfc981ba1cc1e329f67619fd50617ceb8ce57c` |
| B-first stopped-pair inspection | `752709d418a94811b69336ffe41426deba949ec74485fca2f5eb2e296915da16` |

###### Mounted cold retry after a cut recreating the same page

The first-selector cuts above both contained the same five-entry reclaim
page, with different surviving receipt generations. A private typed
PoolRuntime probe on `tidefs/tidefs@fab4ade97` copied those images and
stopped a second time during recreation of that exact page. It retained
each stopped image before retry. Directly retrying the typed queue update
preserved the predecessor and verified the new page and receipt on both
members in all eight cases. The wrapper's final relative-path hash check
failed after the probes ran; the same manifest verified from its own
working directory, and the original stopped images remained unchanged.

The signed `fab4ade97` CLI and packaged Linux 7.3.8 then cold-mounted
fresh copies of those images. Both member orders verified the exact
acknowledged FUSE and ublk prefix (796 or 808 operations). Their next
mounted sync behaved differently from the direct typed retry:

| Second cut | Mounted retry in both member orders |
| --- | --- |
| First selector on the peer completing the original omission | The next write synced. Clean export and a second cold boot verified the new prefix and saved file. |
| New page body only | `EIO`: background mirror checkpoint fenced on the receiptless record. |
| New page and receipt | `EIO`: the checkpoint could not authenticate the absent peer for this newer birth. |
| Full page and index prepare on one member | Same `EIO`; the new queue was not selected. |

The second cut came from the typed probe, not the mounted workload. The
cold import and retry use the mounted carriers. Strict readers must
continue refusing incomplete pairs. The checkpoint must not consume an
old omission or credit freed space from a new unpublished birth without
its own evidence. This does not qualify funding across the first split,
physical power loss or a stale-omission test against a released new birth.

| Evidence | SHA-256 |
| --- | --- |
| Typed probe (eight retry cases) | `36f40723325dfaf1c8d6ec491ea0d475cc36acd632fb95e7bb0a48e8dff76447` |
| Signed cold recovery and next mounted sync | `3068927798199778a23bfb49691c44c7a45608c4c6bcd1d4a841f1c1e9486dda` |

A separate Pool probe at `tidefs/tidefs@31c72e5b6` reopened fresh writable
copies of the stopped images for each attempt. A normal Pool barrier
repaired A's selector mate without retiring the pair on B. The strict
read still refused the missing target receipt. Both the single immutable
ensure and the canonical publication batch refused the same page bytes
before changing either append frontier or starting the root write.
The ordinary mutable put took a different path: it installed receipt
12,295 without first selecting a peer inventory that omitted receipt
9,626. Its immediate strict read returned the requested bytes. This
was a Pool-level probe on mounted-cut media, not a second VM cut or a
successful mounted queue publication. Probe log SHA-256:
`ace85ebc370e3d49448b2d5f08305176ba7fe47f2e5f539b6f81a2d2251946cb`.

From `tidefs/tidefs@c0e48f723`, the ordinary put also refuses this
split before appending. The strict read still refuses a missing target.

The peer-completion change in `tidefs/tidefs@c90b84609` verifies the
selected omission against the surviving full receipt and payload. The
queue publisher checks the current selected graph and holds, then quotes
a successor window that preserves existing append promises before Pool
selects the peer inventory. Only then can dependency staging recreate
the page. It does not prune unrelated nomination history.

On writable copies of the stopped images, ordinary inventory planning
could not retire just the one page. With an explicit successor-space
requirement, it could. Pool refused a 60 MiB requirement without moving
either append frontier or removing the peer receipt. It finished with an
8 MiB requirement. After a cold open, strict read verified absence;
immutable staging allocated a newer receipt, and Pool refused to apply
the previous retirement to it. A separate PoolRuntime run used the real
queue publisher to request the same page. After a cold open, the new
receipt and selected index matched, and the filesystem root was unchanged.
The focused regression covers both member orders on regular-file raw
members. Neither test cuts the running carrier a second time or proves
space was reserved from the first omission through both cuts.

| Evidence | SHA-256 |
| --- | --- |
| Peer completion and reopen | `68b0bd02253361c282828f52917840375fe93157b840c093292db3addab65b1c` |
| PoolRuntime publication and cold reopen | `3ec889c77b3ca03e2b0295d5bbf55c46d33f2f57207b7e5f84b0ad44efcec1e3` |

On `tidefs/tidefs@f40062b6d`, a diagnostic stopped the real PoolRuntime
queue publisher in a separate process on writable copies of the same
disks. At each stop it synced and read back the named prefix, exited
without cleanup, and retained both member images before a separate
cold open. Every open verified the exact old canonical root and queue
index at generation 896. Retry left the filesystem root unchanged.

| Second stop | Cold retry with the same page |
| --- | --- |
| First peer selector, no new page bytes | Published and cold-verified receipt 12,295 and the new index |
| Complete recreated payload on A, no receipt | Refused: receiptless raw payload |
| Recreated payload and receipt on A only | Refused: missing target receipt copy |
| Entire first member's dependency append, B not written | Refused: missing target receipt copy |

This was a process stop on raw regular-file members, not another
mounted VM power cut. The latter three stops reproduce an availability
failure without a wrong acknowledgment or a change to the selected root.
The diagnostic log SHA-256 is
`7c1c4a5e98a24dab7a71e2106e8ec35471d0f0a27cd4e9a61ee57a55fd32923a`.

The retry path in `tidefs/tidefs@abcb635bf` cleared the same incomplete
prepares on fresh copies of the stopped images. Before retry, strict
reads still refused a receiptless or one-member page. After retry, a
separate read-only open verified the exact new queue index and both
copies of the page under receipt 16,393, with the filesystem root
unchanged. The peer-selector control still recovered under receipt
12,295. The original signed images and the stopped copies kept their
hashes. The candidate replay log SHA-256 is
`38d639804da08c8b61db25aa1547e94c845acf21c8e79dab49aa74223731f917`.
This does not qualify a second mounted power cut, the opposite member
order, or funding from the first retirement.

###### Funded abandonment of the interrupted page

The first signed candidate `tidefs/tidefs@c14d3614e` acknowledged the next
mounted write and exported on all eight images. On a second cold boot,
export still fenced on all six partial-page cases. Member inspection
found the same interrupted page after selection of the new root. The
regression showed why: preserving the entire available append tail
left no room to select a replacement inventory.

The corrected candidate `tidefs/tidefs@d11fa335c` preserves actual held
commitments and the Store recovery reserve, not every unclaimed byte.
It authenticates the exact unpublished record against typed reclaim
ancestry while excluding live and held objects, and selects its removal
separately. The older omission cannot authorize the newer birth. This
checkpoint does not buy or acknowledge the next write.

From the disconnected signed QA install, both cold boots passed on all
eight stopped mirror pairs. FUSE and ublk verified the acknowledged bytes
and the saved view, the retry advanced the prefix to 797 or 809 operations,
and both boots exported cleanly. The last boot did not retry the write.
Read-only inspection found neither the interrupted page nor its receipt
in either member's selected inventory or append window in the six
partial cases. Rocq checked the abstract rule, not media persistence.
Fresh mounted second cuts, first-split reserve, and physical power loss
remain open. The same patch landed as `tidefs/tidefs@3c99cf487`;
this table records the candidate, not the landed rebuild.

| Evidence | SHA-256 |
| --- | --- |
| Rejected signed candidate, both cold boots | `48f0bf4f70354c29466cf05b3384b43dbb8b2b2cac0d2a12c98ef2ba009f2900` |
| Corrected candidate's signed manifest | `026c6f155da7f056e3918e9fb6aed38c4283d2f6242d884c8ce3828ec9cc11ce` |
| Installed corrected candidate CLI | `0caf2f81c994639674e10c39ffae64381d5f5323b3d100c1bdc8d1a949689658` |
| Sixteen boots on the corrected candidate | `a9e62f557eb1f419c8455a3267914354f307ec16a524c6f11b0370b389f18a0f` |
| Read-only inspection of both members after the partial stops | `425583036151abb50c16b02c56f4eb0f021da68c1799723bbf66cdb5e8ad4a2e` |

###### Repeat on the exact shipped revision

The [signed offline install of `tidefs/tidefs@3c99cf487`](../offline-transfer/README.md#offline-verified-3c99cf487)
passed both cold boots on all eight stopped pairs. The first boot checked
acknowledged FUSE data and the named ublk source and clone, retried the
next write, verified the saved file, and exported. The next boot recovered
the exact 797- or 809-operation prefix and exported without retrying the
write. Read-only inspection of both members on the six partial stops
found neither the interrupted page nor its receipt in the selected
inventory or current append span.

The stops came from typed PoolRuntime, and the recovery boots used the
real mounted carriers. This is not a same-key second stop generated by
mounted writers, a first-split reserve check, or a physical power cut.
The Rocq check applies to abstract funding, not device persistence.

| Evidence | SHA-256 |
| --- | --- |
| Sixteen exact installed recovery boots | `0a198b36db79d9981ce083ee1486a72de9d4afe5c09d8d77663784c607eec00b` |
| Read-only inspection after the six partial stops | `f9acfa6dc68981c0d26064614cbd9b6075f24fa3ca4f5c05eb405e10e86e5931` |
| Rocq and `rocqchk` | `50d69c2ace4c9af4d55b276db3bcf0331fd8029d4d565576de2eb19ccc03c4f6` |

###### Early cut from mounted writers

On the same signed `tidefs/tidefs@3c99cf487` install, a fresh mounted
workload reached a synced reclaim page on only member A after 96
acknowledgements, with write 97 outstanding. The old harness rejected
this valid boundary because it expected at least 128 acknowledgements.
The verifier now starts from the seeded file and volume, checks the
acknowledged prefix, and allows only the one issued write to differ.
Step-by-step replay agreed with its prefix formulas in all 8,194 cases,
including the restored volume view.

The host checked the four record frames and the absence of that exact
batch on member B. Both recovery boots used copies of the stopped pair
and the original fixture authentication key. The first boot recovered
the acknowledged bytes, retried write 97, verified the saved file and
volume clone, and exported. The second recovered the same prefix and
exported without retrying. This is a fresh ordinary reclaim prepare cut,
not a second stop on an immutable page recreated after split retirement.
The recovery log SHA-256 is
`3c5189d58f972f6f746de7e6d389bb21177c9f7e8fa5a40ddd2f57eb819ee857`.

A fresh rerun with the repaired harness passed in both member orders.
A-first stopped at 652 acknowledged writes with write 653 outstanding;
B-first stopped at 1,411 with write 1,412 outstanding. The host verified
the stopped batches, both retry boots acknowledged exactly the outstanding
write, and both final boots verified the extended prefix and exported
without retrying it. Log SHA-256:
`c512f0ad9995679b6e7ab7c3ff123ae48508321ae576e2b3f62b811bedaeda50`.

The same signed install passed the separate first-inventory selection
cut after 812 acknowledgements, with write 813 outstanding. Only
member A had a successor selector. Cold recovery verified the exact
prefix and the restored source, retained clone and saved file through
rollback and export. Log SHA-256:
`41fe9b5c92f8affe711f62ddb1ceae07ef6bd4e5d5c82e24bd77d9a019b5053d`.

###### Cold mounted repeat on the signed combined revision

The [signed `tidefs/tidefs@590993a58` receiver](../offline-transfer/README.md#offline-verified-590993a58)
repeated all eight typed stops. In 16 guest boots, the FUSE file, ublk
source volume and retained clone matched the exact acknowledged prefix.
The retry on the original descriptors synced the outstanding write
(index 796 or 808); the final reopen checked the new prefix without
issuing it again. Each boot verified the saved file and clean export.
The typed code produced the stops; the mounted carriers verified recovery.
This does not show that mounted writers recreate the named page.

Log SHA-256:
`b1f9d7b231e9db0e756c7241b02fcff35775d7c2f3f4fed33aa2649376bbc0d3`.

###### Mounted continuation after a split retirement

The signed `tidefs/tidefs@3c99cf487` binary continued from both earlier
first-omission stops using copies of the original media and the original
fixture keys. From 796 acknowledged operations in A-first order and 808
in B-first order, the mounted FUSE and ublk writers reached all 2,048
operations. Each boot verified the starting prefix, final live bytes,
saved file and volume clone, then exported cleanly.

The scoped cut waited for a new frame for the same immutable reclaim page
on the first member. Neither workload hit that cut. Both members in each
pair ended with no current frame for that page or its receipt in the selected
inventory or active append span. This is a bounded mounted continuation,
not a second cut on the same key or proof that the peer's completion
workspace remains funded through a cut.

| First selected omission | Console SHA-256 | Read-only media inspection SHA-256 |
| --- | --- | --- |
| A | `f373f13e1a07889c9b07ee83d045b09dfe158e0bd932d29b12269ad443be1ebc` | `0846dac2c7fac4ce1cef5a3385ba3a88ecb259d58e164c2c2cf13a6a5bc20446` |
| B | `b8bc1e9d048e06495c572ff7bfb5d88e3e5c4a678daf3b8bfce35e35359d23d0` | `0c6e0de1e0c4c36741e0b4e235669330c3064351b2670a1241743ab24fd3a461` |

#### Mounted reclaim prepare blocks clean export after restart

On December 14, 2026, the signed offline package from
`tidefs/tidefs@75c1fd618` ran on Linux 7.3.8 with two 64 MiB QEMU virtio
members and the real FUSE and ublk carriers. The harness paused the
publisher after it synced and read back a complete reclaim page and
index append on member 0, before the peer append. The host killed QEMU
without shutting down the guest. The selected root and its reclaim
index matched across members at Pool generation 236. The new page
(birth 4,047), index (birth 4,049), and their receipts were present only
on member 0. Both members were still on their initial append spans; this
cut did not require a prior selected omission.

On fresh copies, the same signed binary recovered the 194 acknowledged
writes, then retried and acknowledged the one in-flight ublk write. The
mounted verification checked the resulting file, source volume and
clone data. Idle reclaim then required a reopen after a strict read
reported a missing target receipt copy. Both writable ublk attachments
failed their final flush, FUSE teardown reported `EIO`, and the owner
withheld the export label. The cold harness deferred the saved-snapshot
extract until after export, so that unrelated live-command refusal did
not stop this replay. No saved-snapshot or clean remount pass is claimed.

| Evidence | SHA-256 |
| --- | --- |
| Frozen member 0 | `b6b5f8d86e9fa0dcf434669414d8a5b77e7e164498f491be8eaea3b2bfa87c79` |
| Frozen member 1 | `30f276f1607f3f81cf3f97f9f297dfe357ae6f36a282e7b85b29e7b0baf1c340` |
| Signed replay console | `f1914bc9f8834e581a057a1305eb66aa0f8321dee2fb519b2cb3421c6407cd87` |
| Read-only record and selector inspection | `65110508b9865538d0ffc317716ded54943449552e598c3c732862b6ec5b3d07` |

To exercise this boundary, add `--mixed-sustained-reclaim-page-cut` to
`--mixed-sustained concurrent --mixed-sustained-mirror
--mixed-sustained-mirror-64m`. The test pauses the foreground owner
on a synced reclaim dependency batch, kills QEMU, and keeps both
stopped images. The first cold guest checks the acknowledged prefix,
retries the one outstanding operation if needed, detaches both ublk
volumes, and exports the FUSE pool. The second cold guest checks the
same bytes without replaying writes. Both guests check the saved file
after export. This test does not require a selected omission and does not
exercise retention of an old retirement witness across a new lifetime.

#### Reclaim prepare recovery in both member orders

The fix in `tidefs/tidefs@f68927909` lets the typed reclaim publisher retry
an exact unpublished prepare in the current append span after unrelated
Pool roots advance. It rechecks current roots, roster, receipt births,
reachability, holds and funding. It does not relax ordinary strict reads.
`RecurringRetirement.v` checks the retry rule with exact observations; it
does not model media persistence or prove those observations are complete.

The QA-signed `tidefs/tidefs@1ccfec688b040e9f81f32c49d696be89a8795b76`
package with Linux 7.3.8 replayed the stopped 194-of-195 image pair above.
A fresh guest recovered the acknowledged prefix, retried the outstanding
operation, verified live file, source volume and clone, then detached and
exported. The saved file matched after export. A second cold guest verified
the same bytes and exported without repeating the write. This tested the
fix before the landing rebase, not the exact landed package.

Two more tests on those installed bytes stopped fresh KVM guests after
one member had synced and read back the ordinary reclaim page, index and
both receipts. The stopped-image guard and offline inspection confirmed
that the peer did not have the batch. The A-first cut stopped at 811
acknowledged writes of 812 issued; B-first stopped at 1,339 of 1,340.
Both runs repeated the exact recovery, clean export and second cold
verification without replay. The cut used the injector now on `master`
in `tidefs/tidefs@fab4ade97`; a previous invocation stopped at an ordinary
root sync and was discarded. These are QEMU process cuts, not physical
power loss. Neither fresh cut requires a selected omission, carried
funding through a second cut, or rejection of an old retirement after
the new receipt's later release.

| Evidence | SHA-256 |
| --- | --- |
| Signed manifest | `601e3408c66e53199271b825e8c965c031aa4e3f53b49ca2346370508f55a1be` |
| Original pair replay and second cold verification | `1cc1832093ca2b882252f90f6440b2b30a3efb41c4163c017231cabfbf1c09f1` |
| Fresh cuts and both cold boots in each order | `e53a6bed10affa1e3a1c19ef208b9339f4811efea5105fe5e1e5146d3b9b8d19` |
| Stopped-image inspection, both orders | `ad210300830577a351c3a2dcb5981e79b827d33f8791536e975cb9509789ece3` |

##### Repeat on the exact landed package

The disconnected receiver installed the QA-signed
`tidefs/tidefs@fab4ade97db054b4dc4ee6a7220e72e8adb54069` package with its
Linux 7.3.8 kernel. All eight installer refusal checks and all three
local carrier gates passed. The original stopped pair (194 acknowledged,
195 issued) and both fresh stops passed exact recovery and export.
A-first stopped at 811 of 812 issued operations; B-first stopped at 711
of 712. The stopped-image inspection confirmed a complete batch only on
the intended member in each arm. The second cold boot of each pair
verified the live file, source and clone, and the saved file after export,
without retrying a write. These cuts still do not establish selected
omission funding, stale retirement across a second lifetime or physical
power loss.

| Evidence | SHA-256 |
| --- | --- |
| Signed manifest | `d5b71a9ef08c2b2461f54c1e9e385a0526a1e5916db4362c378e76d1dd8a2ed1` |
| Offline install and local carrier gates | `0de113cfe0d4dc3b32465a3f4170b6591e4b22d2e54cd9927fd5c209832d75e7` |
| Original pair replay and second cold boot | `2a1e51cc410053b77a6369f6ae4b7ba5fb073ba7db4c748e4b418f979f51eae0` |
| Fresh cuts and both cold boots in each order | `a1ae66d875c1ed1f5a2880bf92e6b013e3a506e4265582e7be6c721195739ec5` |
| Stopped-image inspection, both orders | `3a69d92d4bfbacd186e020cac61f4b53e5209259cb3d4e93bf8a85449f37e32b` |

#### Keep an older scrub while the tight mirror reuses space

Add `--mixed-sustained-pinned resume` or `--mixed-sustained-pinned cut`
to `--mixed-sustained concurrent --mixed-sustained-mirror
--mixed-sustained-mirror-64m`. Both run on two 64 MiB raw members. A scrub
holds the original 32 volume blocks while the same Pool owner serves both
writers. No writer closes or reopens its descriptor to get space.

The stock CLI at `tidefs/tidefs@81f11d75e` refused a file overwrite with
`ENOSPC` after 585 volume and 1,125 file syncs, before the new block
allocation. Both members had selected an ordinary span seal at generation
8, with no inventory. The scrub verified all 32 blocks and a separate cold
boot verified the acknowledged bytes, saved file and clone, volume rollback,
and clean export.

With `tidefs/tidefs@28e1c6def`, a complete mounted mirror can keep the
held graph and publish its outstanding retirement keys on the existing
release cursor before either member selects an inventory that drops the
old nominations. The birth and reserve limits and the on-disk format are
unchanged. [PoolCheckpointRetention.v](../../proofs/local-root/PoolCheckpointRetention.v)
checks the per-member and split cases assuming ordered cursor publication
and exact retention of the held graph in both plans. The runtime verifies
both raw plans and uses the existing mirrored root and selector paths.

The Linux `7.0.0-44-generic` CLI built from integration candidate
`d3535f9a1207e97fa57f9de29ed40a3c08193e84` completed 12,289 volume and
1,536 file syncs in each arm. At overwrite 8,192 the original ublk
descriptor allocated, synced, and read back previously unwritten block
48. The original clone still read zero there. With the scrub still held,
Pool status reported one pending release plan with four objects in both
runs. The original FUSE file and ublk volume and clone stayed open through
the QEMU kill.

| Arm | Both selector generations at allocation | Both selected inventories at cut (generation, bytes per member) | Overlapping file syncs |
| --- | ---: | ---: | ---: |
| Resume and verify all 32 held blocks | 16 | 20, 265,417 | 758 |
| Keep scrub held through the cut | 15 | 19, 268,837 | 747 |

Each fresh guest verified the live file and volume, the saved file and
clone, volume rollback, and clean export. The exact landed release source
`tidefs/tidefs@8e3160c8f` repeated the held-through-cut arm after concurrent
Pool import changes. It completed the same sync counts with 739 overlapping
file syncs. Both members selected a 268,837-byte inventory at generation 19,
and the cold check passed. An earlier integration build (`c53fde27a`) also
passed the 16 MiB singleton `short`/`resume` control and cold recovery.
These tests show live reuse on fixed-size members, not the new allocation's
physical address, an intermediate pinned handoff cut, physical power loss,
or the OpenZFS timing gate.

| Evidence | SHA-256 |
| --- | --- |
| Mirror repeat release CLI | `ee2d60de6077a9a2be9095ad6930e9e87231ee8ae640795b478aed616323db7f` |
| Stock refusal write console | `46e42f9071950fc6f6384f57d7f96d56a14a96df50e65e4dfc4b2c59ee70369e` |
| Stock refusal cold console | `2c0ec1583f3bb8deab44e90cfcb89cbdb3c6595bccfc9b3c7059e6a70b4ca974` |
| Resume write console | `4430155d3650dc5d0209d6acf8b813e3e6c6cb8eaffe112643e20dec98259ed0` |
| Resume cold console | `e3410551dcb01b28c24baeb022f30b6161fe9a77afbe559c814da0b324a8a362` |
| Held-through-cut write console | `78db20bdd84233acd094a9fcc92119c2f766c03381663f65101968c188b3d818` |
| Held-through-cut cold console | `e524e1095e609945c44397b5484d3fbaea7dd258ed4e1689cae872f1a5543a47` |
| Landed release CLI | `5e225cda53e08adf22077e6cddc70dc6c068cbd476f5b1bfc8ff99b19d247819` |
| Landed held-through-cut write console | `ede95deb28e6ae519bcad2820e314981d1cc7bf87b0fcf0fbf8dc3050102a95a` |
| Landed held-through-cut cold console | `3eb8fb783911c0f6aba9cf765ff1df4046377d2abe4d5ed8a9007b938a7d2734` |
| Singleton cold console | `a39701825f5128f619e86ae1944329efc6aa8357b3f990d2ba1da49f1a06955a` |

#### Rebuild the tight mirror from either member

Add `--mixed-sustained-survivor --jq /usr/bin/jq` to the 64 MiB
concurrent mirror run. After the whole-VM cut, each original member is
paired with a blank disk, never with its original mate. The first boot
verifies the live and saved FUSE file, refuses creation with `EROFS`,
and leaves the survivor byte-for-byte unchanged. The next boot rebuilds
under a recovery-only owner and checks that the namespace stays read-only.
A separate boot with the rebuilt pair checks the live file and ublk
volume, the saved file and clone, rollback, and export.

The release CLI from `tidefs/tidefs@81f11d75e` completed 12,289 volume
and 1,536 file syncs before the cut and reached inventory generation 19
on both original members. Each rebuild verified 3,894 receipts, lost no
objects, and selected a replacement topology. Both cold checks passed.
This verifies recovery after mixed churn and allocation, not performance,
physical power loss, or a cut during rebuild.

| Evidence | SHA-256 |
| --- | --- |
| Write console | `6faffc294963300fefbe481b79e7283e9e6e13ac550a015e5812ad89fe5abed0` |
| Member A rebuild console | `bd133d110107625e88632109ccb22f84e9ad9d82863c57fc74932ef61af21dcb` |
| Member B rebuild console | `5353594067304f801d523c41bcb252ac78fa79b04f128e66c1a90cfe5cfd5c1f` |
| Rebuilt A cold console | `e0947b809e13ad83fa11f3b6659b3b6995010e6851d09ee0f5a614cb02ae6a1e` |
| Rebuilt B cold console | `e64b4658b3bfc00e200f4ec0be4ce261c24d2818fa365ae07069dd37d94fc27f` |

#### Why the mirror refused offline rollback

**Each member was 338 bytes short in the ordinary data budget.** The
snapshot already held the volume map. On `0c2830283`, restoring it on
the mirror first tried to place a new 162-byte volume root as a separate
data write. The Pool rejected that write before publishing a Pool root.
This explains the rollback refusal, not the original overwrite failures.

Use the [two crash images](#cold-reopen-after-a-refused-file-or-volume-overwrite)
from each run. Stop the cold boot after the first successful export.
From separate copies of that exported pair, boot once with the installed
CLI and once with a private build logging the rollback and placement
checks. In each boot verify both labels are `EXPORTED` and run
`tidefsctl snapshot rollback mirrorcut/v@saved --devices /dev/vda /dev/vdb`.
Both builds restored the file-refusal pair and rejected the block-refusal
pair. For each input the two builds left byte-identical member images.
On refusal both images also matched their pre-rollback contents.

The diagnostic reported the same amounts on A and B. These are bytes
**per member**, not the sum across the mirror. The marker charge is a
bound for extending the receipt generation range, not measured I/O.

| Admission step | After file refusal | After block refusal |
| --- | ---: | ---: |
| Contiguous append space excluding the terminator | 2,092,240 | 2,088,936 |
| Metadata and recovery reserve (66,551,808 / 32) | 2,079,744 | 2,079,744 |
| Data credit before the marker and receipt | 12,496 | 9,192 |
| After the 8,575-byte marker and 569-byte receipt | 3,352 | 48 |
| Volume root plus 224 bytes of framing | 386 | 386 |
| Surplus or shortfall at placement | +2,966 | −338 |

In [PoolRuntime](../../crates/tidefs-pool-runtime/src/lib.rs),
`restore_volume_snapshot` used `stage_immutable_dependencies` on this
mirror. Both inputs passed the initial write admission check. In the
[Pool](../../crates/tidefs-local-object-store/src/pool/mod.rs),
`batch_member_credit` priced the dependency without a publishing root.
`plan_pool_wide_placement_with_credit` then required two eligible copies.
Neither could fit on the second pair. The 338 bytes cover only the
shortfall at that step. They do not price a complete restore or justify
reducing the [recovery reserve](../../docs/design/pool-writeback-and-reuse.md#keep-every-accepted-write-payable).

| Evidence | SHA-256 |
| --- | --- |
| Diagnostic CLI | `0515f1218cdc9bb3ff3011a5653686ce6dba8343d2e2b1ff3cbe6745a4d1b24d` |
| Six consoles (`export LC_ALL=C; sha256sum [12]/*.console` piped to `sha256sum`) | `cea8727192ee517168c3522a937241cc744cc9cbdda2f3e7e794499f8b012d65` |

#### Installed concurrent cut on 1fcd0f3c5

The command above passed on `1fcd0f3c5e20612ef445bcad86c0d8c2607d9fdd`
with `tidefsUblkRuntime` installed from source by Nix in offline mode.
The Linux 7.0.0-44-generic guest ran under QEMU 8.2.2 with KVM, two vCPUs,
1 GiB RAM and two fresh 16 MiB virtio-blk members (`cache=none`).

The consumer acknowledged 12,289 volume and 1,536 file syncs. The file
counter advanced during 1,084 volume overwrites. The host sent `SIGKILL`
214,308 ns after reading the marker. Both inventory selectors on each
member agreed at epoch 43. The fresh guest verified the live file, volume,
guard pages, clone and saved file, exported, rolled the volume back and
verified the original bytes and hole. It exited with status zero.

| Input or result | SHA-256 |
| --- | --- |
| Installed `tidefsctl` | `191e883f17b2087786e1e5d0e55e4dcebbad111b67c674b057e9abce1760fdad` |
| Guest kernel | `b9bf9d1463a63a53512e473f3589e66097eb6d40981d6059af231b6ef251a3b9` |
| Uncompressed `ublk_drv.ko` | `072fde4599c6b856abd2af6c32b073a9d1ab6faada04a0cca7b79b5da2a3b258` |
| Runner output | `5b0c3dc246e0b8fa48734ad90831f3052cf36134f4144548988506774e98f6a0` |

### Time two writers through clean export

```sh
python3 validation/power-cut/run.py "$CLI" "$KERNEL" "$BUSYBOX" "$UBLK_KO" "$ARTIFACTS" \
  --mixed-sustained clean --mixed-sustained-mirror
```

Use fresh images. This repeats the concurrent trace without killing the
guest. Each rate starts just before thread creation and ends at that
writer's last sync. Each latency runs from `pwrite` entry through `fsync`
return. The longest gap includes the wait for the first completion and
the intervals between replies. It can expose stalls that p95 misses.

The guest keeps samples in memory. Drain starts at the last sync and
includes joining the file writer, closing all three descriptors, sorting
the samples, waiting for both attachments to disappear, exporting and
waiting for the owner to exit. The guest checks that FUSE is gone before
printing the times. The next boot requires `EXPORTED` on both members.
It times import through the first verified file read, including the two
block attachments but excluding boot and the label scan. Both intervals
include the shell's polling and clock helper overhead.

**One diagnostic run.** With the same installed `1fcd0f3c5` CLI, kernel and
geometry as the cut above, both boots passed. The file counter advanced
during 1,208 volume overwrites. Both members reported epoch 42. The fresh
guest verified live data, saved views and rollback.

| Writer | Syncs | Writes/s | p95 (ms) | Longest gap (ms) |
| --- | ---: | ---: | ---: | ---: |
| Named ublk volume | 12,289 | 43.611 | 106.500 | 649.247 |
| FUSE file | 1,536 | 8.924 | 203.574 | 625.895 |

The last reply arrived after 281.786396 s. Drain took 537.784 ms, giving
48.969 writes/s through export. Import through verified file access took
425.932 ms. This single run on 16 MiB members has no matched reference.
It cannot establish the cause of the stalls or qualify performance.

## Rebuild from either member after ublk acknowledgement

On Linux `7.0.0-44-generic`, a release CLI from `tidefs/tidefs@b5c202f32`
seeded a 64 MiB volume and saved a snapshot on a raw two-member mirror.
A standalone ublk writer completed 64 direct 4 KiB overwrites, each with a
successful `fdatasync`. The host killed QEMU before the writer closed
its descriptor or exported the Pool. This is a separate recovery check
for the [serial overwrite workload](../sustained-mirror-zvol/); it is not
another timing or installed-package result.

Each original member ran through recovery separately, without access to
its original mate. The degraded `--read-only --rebuild-only` mount read
an independent FUSE guard and its snapshot, refused a create, and left
its member image byte-for-byte unchanged after export. A separate boot
then rebuilt onto a blank partition while the namespace remained
read-only. Each rebuild reported 427 verified receipts and zero failed
objects. Another fresh boot attached the volume from the rebuilt pair,
checked all 16,384 live pages, then rolled back the saved snapshot and
checked all 16,384 snapshot pages, including holes and a distant guard.
The degraded mount did not serve the volume itself.

This establishes the observable recovery result a faster publisher must
preserve after success. It does not cover loss of both members, a cut
during replacement, physical power loss or a new publisher. CLI SHA-256:
`3c87452fdce2e41df6c082acaeab460c67e4c618ed0ff45aa3cac6472da3f120`.
Console and result manifest SHA-256:
`09cee1102c1e0ed08b80687df6fc1716c6fc10c761c8e30515a8ad42b4fc1fa0`.

### Rebuild from either member before ublk selection

After a prepare-only VM cut, either member can rebuild the previous
volume, not the unacknowledged overwrite. The stock CLI from `57280bf7c`
imported the first isolated member read-only but verified only 175 of
176 objects during rebuild: the new unselected append hid the selected
canonical root. The Pool now checks the exact earlier root against the
survivor's selected receipt. It restores those same bytes on the survivor
and verifies both copies before publishing the replacement receipt.
Ordinary data objects still use their existing allocations.

The release CLI from `05eb807920cfb618d3f1b73217bddb1ae02b7b01` ran on Linux `7.0.0-44-generic`
under KVM. The cut hook observed successful syncs for both complete
prepares. It held each member before its normal selector write, and the
host killed QEMU before acknowledgement. The host then checked both
normal copies on each disk byte for byte: both remained at generation 38,
receipt birth 433. Each disjoint witness had generation 39, birth 444.

Each original member passed read-only inspection without changing its
image, then rebuilt onto a blank disk without its original mate. On a
fresh boot, each rebuilt pair matched the prior live volume and the
separate empty snapshot, all 64 MiB apiece. A separate control cut after
64 successful ublk syncs and rebuilt the exact acknowledged bytes and
saved snapshot from either original member. Eight focused Store tests
passed. `MissingRebuildRead.v` checked the birth constraint and publication
order, assuming authenticated reads and durable barriers. This does not
qualify physical power loss or a change to write performance.

| Artifact | SHA-256 |
| --- | --- |
| Release CLI | `4403765b2b9e734f39fd93a303311958dae9e61a832494ba831c4b610898b81e` |
| Cut and focused Store test log | `7f72996eb7ea96e9680d19043467dfeb68bf2ac4e5598e869165df3c5383cf60` |
| Rocq check log | `8db3e81732d515abab798133f40d3c5ea295d93b28c775967858741788c89649` |

### Retry after restoring the isolated root

A second VM cut stopped each rebuild after the exact prior root reached
the survivor, before the Pool selected a replacement receipt. The original
normal selectors still named generation 38, birth 433. Recovery had reset
the prepare witness to those same bytes; the candidate had no nonzero
choice. Both members held the exact prior root payload. The survivor's
restored birth 447 was newer than the unselected root birth 443.

Each next boot opened the isolated survivor read-only, verified the FUSE
file and snapshot, and resumed with the same pending replacement on the
same candidate. A final boot verified all 64 MiB of the prior ublk volume
and all 64 MiB of its separate snapshot. Both original sides passed. The
first cut used the same both-prepares barrier as the preceding test. The
second used the existing root-sync interposer on the survivor, after the
candidate write, with no change to storage or acknowledgement code.

Release CLI from `tidefs/tidefs@a40be3fd4` on Linux
`7.0.0-44-generic` in KVM. CLI SHA-256: `80410bb5853d88d9b650adbf693103480b3a658b61af2900ad07350d7129cab2`.
Cut and recovery log SHA-256: `d9f3b49ed0bc1b07c678494c2a794016bf8f3367a7fa96347a5133dfeb5b09ec`.

### Retry after one member selects the replacement receipt

If only one member selected the exact canonical replacement receipt, the
rebuild now verifies the selected receipt, its parent and both root
payloads, then publishes that receipt on the lagging member only. It does
not change the restored root. Without exact receipts and matching roots
it does not finish the split publication. Topology is still committed by
the existing rebuild completion step.

The original CLI (`tidefs/tidefs@a40be3fd4`) imported the survivor
read-only but could not finish: it verified 175 of 176 objects and did
not commit the replacement topology. The fixed release CLI
(`tidefs/tidefs@6c102e011`) passed both orders on Linux
`7.0.0-44-generic` in KVM. The host killed QEMU at the first replacement
selector readback. It checked the raw selector pages: with the left
survivor, only the survivor selected (generation 39, birth 447); with the
right survivor, only the candidate selected (generation 1, birth 4).
Both retry boots used the original candidate and no original mate.
Each fresh boot verified the entire 64 MiB prior live volume and its
separate 64 MiB snapshot. Eight focused Store tests passed.
`MissingRebuildRead.v` checked the decision under authenticated Store
observations. This test did not change normal write durability or
measure throughput.

| Artifact | SHA-256 |
| --- | --- |
| Release CLI | `227fafe13e5971206a6b431b8677ecb0c19ea111eca22064545c355364302f6b` |
| Cut and focused Store test log | `4df0029f214b1362605373a2d199f9313867fb4f7deae9c19de1aec73f293617` |
| Rocq check log | `e78c32afd60b7c117994d8a20e584f16a61dedfebe87e718e656dbd5bd1d725e` |

### One missing member and one erased selector after mixed syncs

**Both intact controls and all four damaged survivors passed.** The
installed default Nix CLI from `0c2830283efd52e0237658fe47d61e8f50f6d1a7`
ran the [concurrent write boot](#cut-before-readback-with-two-writers-on-one-mirror)
on two fresh 16 MiB members. Linux `7.0.0-44-generic` ran under QEMU
8.2.2 with KVM, two vCPUs, 1 GiB RAM and `cache=none`. The consumer
reported 12,289 volume and 1,536 file syncs, with file progress during
1,009 volume overwrites. The host sent `SIGKILL` 201,290 ns after
reading the marker, before final readback or close.

A private recovery harness used six copies of **one cut**, not six
independent write runs. On each original member both normal selectors
and the witness matched byte for byte: generation 14,321, receipt
sequence 201,667. For each member, keep one copy intact. With the guest
off, zero 80 bytes at offset 282,624 on a second copy and 80 bytes at
offset 286,720 on a third. These are the [normal receipt slots](../../crates/tidefs-local-object-store/src/store/raw_receipt_wire.rs)
on this build. Never attach the original mate. Each case takes three boots:

1. Import the survivor with `--read-only --rebuild-only`. Status showed
   one present and one missing member, `ReadOnly` and `Degraded`. Both
   the live FUSE file and the extracted snapshot matched their expected
   4 KiB patterns. A create failed with `EROFS`. After export the entire
   survivor image had the same SHA-256 as before this boot.
2. Repeat those checks. Rebuild the missing GUID onto a blank 16 MiB
   member. Each rebuild reported 2,542 objects rebuilt, 2,542 verified
   receipts and zero failures. Status showed the Pool `Online` with both
   members present and the new GUID at the replacement path. The file checks
   and write refusal still passed before export.
3. Use the original `mixed-sustained-cold:concurrent` boot on the rebuilt
   pair. It verified the live file, saved file, all 256 pages of both the
   live volume and clone, then the 32 saved pages and hole at page 48
   after rollback. Both exports completed.

Only the rebuilt pair served ublk. This tests the current publisher
after acknowledgement, not a prepare-only cut, loss of both selectors,
or a [new decision format](../../docs/design/transaction-writeback.md#what-must-survive-the-last-sync).
It does not resolve the [64 MiB refusal](#volume-overwrite-refused-before-the-cut-on-64-mib-members).

| Evidence | SHA-256 |
| --- | --- |
| Installed CLI | `129974bb2b16dbd9bd5aca571f0c064accffae063e15467f67f0be7030c23f28` |
| Write and cut console | `bd7a5f21b8f87a357e68d2799a0d48709baef9c0b2ca65ff7d3fc029129ea9f6` |
| Cut member A | `02a347c13c2785ef12bf6b5cf32cb87b1c74bc718bdd635bcc94ede9cd1c0b0e` |
| Cut member B | `bdd01c1581c7561ee696c22f32fd290dbf3c048e58304017a57293f9c7111e8b` |
| Console list (`export LC_ALL=C; sha256sum cut.console control/*/*.console erase/*/*.console` piped to `sha256sum`) | `5704a8c90f92940e4a9d08499bb139588e803c6d8d86a51ce4ed3bd0e6042db0` |

## Missing mirror member: cut during rebuild

Run this test inside a disposable Linux host with KVM, a static BusyBox,
`jq`, and a kernel with FUSE and virtio-blk. Use the installed `tidefsctl`.
Pass an unused output path for each row; the runner creates all disks from
scratch and never accepts existing member paths.

```sh
for point in blank prefix; do
  python3 validation/power-cut/run.py "$CLI" "$KERNEL" "$BUSYBOX" \
    "$SCRATCH/rebuild-$point" --jq "$(command -v jq)" --mirror-rebuild "$point" || exit
done
```

Each row boots four times. It seeds a two-member raw mirror with an fsynced
file and a retained snapshot, then removes one member. The second boot
holds the mounted recovery-only owner before the first candidate write
(`blank`) or after its 16th successful candidate `fsync` (`prefix`). The
host kills QEMU while the rebuild command is waiting for its reply.

The next boot checks exact live bytes and degraded read-only status before
retry. A different target must be refused without changing any disk bytes.
The original target must complete with the persisted GUID and verify every
receipt. A writable mount then syncs a new file, scrubs and exports. The
final read-only boot must report the same completed replacement, retain
read-only enforcement and recover the original snapshot and both live files.
Shutting down the owner alone would not reset the kernel's block cache.
This test does not simulate loss of power to the host or drives.

Retain the four consoles, the interrupted survivor and candidate images,
and `media.sha256` for each row.

## Ordinary FUSE: mix buffered, direct, and mapped I/O

```sh
python3 validation/power-cut/run.py "$CLI" "$KERNEL" "$BUSYBOX" builtin "$ARTIFACTS" --ordinary-fuse-mixed-io
```

This mode requires KVM and does not use ublk. The first guest mounts a
fresh 128 MiB raw member with `--coherency writeback --writeback-cache`.
A buffered write must become visible in a shared mapping, and aligned
`O_DIRECT` reads must see pending buffered and mapped edits. Direct writes
must refresh both buffered and mapped views without losing a dirty page
outside the written ranges.

The host cuts QEMU after `msync(MS_SYNC)` and file and directory `fsync`
return, while the mapping and both file descriptors are still open. A fresh
read-only mount checks the length and all 16 KiB, then exports. This checks
one ordered local workload and guest loss, not concurrent write ordering or
physical power loss.

The installed `f755ac7a91359b4f13f45789201713fcec16d09d` build passed on
Linux `7.0.0-44-generic` in a two-vCPU KVM guest. The seed guest emitted
`fuse-mixed-io-acked-with-mapping-held` before the cut. The cold guest
emitted `fuse-mixed-io-cold-exact` and exported cleanly. The same package
also passed `--mixed-loss-to-ublk`: the stale disk rejected I/O, the new
standalone disk returned the expected bytes and exported, and a cold
FUSE reopen verified the independent guard file and exported.

| Artifact | Digest |
| --- | --- |
| Installed `tidefsctl` (SHA-256) | `893848e0085a7982780f8120de6c2c7631b916f86f2ceab8015a7acbc33c3f49` |
| Installed NAR (SRI) | `sha256-TKW0WwV2B9ElzK1alByZGFNIuDM/Qw71+tdweO9rE6A=` |
| `ordinary-fuse-mixed-io.log` (SHA-256) | `2b118798dd610fda1996cd779f0bb5c272273ef4b94a302ef0c81ff4831b0220` |
| `mixed-loss-to-ublk.log` (SHA-256) | `51cb9766a2360b52416daad02c288459b1cda92daae05a7ba3e1e18eefb009e8` |

## Ordinary FUSE: cut before the first receipt selector

```sh
python3 validation/power-cut/run.py "$CLI" "$KERNEL" "$BUSYBOX" "$ARTIFACTS" --ordinary-fuse
```

This mode requires a dynamically linked CLI for the cut hook, kernel FUSE
and virtio block support, and no ublk module. It creates a new 128 MiB scratch
member and uses ordinary `pool create`, `pool import`, and `pool export`.
The guest checks the member's test serial before using it. It seeds two
files, syncs them and their directory, and exports. The next boot attempts
an overwrite. Only the owner in that boot loads the fault hook. The hook
matches the staged root and receipt on the test member to the witness and
checks that both normal selectors still agree on the predecessor. It stops
the writer before the first normal selector write. The host kills the VM
without observing an acknowledgment. The prepared root and receipt can
share a barrier; the test does not require a separate root-payload sync.

The next boot checks both predecessor files byte for byte, commits and
syncs another file, scrubs the Pool, and exports. A fresh read-only mount
must return all three files exactly and export cleanly. The scratch image
captured before recovery is retained for diagnosis. This is a guest loss
at a controlled publication boundary, not a physical power-loss test.

## Ordinary FUSE: damage the selecting receipt

```sh
python3 validation/power-cut/run.py "$CLI" "$KERNEL" "$BUSYBOX" "$ARTIFACTS" --ordinary-receipt-damage
```

This test starts both overwrites from the same exported seed image. The hook
identifies the prepared receipt before the first normal selector write. One
boot stops there; the other continues until FUSE `fsync` and client readback
succeed. After killing the acknowledged writer, a fresh read-only mount of
an untouched copy must read the exact overwrite and guard file. On the two
fault images, the runner checks the raw selector sectors for the expected
predecessor or successor, then changes and verifies the same byte of the
receipt body while leaving the framing intact.

The disconnected Linux 7.3.8 install from `tidefs/tidefs@3e0834899` recovered
the exact predecessor and guard after damage to the unselected receipt. It
refused fresh import at the recorded receipt offset after damage to the
acknowledged receipt. This is a guest cut and an injected body error, not a
physical-sector tear or power cut.

## Ordinary FUSE: lose authenticated receipt choices

```sh
python3 validation/power-cut/run.py "$CLI" "$KERNEL" "$BUSYBOX" "$ARTIFACTS" --ordinary-fuse-choice-loss
```

The fixture starts two ordinary mounted overwrites from one exported
singleton seed. It kills the nested guest before the first normal
selector write in one run, and after `fsync` and client readback in the
other. The host checks both normal selectors and the witness against the
receipt observed before the cut. For each recovery run, it copies the
capture and zeros only the specified 216-byte choice records.

| Capture and remaining choices | Cold read-only outcome |
| --- | --- |
| Before activation, either normal selector and the newer witness | Exact predecessor and guard |
| After acknowledgment, all choices intact | Exact successor and guard |
| After acknowledgment, either normal selector alone | Exact successor and guard |
| After acknowledgment, witness alone | Exact successor and guard |
| After acknowledgment, no authenticated choice | Import refuses without mounting |

All seven arms left the member unchanged during read-only recovery or
refusal. The adjacent receipt-body damage test also passed: a damaged
unselected receipt left the predecessor readable, and a damaged
acknowledged receipt caused refusal. These nested Linux 7.0.0-44
QEMU cuts and offline erasures exercise the current two-barrier
publisher. They do not model physical power loss, benchmark the
publisher, or qualify a replacement protocol. The existing
[receipt witness model](../../proofs/local-root/PreparedReceiptWitness.v)
was checked again without changes.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Default TideFS runtime | `f33af3c099df76c84ce43cf92bc371f127473760` |
| Fixture | `69e467d3513a98e4225fd19fab4602f91d8fd3a2` |
| Linux `tidefsctl` | `28469aafc256fc8adf804f8b42e19de305605ef6bd5597a3b13352dc8c6c944d` |
| Choice loss and receipt damage transcript | `29f2fe6543b62c1da632edb2b6adba4edd66f17e2b26ce98b73cecca1c3d8b40` |
| Media, initramfs and console manifest | `9d05058d2f934fdb8201777a84cdc144dbbcb49e46467e39310d247d174a7631` |
| Rocq compile and kernel check | `503c7616d75acfdbd8edd6350755606bfa2620e622786c2917a5e9e636e14214` |


## First ordinary Pool catalog publication

```sh
python3 validation/power-cut/run.py "$CLI" "$KERNEL" "$BUSYBOX" "$ARTIFACTS" --ordinary-first-publication
```

Create a labelled Pool with `--no-mount`, then cut its first writable mount
after the initial root and receipt are prepared, before the first normal
selector write. The retry must publish the catalog, accept two file writes and a
directory sync, cleanly export, and read both expected byte strings on a fresh
read-only mount. This is separate from tests that seed a predecessor catalog
before cutting a later write.

## Named singleton ublk: cut during shared checkpoint preparation

```sh
python3 validation/power-cut/run.py "$CLI" "$KERNEL" "$BUSYBOX" "$UBLK_KO" "$ARTIFACTS" --ordinary-ublk-prefix
```

A KVM guest seeds and acknowledges both an ordinary FUSE file and a named
ublk volume under one Pool owner. Each cut boot from that seed first
changes and syncs an existing guard page on the same ublk descriptor.
This gives the cold owner a receipt-generation reservation before the next
write is armed. Both recovery arms must retain that exact guard change.

The fixture follows the bounded singleton path. It observes one full
readback of the prepared prefix, with no separate read of the prepared
root frame, and matches the witness and normal selector bytes to the same
receipt birth. It kills QEMU with the second sync unanswered:

| Stop point | Required cold result |
| --- | --- |
| Before the first normal write | Both normal copies still select the predecessor. Ignore the newer witness. |
| Before the second normal write | The first copy is visible in the guest. If it survives the cut, reopen the exact successor; if not, reopen the exact predecessor. There is no intervening sync. |
| At the first normal readback after the joint barrier | Both normal copies and the witness select the successor. Erase both normal copies offline and reopen the exact successor via the witness. |

Every fresh owner checks the entire file and volume, advances both and
exports cleanly. The first arm reopens again to check the final bytes.
This tests guest interruption, not physical power loss.

## Named ublk: read a fragmented range

```sh
python3 validation/power-cut/run.py "$CLI" "$KERNEL" "$BUSYBOX" "$UBLK_KO" "$ARTIFACTS" --volume-fragment-reads single
```

A KVM guest writes and syncs a 64 KiB range to a named ublk volume, then
alternates small overwrites within it, discards the last 4 KiB, and syncs
again. It detaches and exports. A fresh guest reads the whole fragmented
range with direct I/O and checks the synced data, zeroes in the discarded
block, and a guard in the next leaf. The observer counts only raw member
reads containing a marker in the original payload during that request.
Use `--volume-fragment-reads repeated` against a pre-fix package to expect
eight such reads. Both modes require clean export. The short timing sample
is diagnostic only; this gate neither counts all I/O nor compares with
OpenZFS.

## FUSE-owned Pool: refuse export with a delegated ublk attachment

```sh
python3 validation/power-cut/run.py "$CLI" "$KERNEL" "$BUSYBOX" "$UBLK_KO" "$ARTIFACTS" --mixed-export
```

In a KVM guest, keep the Linux block disk open while requesting export. The command must
return busy without initiating shutdown, unmounting FUSE, or replacing the
disk. Kill only the foreground attach command. The mounted owner must
keep the same disk serving and sync a write through the descriptor opened
before the kill. The FUSE file must still sync. After the last block
opener closes, require the disk and control slot to disappear. Export
normally, boot a second guest, and verify both changed pages and all
untouched bytes. This check needs a kernel with `TRY_STOP_DEV`.

## Recover standalone ublk after FUSE owner loss

```sh
python3 validation/power-cut/run.py "$CLI" "$KERNEL" "$BUSYBOX" "$UBLK_KO" "$ARTIFACTS" --mixed-loss-to-ublk
```

The guest syncs a FUSE file and a mounted ublk volume, kills the shared
owner, and holds the old block descriptor open. It leaves boot-local
ownership records alone. An explicit `block attach --devices` must serve the
synced volume on a new incarnation while the old descriptor still rejects
I/O. The standalone owner exports; a fresh guest checks the exact file and
volume through FUSE and ublk. This tests same-boot process loss, not physical
power loss.

## Local owner handoff while the old export reply drains

```sh
for carrier in fuse ublk; do
  python3 validation/power-cut/run.py "$CLI" "$KERNEL" "$BUSYBOX" "$UBLK_KO" \
    "$SCRATCH/handoff-$carrier" --owner-handoff "$carrier" || exit
done
```

Hold the old owner's client thread just after it sends the successful export
reply. An ordinary FUSE successor must acquire the Pool, attach the named
volume and read the synced contents while that thread is still held. Let the
old owner exit. The successor's socket and manifest must still identify it,
`pool status` must reach it, and both carriers must sync new data and export
normally. A cold guest verifies the resulting file and all volume bytes.

## FUSE-owned Pool: report failures from both carriers during shutdown

```sh
python3 validation/power-cut/run.py "$CLI" "$KERNEL" "$BUSYBOX" "$UBLK_KO" "$ARTIFACTS" --mixed-shutdown
```

In a KVM guest, sync data on the primary and secondary filesystems and the
named volume. Keep a file open on the independently mounted secondary and
hold the block disk open while sending `SIGTERM` to the local Pool owner.
On a kernel with `TRY_STOP_DEV`, the same disk must stay live and sync a
new direct write through the original descriptor. Arm one member-sync
`EIO` only after that write syncs, then close the descriptor. Require a
failed final ublk flush, removal of both ublk nodes, and an owner exit error
naming both the busy FUSE mount and the unclean ublk close. The label must
remain `ACTIVE`. A fresh guest verifies the synced data from both filesystems
and the volume and exports cleanly. This checks local shutdown after a
signal, not ordinary busy export, clustered fencing, or unsynced data.

## Clean ublk flush: fence the shared Pool on a member sync error

```sh
python3 validation/power-cut/run.py "$CLI" "$KERNEL" "$BUSYBOX" "$UBLK_KO" "$ARTIFACTS" --clean-ublk-flush
```

Use the unstripped installed CLI and GNU `nm`. The guest syncs the root
filesystem and named volume, then issues a clean flush on the open ublk
disk. One arm injects `EIO` into the raw member's `fsync` on that flush's
stack. The clean flush must return `EIO`. The same disk must refuse the
next flush and direct write, and Pool status must report `ReopenRequired`.
Without injection, the write and flush must succeed. Fresh guests verify
the exact file and volume contents after both VM cuts and export cleanly.
This does not test a physical power cut or standalone attachment.

## Joined root close: fence the attached volume after a failed final barrier

```sh
python3 validation/power-cut/run.py "$CLI" "$KERNEL" "$BUSYBOX" "$UBLK_KO" "$ARTIFACTS" --joined-root-close
```

In one KVM guest, sync both the mounted root and a named ublk volume, externally
unmount the root, and close its joined carrier through `filesystem umount`.
The clean control must keep the original ublk descriptor writable: a new direct
write and flush must acknowledge and survive guest loss. Repeat from a fresh
member, inject `EIO` into the root carrier's final member sync, and require the
original close error. The same ublk descriptor must then refuse both flush and
write with `EIO`, while pool status reports `ReopenRequired`. Kill the guest
without clean shutdown. A fresh guest must recover the previously acknowledged
file and volume bytes and export cleanly. This checks the process-local shared
Pool fence after an uncertain local barrier, not clustered leases, physical
power loss, or which candidate bytes reached media.

## Underwidth mirror: fence the shared owner after a failed joined root close

```sh
python3 validation/power-cut/run.py "$CLI" "$KERNEL" "$BUSYBOX" "$UBLK_KO" "$ARTIFACTS" --underwidth-root-close
```

This test takes one present member of a two-member mirror administratively
`Offline`. The mounted filesystem rejects a new write, but both carriers
return the exact acknowledged bytes. Close the joined root while holding the
original ublk descriptor. If the member sync succeeds, readmission restores
writes on that descriptor. If the member sync returns `EIO`, root close must
return the original error, the owner must report `ReopenRequired`, and both
readmission and ublk flush and write must fail. After a VM cut, recover the
exact acknowledged bytes in both cases. In the error case, also verify the
excluded member remains `Offline` and a fresh owner can readmit it. This
checks administrative degradation, not missing-media rebuild or power loss.

## FUSE-owned Pool: retain a detached secondary close error across export retries

```sh
python3 validation/power-cut/run.py "$CLI" "$KERNEL" "$BUSYBOX" "$UBLK_KO" "$ARTIFACTS" --secondary-close
```

In a KVM guest, sync both filesystems and the volume. A normal export with
an open file on the secondary must refuse without unmounting it. Unmount
that secondary normally, then fail its final member sync during the next
export while an open file keeps the primary busy. The owner must report
both errors. Close the primary file and retry: shutdown must still report
the secondary close failure and leave the label `ACTIVE`. A fresh guest
verifies the previously synced bytes from both filesystems and the volume,
then exports cleanly.

The FUSE abort fix changed the child-close diagnostic; the existing gate
stopped even though `cbf740f1e` still reported the child sync error and the
busy root. `0a7303ef7` restores the diagnostic without weakening the gate.
The exact installed `0a7303ef7` package passed refusal, failed retry with
`ACTIVE` labels, and exact recovery and export in a fresh Linux
`7.0.0-44-generic` guest. The root and child FUSE abort and normal mixed
export checks also passed on this package.

| Evidence | SHA-256 |
| --- | --- |
| Landed source archive | `02b6282285d45ac99035654478ac20ff62206dc4909261cd0d17cdb712dfc959` |
| Installed CLI | `6ef7e21e1d09511b877adff1156b201be64994361ee71aab59100ff69b756278` |
| Failed export retry console | `0f0eb834c19405b6fb3bf91a29f60a6719028243e54d8141c08b7d93d0b8e559` |
| Fresh guest recovery console | `b07cab2be4b6c75b063b0743d6ec2431bafd13509bf4ec3e3d7d8895d592cfc4` |

## FUSE-owned ublk: recover after the shared owner is killed

```sh
python3 validation/power-cut/run.py "$CLI" "$KERNEL" "$BUSYBOX" "$UBLK_KO" "$ARTIFACTS" --mixed-loss
```

In a KVM guest, sync both carriers, hold the old block descriptor open, then
kill the shared owner. A timed read through that descriptor must return `EIO`
or observe a retired zero-capacity disk; neither a hung read nor a successful
read of data passes. Without deleting the old slot, unmount the disconnected
FUSE mount, mount the Pool and attach a fresh disk in the same boot. Check
both acknowledged datasets, make another durable update on each, and export.
A second boot verifies both updates and the untouched bytes.
Use `--mixed-retire` to repeat the owner kill five times in one boot. Each
reattach must leave one control slot, and attaching a sibling must preserve
the live disk and its data.

## Named ublk: refuse I/O on a fenced Pool owner

```sh
python3 validation/power-cut/run.py "$CLI" "$KERNEL" "$BUSYBOX" "$UBLK_KO" "$ARTIFACTS" --ordinary-ublk-fence
```

A standalone named ublk owner acknowledges two 4 KiB pages. A live resize of
an unexported sibling volume enters that same Pool owner. The hook lets the
selecting sync complete, verifies both new selectors and their witness, and
returns `EIO` instead of completion. The resize reports an uncertain outcome.
Readback of
the acknowledged bytes still works, but the clean flush and another 4 KiB
write must both return `EIO` before the host kills the VM. Text and JSON
status must report `ReopenRequired` without changing the owner state or member
health. After recovery, the fresh owner reports `ReadWrite`.

A separate KVM guest mounts ordinary FUSE and injects the same lost sync
completion on a sibling resize. It reads the acknowledged files and checks
both status formats before the cut. A cold writable mount recovers exact
bytes, writes a new file, exports, and reopens it byte-for-byte.

A cold boot uses ordinary `block attach --devices` to recover the Pool and
start a new disk, without mounting FUSE. The standalone attachment checks
both pages, acknowledges a new write, and detaches cleanly. One more cold boot
verifies the new bytes and the unchanged guard page. Because this fault
preserves the selected successor on media, each recovery arm also attaches
the sibling and checks its new 12 MiB size and zero-filled tail. The test
does not claim to recover the previous kernel's ublk device across reboot.

Add `--raw-inventory-fence` on a kernel with `TRY_STOP_DEV` to run a separate
standalone fault on a 16 MiB member. The injector fails the first selector
write for an online inventory checkpoint. Status must report `ReopenRequired`;
flush and write must return `EIO`. After the VM cut, the new disk must recover
both acknowledged pages and sync a replacement. Send `SIGTERM` while a client
holds the disk open beyond the drain deadline. The owner must keep serving the
same disk, refuse `pool export` with `EBUSY`, and sync another direct write
through the held descriptor. Once it closes, the owner must exit successfully,
release both ublk nodes, and leave the Pool `EXPORTED`. A third boot verifies
the last synced page and its guard and exports normally. This variant does not
run the sibling-resize fault above.

Use `--raw-span-mate-fence serial-seal` or
`--raw-span-mate-fence inventory` with `--ordinary-ublk-fence` to remove the
raw-span selector copy that the next first write would leave untouched. The
same named ublk attachment then churns until the corresponding span transition
is due. It must return `EIO`, report `ReopenRequired`, and leave the exact
surviving predecessor and erased mate unchanged. After the whole VM is cut, a
fresh owner must recover the acknowledged live pages and the preexisting
snapshot exactly. The serial arm uses an ordinary 128 MiB append span; the
inventory arm uses a pressured 16 MiB member. Neither arm changes a receipt
selector or removes physical power.

Use `--raw-span-cold-repair` with `--ordinary-ublk-fence` to open a pool
with one span selector erased. Erase the observed survivor after the real
ublk attachment is serving but before its first mutation. The original
descriptor must report `EIO` and keep its already acknowledged data readable;
neither selector may be reconstructed. After a whole-VM cut, a new owner must
refuse to attach without changing the image. An independent one-copy control
repairs and accepts a new durable write on that same attachment; a fresh boot
checks the new write, existing live data, and retained snapshot.

The same arm loses the original survivor during the repair mate's sync. The
live owner must fence before acknowledging a mutation and leave the newly
repaired mate intact. After an independent VM cut, the repaired copy must
recover the previously acknowledged live and snapshot bytes.

Use `--raw-receipt-cold-repair` with `--ordinary-ublk-fence` to lose the
original receipt selector during the sync of its repaired mate. The repaired
slot would be overwritten first by the next selection. The owner must fence
on the original open device, leave the repaired witness intact, and recover
exact live and snapshot data from it on a separate boot. A no-fault one-copy
control must repair and acknowledge a new write, then recover it after a VM cut.

Use `--raw-receipt-final-witness` with `--ordinary-ublk-fence` to erase the
first newly selected receipt copy during the second selecting sync. Both
copies had named the successor; the sync persists the second copy and the
erasure together. The original descriptor must report `EIO` and reject
later writes and flushes while retaining exact prior acknowledged bytes.
After a whole-VM cut, the erased record must remain empty. A separate boot
must recover from the survivor, including the newly selected but unacknowledged
page, previously acknowledged pages, and the retained snapshot. A failed
flush does not guarantee rollback.

Also add `--raw-inventory-receipt-fence` to replace one canonical receipt
selector with an authentic preceding copy at the live inventory predecessor
read. The owner must report `ReopenRequired`; flush and write must return
`EIO`. The host kills the guest, checks that the original inventory and
unequal receipt choices survived, and runs two independent recovery boots:
read the exact prior guards, sync a successor and cleanly detach; then read
back the successor. This deliberately changes the test member, not the
receipt payload.

On the next boot the test kills just the standalone owner while a consumer
keeps the Linux block device open. Ordinary FUSE mount must refuse rather
than claim that Pool. Named attach must recover the same disk sequence and
return the exact two pages through the original descriptor. After that
descriptor and the recovered owner close, FUSE must mount and export cleanly.

Add `--standalone-export busy` on a kernel that advertises ublk
`TRY_STOP_DEV`. Hold the disk open and require `pool export` to return busy
without replacing the disk. Read through the original descriptor and sync a
new direct write while it is still open. Then close the descriptor, export,
reattach and verify the exact new bytes and unchanged guard.

On a guest whose driver supports the attach profile but lacks
`TRY_STOP_DEV`, use `--ordinary-ublk-startup no-safe-stop`. A standalone
attach must refuse without creating a Linux disk, taking Pool custody, or
changing member bytes. An attach through either a read-only or writable
FUSE owner also refuses. Check the member hash under the read-only owner,
then sync a new file under the writable owner, export and verify exact data
after a fresh boot.

Add `--standalone-export retired` on a safe-stop kernel to fail the first
export label write after Linux deletes the old disk and control slot. Require
export to fail, then attach by name in the same boot. The new disk sequence
must differ; the new disk must return the last synced page and its unchanged
guard, and the next export must succeed.

Add `--standalone-export retired-short` to let the first export label write
change a prefix before returning `EIO`. Require both redundant label regions
to match their pre-export bytes exactly before reattaching. The fresh disk
must return the acknowledged page and guard, then export cleanly.
`--standalone-export retired-rollback-sync` also fails the rollback sync.
The reply must report both the original write error and the unconfirmed
rollback, even when the bytes already match on readback. Each arm checks
the acknowledged bytes again in a separate cold guest.

## Mounted filesystem snapshot retention

```sh
python3 validation/power-cut/run.py "$CLI" "$KERNEL" "$BUSYBOX" "$ARTIFACTS" --ordinary-fuse-snapshots
```

On an ordinary raw-member Pool, create eight snapshots containing distinct file
contents, sync a newer live version, then kill the KVM guest. A fresh writable
mount must extract and scrub all eight before deleting one and exporting. A
fresh read-only mount must extract and scrub the seven survivors, refuse the
deleted name, and read the exact live version. This gate does not fill the Pool
or simulate loss of device cache contents.

## Named volume snapshot scrub

```sh
python3 validation/power-cut/run.py "$CLI" "$KERNEL" "$BUSYBOX" "$UBLK_KO" "$ARTIFACTS" --volume-snapshot-scrub
```

Compare the exact retained snapshot before and after a one-byte error in
its old-only payload. In both guests, run `snapshot scrub` through the
standalone ublk owner and then the FUSE owner. Require a failing exit and
report for the damaged capture, unchanged member hashes across scrub, exact
live block bytes without replacing the Linux disk, and a passing filesystem
snapshot on the same Pool. No repair is attempted.

Use `--volume-scrub` to check the live and retained volumes together. Damage
one generation at a time: only the scrub of that generation may fail.
Check the live disk sequence, the unaffected guard page, and the unchanged
member hashes across both commands. The damaged live page must return `EIO`.
The FUSE owner must still verify the filesystem snapshot and export. Two more
arms damage only the placement receipt for a retained or live payload after
each owner starts. Only the affected generation may fail scrub. A direct read
of the live page still returns exact bytes in the retained fault arm, and
returns `EIO` in the live fault arm. The guard page stays readable in both.
Both owners must leave the damaged media unchanged. The fixture restores
the original receipt byte before closing each owner.

Use `--volume-scrub-mirror` for the intact and two payload-damage boots on a two-copy mirror.
Damage the retained payload on the first member and, in a separate boot, the
live payload on the second member. Only the affected generation may fail
scrub; a direct block read must still return exact live bytes from the
surviving copy. With the root filesystem mounted, check all three scope labels
and exit codes in text and JSON, first with the volume attached read-only and
then after detaching it. The clean root filesystem must pass `pool scrub` in
either case, even when a named-volume scrub fails. Hash both members across
the scrub calls to rule out repair.

### Installed scrub scope on 29a174f2f

The default package from published `29a174f2fcfb577dea2a078cc314a4da8100ff6d`
passed all three mirror boots and all five singleton boots on KVM with the
packaged Linux 7.3.8 kernel. The disconnected receiver verified 28 closure
paths, refused eight invalid transfers, and passed the three default local
recovery gates. The same scrub runner stopped on the healthy seed of the
older installed `ce79635929f89bddcbdf0e6ef603c3ea9e75faa6`: its retained-volume
snapshot report passed without the expected scope.

On the mirror, a healthy mounted filesystem passed even when a named live
volume or its retained snapshot failed. The named checks identified the
failing generation in both formats, with the read-only ublk device attached
and after detach. The surviving copy supplied the exact live bytes, the disk
sequence did not change, and neither member changed during scrubs. A request
for a missing snapshot of a known volume failed with the retained-volume
scope. A request with an unknown source failed with JSON `scope: null` and
no text scope. Filesystem snapshots still passed their existing checks.
The singleton runs also refused the corrupted live page with `EIO` and
kept the unaffected bytes readable. This is not a whole-Pool verification
or evidence of repair.

Rocq 9.0.1 checked [`SnapshotScope.v`](../../proofs/local-root/SnapshotScope.v)
without added assumptions. It models what scope may be reported once the
source type is known; it does not prove which blocks the mounted code reads.

| Evidence | SHA-256 |
| --- | --- |
| Offline receiver log | `def60a1c8b98f89e14cebdb32b0fdaa44cf5555c70d2136b8c6f9f48013887bf` |
| Mirror runner log | `d7bdc1c48a4be4323cdc1efc03b11eaea67fe86f525d23ca8014c07d8196ff1f` |
| Singleton runner log | `c77c6a6cbcf249f38a1a6847571b313b0b33f719ae1fbe428682662da4029327` |
| Older seed console | `a65c96a5907e40fa91ace629902538fd328a68ecd3a5c4aa57a0fc99fa7b31a1` |
| Model check log | `7c3c30c8323cd8f32efdb9a7ea0211b5b29fd5e9548d26bcb983d852233c83bd` |

## Mixed low-space refusal and reopen

Run `--mixed-pressure` on the default installed CLI. FUSE and named ublk
share one 16 MiB singleton member. The guest cycles through 32 pages per
carrier, syncing each write, with one FUSE write per eight ublk writes. It
stops at a write-time `ENOSPC` or 4,096 volume syncs and checks the exact
acknowledged bytes, holes and guards on both open descriptors. It then drains
and exports the Pool, checks the exported label, and verifies the same data
in a fresh guest. This is a safe-refusal gate, not evidence that the Pool
reused space or that the workload can run indefinitely.

Run `--mixed-resize-pressure` to check a detached-volume shrink under the
same FUSE Pool owner. After `vol detach` acknowledges close, add volumes
until catalog admission refuses without writing. Then request a shrink
from 8 MiB to 1 MiB plus two 4 KiB blocks, keeping the last mapped page.
The shrink must return `ENOSPC` without writing any member sectors. After export and a fresh boot, verify
the exact admitted catalog, the original 8 MiB geometry, and the synced
bytes and holes on both carriers.
Use `--ordinary-ublk-map` for resize, regrowth and rollback. Cut the guest
again after a cross-leaf `BLKZEROOUT` and `fdatasync`. After reopen the zeros
are exact, a neighboring hole can be shrunk away, and shrinking through the
zeroed mappings refuses without changing the member. Explicit discard then
permits shrink, and snapshot rollback restores the original nonzero bytes.

Run `--mixed-hold-pressure fuse` and `--mixed-hold-pressure ublk` to hold one
successful direct write without syncing it. The other carrier issues bounded
synced overwrites; any refusal must be at write admission, not `fsync`. The
original descriptor must then sync successfully. Both carriers are read back
live and after clean export and a fresh guest boot, including the held page,
acknowledged overwrite prefixes, guards, holes and geometry.

Run `--mixed-hold-pressure catalog` to add a live volume rename while the
accepted FUSE write still awaits sync. A rename with available credit must
succeed. At the low-space boundary, a refusal must write no member sectors
and preserve the last selected name. The pending FUSE write must still sync,
and the name, data and geometry must survive export and a fresh guest boot.

Add `--mixed-rename-sync-first fuse` or `--mixed-rename-sync-first ublk`
to the catalog run to keep **both** writes unsynced. Repeat each order
with `--mixed-pressure-mirror`. After a growing rename, create filesystems
until refusal, then try renames until refusal. Renames alone can recycle
space indefinitely. Neither refusal may write member sectors. Both original
descriptors must sync in the requested order. Check the surviving volume
name, every created filesystem, both writes, guards, holes and geometry
live and after export and a fresh boot. This tests low space, not a crash.

<a id="staged-pressure-on-offline-50bbd0af"></a>

All four trials passed with the CLI and Linux `7.3.8` from
[offline-verified `tidefs/tidefs@50bbd0af`](../offline-transfer/README.md#offline-verified-50bbd0af).
The 16 MiB singleton and the two-member mirror (10 MiB per member) each
passed both sync orders. After the initial growing rename, filesystem
creation and another rename were refused without writing member sectors.
The original file and volume descriptors then both synced. A fresh guest
verified the exact selected names, bytes, holes, guards, and volume size.
These were clean exports, not power cuts or sustained refill tests.
Rocq checked all nine `PublicationBudget.v` properties before the trials;
the model checks supplied bounds, not the physical cost of the closure.

| Artifact | SHA-256 |
| --- | --- |
| Model check log | `dab35e12ad894f8235e5d94338850654671390026e67668e8620337db59eca7a` |
| Trial log with per-arm hashes | `b3c6692f994e6a95d0a05859da30acec849409c972a86ceda1aade6e53be4df0` |

Run `--mixed-hold-pressure property` to first select a Pool worker limit,
then change it repeatedly while holding a FUSE write and after write-time
ublk `ENOSPC`. The property refusal must write no member sectors. Live
`pool get` and a fresh guest must see the previous limit; the held write must
still sync. Add `--mixed-pressure-mirror` to check both members.

Run `--mixed-hold-pressure snapshot` to create a named volume snapshot before
pressure, then attempt more snapshots with the FUSE write held. The first
refusal must return `ENOSPC` without writing any member sectors. The held
write must still sync on its original descriptor. Both carriers and the
snapshot inventory must match after clean export and fresh import; the
refused snapshot must not exist.

Run `--mixed-hold-pressure filesystem-snapshot` with the same packaged CLI
and Linux ublk module. After synced overwrites on both carriers, hold an
accepted write on the named ublk descriptor. Take snapshots of the mounted
filesystem until the first `ENOSPC`. The refusal must write no member
sectors. Sync the held write on the original descriptor, verify both
carriers, export, and boot a fresh guest. Recheck the exact selected names,
the retained file bytes, the absence of the refused name, and both carriers.

Run `--mixed-hold-pressure volume` and `--mixed-hold-pressure clone` to
exercise sparse volume creation and writable clone creation in the same gate.
The first refusal must write no member sectors. Reopen must show the exact
prefix of selected names and the source snapshot, but not the refused name.

Run `--mixed-hold-pressure create` to publish an initial filesystem while
holding a FUSE write. At the first `ENOSPC`, no member sectors may be written.
After syncing the held write and exporting, the fresh guest verifies the
exact selected names and mounts the initial control filesystem read-only.

Add `--mixed-pressure-mirror` to the catalog rename, initial filesystem
create, mounted filesystem snapshot, named volume snapshot, sparse volume
create or clone gate to run it on two raw replicas. The refusal must leave
both members' written-sector counters unchanged.
With `--mixed-pressure-mirror --mixed-hold-pressure resize`, fill the catalog
up to its first refusal, then try to shrink a detached 8 MiB sibling while
the FUSE write is still held. Require `ENOSPC` before any writes to either
member. After syncing the original FUSE descriptor, attach the sibling and
check its Linux disk size and the last mapped page. The shrink target
leaves that page in bounds so the refusal exercises Pool space admission,
not the mapped-tail check. Repeat those checks in the fresh guest.

## Local import after PID reuse

Run `--import-pid-reuse fuse` and `--import-pid-reuse ublk` with the packaged
CLI and matching Linux ublk module. The disposable guest kills the actual
owner after sync, then respawns an unrelated process at that exact PID. FUSE
must reopen the acknowledged files and export. A dead standalone ublk claim
must still refuse FUSE takeover; named ublk must recover the same disk
sequence, verify the synced page and guard, close, and reopen cleanly. The
unrelated process stays alive through recovery. No host PID allocator or
physical disk is changed.

## Standalone named ublk: lose receipt selectors after acknowledgement

```sh
python3 validation/power-cut/run.py "$CLI" "$KERNEL" "$BUSYBOX" "$UBLK_KO" "$ARTIFACTS" --ordinary-ublk-receipt-witness
```

Kill two guests starting from the same formatted member and snapshot. Cut
one after a direct volume write and sync. Cut the other at the second
normal selector write, before it issues I/O or reaches the shared barrier.
Read the raw sectors to distinguish two outcomes: if the first write
survived, recover the successor; if not, recover the predecessor even
though the successor witness is present. Verify the live volume and snapshot
in both cases. If the cut preserved no successor normal copy, test the
split pair separately: copy the cut image and insert only the exact first
normal selector from the acknowledged control. This is a constructed media
state, not an observed power-loss outcome.

On copies with a split pair, damage either the selected receipt body or
its record digest. TideFS must refuse rather than reopen the predecessor.

From the acknowledged member, check the exact live and snapshot bytes
with either selector erased independently, and then with both erased so
only the disjoint witness remains. With all three erased, require an error
that no receipt choice authenticates. For both refusal cases, two
standalone attach attempts must publish no disk and leave the member
byte-for-byte unchanged. A separate arm erases the live predecessor's mate that the next write
would leave untouched. On the same ublk attachment the new flush and a
later write must fail with `EIO`. The only surviving selector must remain
byte-for-byte unchanged before cutting the VM. A fresh boot verifies the
acknowledged predecessor and the snapshot.

The clean control issues the same flush without a pending write. It must
refuse after live selector loss, leave the surviving selector and witness
unchanged, and accept the flush on a healthy member. After separate guest
cuts, verify the entire live volume and snapshot, including holes, and
complete another synced write. These tests do not erase raw span selectors
or remove physical power.

A separate clean flush damages only the selected receipt body, leaving all
three selectors intact. The original ublk descriptor must return `EIO` for
the flush and later mutations without changing the damaged member. After
killing the guest, two cold attaches must refuse without writing or creating
a disk. A separate control copy with the injected bit restored must recover
the exact live and snapshot bytes and accept another synced write.

Run `--clean-raw-root` to damage the selected Pool root instead, leaving
the receipt and all three selectors intact. The clean flush and later
mutations must fail on the original ublk descriptor. Cold attach must
refuse twice without changing the image or creating a disk. Restoring
only the flipped bit on a separate copy must recover the entire live
volume and snapshot, including holes, and allow another synced write.
The healthy arm must acknowledge the clean flush and recover the same
bytes after a separate guest cut.

Run the same clean check on a two-member raw mirror with
`--clean-mirror-receipt`. It erases a live selector on each member in
separate runs and checks that every surviving choice on both members is
unchanged. A distinct healthy mirror run must still acknowledge the flush.

Add `--mirror-receipt-body` to damage only the selected body on the first,
second, or both members in separate guests. The clean flush must return
`EIO` and fence later mutations on the original descriptor. Both raw images
must stay unchanged except for the injected bit faults. Two cold attach
attempts must refuse at the exact damaged receipt without writing or creating
a disk. With only the injected bits restored on separate copies, all 8 MiB
of live and snapshot bytes must match and another synced write must succeed.

## Interrupted standalone ublk startup

```sh
python3 validation/power-cut/run.py "$CLI" "$KERNEL" "$BUSYBOX" "$UBLK_KO" "$ARTIFACTS" --ordinary-ublk-startup recover
```

Kill the foreground owner first before Linux allocates a slot, then after
Linux starts the disk but before TideFS publishes its exact incarnation.
Require ordinary FUSE import to refuse while the dead carrier retains Pool
custody. Retry the original volume by name, verify its synced pages, and
export cleanly. After the second kill the new disk must have a different
Linux disk sequence. This test leaves the guest running; it does not cut
power or qualify a partially acknowledged I/O request.

The recovery gate also refuses a different name without changing either
boot-local record, before letting the original volume recover.

Use `--ordinary-ublk-startup cross-name` to cut the VM after a standalone
volume sync. On the next boot the Pool is ACTIVE but has no claim. Attach a
missing name and check that no disk, claim, or media change survives refusal.
The correct name then reopens every volume byte and exports cleanly.

Use `--ordinary-ublk-startup host-refused` to hide the real control node
in the guest. Two attaches must refuse without creating an import claim,
startup record, or disk, and the member hash must stay unchanged. Restore
the node, verify the previously synced pages, then write, sync, detach,
and reattach to verify the new pages.

Use `--ordinary-ublk-startup released-record` to kill a standalone owner
just before it removes its published record, after Linux deletes the disk
and the Pool releases its claim. Sync a file through FUSE, then kill the
FUSE owner without rebooting. An unrelated disk reusing the old number
must stay exact and keep its disk sequence when attach refuses. Once that
disk closes, attach must allocate a fresh disk and read the full 8 MiB
volume exactly. Check clean export and then the FUSE file in a fresh guest.
`released-record-blocked` checks the old package's refusal after the slot
is gone. These are owner cuts, not a physical power-loss test.

Use `--ordinary-ublk-startup queue-refused` to reject zero and out-of-range
queue settings. A standalone refusal must not change the member, label,
claim or startup record. Both standalone and mounted owners refuse
when Linux grants only two of eight requested queues and remove the
unstarted disk. The fresh standalone refusal must return the Pool to
`EXPORTED` with no claim or startup record, so FUSE can import without
first retrying the named volume. A valid mounted attach, synced write,
detach, export and exact standalone reopen must then succeed.

Use `--ordinary-ublk-startup queue-open-refused` for the same sequence
with an added queue open failure on the mounted owner. The attach must
report `EIO` and Linux must remove the unstarted slot. A valid retry then
syncs and reopens exact data; the first refusal must not prevent a clean
Pool export. The retained-startup and standalone sibling close-error gates
still cover uncertain recovery and a failed final barrier separately.

Use `--ordinary-ublk-startup allocation-refused` to hold the real
allocation lock across a failed attach and then inject `EIO` while
pinning a newly allocated slot. The first refusal must leave no slot;
the second must remove the unstarted slot. Check both original error
messages, a successful retry and clean export, then exact block pages
and file contents through fresh owners.

## Standalone named ublk siblings

```sh
python3 validation/power-cut/run.py "$CLI" "$KERNEL" "$BUSYBOX" "$UBLK_KO" "$ARTIFACTS" --ordinary-ublk-siblings recover
```

With no FUSE mount, attach two volumes to one local owner. Check that a
normal export refusal preserves both live disks and further synced writes.
Kill only the owner. Recover the original disk, require a different sibling
incarnation, and verify that a direct write through the old sibling's open
descriptor fails without changing either volume. On a kernel with
`TRY_STOP_DEV`, hold the replacement sibling open and signal the original
owner. Verify that the sibling retains its disk sequence and can sync a
direct write through the held descriptor. Then close it and require both
foreground commands to report a clean stop. Reopen both volumes in a fresh
guest and check the exact acknowledged bytes. This is not a power-cut test.

Use `--ordinary-ublk-siblings close-error` to fail a sibling worker's final
member sync. Both foreground commands must report the error, and the Pool
label must remain `ACTIVE`. A fresh guest must read the previously synced
bytes from both volumes and stop cleanly.

Use `--ordinary-ublk-siblings space` to hold an unsynced sibling write
while writing one 4 KiB page in each of 512 map leaves on an 8 MiB Pool.
Sync both volumes, kill QEMU after both syncs return, then read all written
pages and the zero guards on a fresh boot. The Pool must export cleanly.
This tests sparse write admission and sibling reservation isolation, not
sustained space reuse or performance.

<a id="standalone-ublk-dsync"></a>

### Cut after a synchronous ublk write succeeds or returns `EIO`

```sh
python3 validation/power-cut/run.py "$CLI" "$KERNEL" "$BUSYBOX" "$UBLK_KO" "$ARTIFACTS" \
  --ordinary-ublk-siblings dsync
```

Both arms hold a backing-member sync while an aligned `O_DIRECT | O_DSYNC`
overwrite is pending. One releases the sync normally; the other injects
`EIO` before submitting it. The host cuts the whole guest after the write
returns, before the writer closes or calls `fsync`. A fresh attach verifies
all 8 MiB: the new page after success or the prior page after this early
failure, plus the same guard page and zeros in every unwritten page. This
exercises the synchronous-write path, not native FUA. It does not require
a late failed barrier to roll back a publication that already reached media.

### Recover an interrupted receipt reservation on an ordinary ublk mirror

```sh
python3 validation/power-cut/run.py "$CLI" "$KERNEL" "$BUSYBOX" "$UBLK_KO" "$ARTIFACTS" \
  --ordinary-ublk-siblings mirror-ceiling
```

The fixture lets the first member append its new receipt ceiling, but fails
before writing the second marker. The synchronous ublk write returns `EIO`.
The fixture forces the first member's marker to disk and cuts the guest with
the writer still open. On the next boot it holds the lagging member's repair
sync and cuts the guest before a new ublk device is served. A fresh attach
checks the full prior 8 MiB image, including a guard page and sparse zeros,
then acknowledges a new write. The final boot checks the new pages and
exports cleanly. The older build refuses the deliberately split markers.

This gate tests ordinary named attachment to a complete two-member mirror
with an exact prior root on both members. It does not authorize reconstruction
from missing or corrupt markers, or test host power loss.

Use `--ordinary-ublk-siblings mirror-ceiling-readonly` to check a second,
read-only volume before repairing the split. The guest reads the full image,
checks write refusal and exports. The host checks both member images are
unchanged before running the writable recovery and successor checks.
`mirror-ceiling-readonly-refusal` tests an older CLI that cannot serve the
read-only volume at this boundary.

### Recover the same interrupted reservation through a mounted owner

```sh
python3 validation/power-cut/run.py "$CLI" "$KERNEL" "$BUSYBOX" "$UBLK_KO" "$ARTIFACTS" \
  --ordinary-ublk-siblings mirror-ceiling-mounted
```

This adds two synced files and a directory sync before the failed `O_DSYNC`
write. After the first cut, standalone ublk reads a read-only sibling. A new
guest then imports the same mirror read-only through FUSE and attaches the
**original** volume through that owner. It checks both files, the full 8 MiB
volume, and refusal of a create and a block write. The host compares SHA-256
hashes of both whole members after each export against the first cut.

The next boot imports writable. The injector waits for the lagging member's
receipt marker header before holding its sync, so a label sync cannot trigger
the second cut. Neither the mount nor the disk may be visible at that cut.
After a fresh import the guest checks both files and the entire old volume,
syncs a new file, its parent and two new volume pages, and exports. The last
boot verifies all three files and both new pages. This tests VM loss, not
physical power loss or a concurrent change to the roster.

The unchanged runner passed all six boots using the [offline-installed
`tidefs/tidefs@04260319` package](../offline-transfer/README.md#offline-verified-04260319)
on packaged Linux `7.3.8`. Both read-only exports left both member
images byte-for-byte unchanged. The second cut held the lagging member's
receipt sync. The next boot recovered the previous files and the volume,
and the final boot recovered the successor file and volume writes.

| Evidence | SHA-256 |
| --- | --- |
| Carrier log | `36405fc7bee9e83fd605b8ab215553bc11f6983905d55cf736a75ff3da62c3ce` |
| Six-boot console manifest | `18a3a0df4772f11385c2ffe825c47f17c00b278de7dde3e1a14ea12c119a36d0` |

Before the run, Rocq 9.0.1 rechecked [`ReceiptCeiling.v`](../../proofs/local-root/ReceiptCeiling.v),
including the old ceiling for read-only access and receipt coverage for
mounted recovery. The model assumes a verified roster and authenticated
markers; the guest checks exercise the actual import, repair, and export.

<a id="standalone-ublk-admin-close"></a>

### Keep the Pool claim until standalone admin I/O stops

```sh
python3 validation/power-cut/run.py "$CLI" "$KERNEL" "$BUSYBOX" "$UBLK_KO" "$ARTIFACTS" \
  --ordinary-ublk-siblings admin-close
```

The fixture syncs a named volume and reattaches it read-only so shutdown
has no writable final flush to hide the race. It holds a live volume scrub
inside a member read, then exports the pool. Once Linux removes the disk,
the import claim must still exist and the export client must still wait.
After release, the scrub stops with the shutdown diagnostic, export
completes, and a fresh attach verifies the seeded data.

<a id="grouped-flush-guest-cut"></a>

### Cut after two grouped standalone FLUSH replies

```sh
python3 validation/power-cut/run.py "$CLI" "$KERNEL" "$BUSYBOX" "$UBLK_KO" "$ARTIFACTS" \
  --ordinary-ublk-siblings group-cut
```

The fixture seeds three 8 MiB named volumes on one raw member and stages
one direct 4 KiB overwrite on each of the first two. A clean `fsync` on
the third volume holds a real member sync. Neither dirty request may
reply during the hold. After release, the host waits for both successes
and kills QEMU while all descriptors and the owner remain live. It then
checks that the two normal selectors and the witness agree and advanced
exactly once. A fresh guest attaches all three volumes and reads every
page using direct I/O, including the two edits, all holes, and the
unchanged guard volume.

To run the same gate on a complete raw mirror, use `group-mirror-cut`
instead of `group-cut`. The runner reads the predecessor and the three
post-cut selector copies on each member separately. Each member must
select once. The fresh guest imports both members, reads all three
volumes, and checks that the owner exports the pool on shutdown.

The Rocq model assumes one initial selection, no unrelated publisher,
and recovery through the selected root. The fixture checks the selector
and the real recovered bytes separately. This test does not measure
throughput or establish physical power-loss durability.

## Pending host requests across owner loss

```sh
python3 validation/power-cut/run.py "$CLI" "$KERNEL" "$BUSYBOX" "$UBLK_KO" "$ARTIFACTS" --owner-loss
```

This mode keeps the guest running. It opens a client descriptor and stops
its owner before issuing a FUSE `fsync` or a direct ublk write. After the
kernel shows the request pending, it kills the owner and requires an error
on that descriptor. Fresh attachments must recover the previously synced
bytes. The ublk check also verifies that the failed write's target is still
a hole. This does not cover a request whose data committed but whose reply
was lost.

## Ordinary mirrored Pool: guest loss after both carriers sync

```sh
python3 validation/power-cut/run.py "$CLI" "$KERNEL" "$BUSYBOX" "$UBLK_KO" "$ARTIFACTS" --mixed-mirror
```

This test needs KVM, a statically linked BusyBox, and an uncompressed ublk
module for the supplied kernel (or built-in ublk). Use a CLI with ordinary
FUSE and named block support. Each sync order gets its own pair of blank 128 MiB virtio disks.
With both descriptors open, the consumer syncs a sparse file and an 8 MiB
volume through one imported Pool, then syncs the directory. At that marker
the host kills QEMU, not just the owner. A fresh kernel verifies both data
sets and starts a different edit on the file or volume. The host cuts the
VM again after the edit's prepare is durable but before either member
selects it or the client sees a successful sync. A third boot must recover
the previous contents, sync a different edit to both carriers and export.
A fourth boot checks all bytes again. This tests guest loss on a healthy mirror, not loss
of a member or a physical power failure. The cut hook requires a dynamically
linked CLI.

### Partly spent file reservations on a healthy mirror

```sh
python3 validation/power-cut/run.py "$CLI" "$KERNEL" "$BUSYBOX" "$UBLK_KO" "$ARTIFACTS" --mirror-grant-cut
```

This mode uses KVM and two fresh 96 MiB raw members. Reserve 8 MiB each on
parent and child FUSE mounts and fill the named ublk volume to `ENOSPC`.
Without exporting the pool, sync the volume and spend half of each reservation
in alternating, individually synced direct writes. The host records the volume
prefix and kills QEMU with all three descriptors open. A fresh kernel checks
both balances, every file byte (including zero tails), the volume prefix, and
the first refused block. It spends the remaining grants before the host cuts
the VM again. The final boot checks the completed files and zero balances and
exports the pool. Neither cut models a torn device write or a physical outage.

Add `--mirror-grant-rebuild --jq "$JQ"` to remove the original peer after the
first cut. Recovery boots with only the survivor and a fresh same-size member.
The survivor must refuse ordinary writes, accept the scoped rebuild, and allow
a normal import with the replacement. The remaining grant spend and cold
readback run on that pair; the original peer is never reattached.

#### Both mirror arms on the disconnected 7.3.8 install

On December 12, 2026, the verified offline install of `tidefs/tidefs@5432ceb514a8921deb1b9426ba5e9362bda10a02`
passed both 96 MiB arms with its packaged Linux 7.3.8 and built-in ublk.
QA used the same installed CLI and kernel for two independently seeded
pairs in a network namespace with only loopback and a read-only `/nix`.
The rebuilt arm refused an ordinary write with the original survivor alone,
verified a replacement receipt for every rebuilt object, then reopened the
pair writable without the original peer.

Each arm recovered two 4 MiB file prefixes, a 4 MiB balance on each file
reservation, and all 63 synced 1 MiB volume blocks after the first cut.
The runner also checked the untouched file tails and first refused volume
block. After spending and syncing both remaining balances, the host killed
QEMU again. The final boot verified two complete 8 MiB files, the same
volume prefix and refused block, and two zero balances, then exported.

The earlier `6af5a2d98` package failed both arms during the resumed writes.
This run verifies the combined changes, not which individual change fixed
each failure. It does not test physical power loss or qualify performance.
Run log SHA-256: healthy
`0c5dcd9573d02738c488b41e17d4bf0dc895b8f3b94e55cde3c13eb4d3e25f74`,
rebuilt `af0f7a41d61818e1facb8f6ec1b9a2c8586cee5fa2255fdbd67b4b8ea111daa9`.

#### Repeat after retired receipts can extend the current window

Both arms passed again on the [disconnected install](../offline-transfer/README.md#linux-738-receiver)
of `tidefs/tidefs@cffc044a1c81e21c5971b67d121ff2b093fe1c3a` with its packaged
Linux 7.3.8. This revision includes `d70d2a4e1`, which allows a mirrored
append window to grow once both members have retired the current receipts.
The healthy arm finished December 12, 2026 at 23:54:56 UTC; the rebuilt arm
finished December 13 at 00:00:22 UTC. Each started with fresh 96 MiB members.

Each arm recovered the same two synced 4 MiB prefixes and all 63 synced
1 MiB volume blocks after the first cut. The rebuilt arm imported the
survivor read-only and verified all 1,996 replacement receipts before
reopening the rebuilt pair writable. The original peer stayed detached.
Both arms then spent and synced both remaining 4 MiB reservations. After
the second cut, both full 8 MiB files, the volume prefix, and the untouched
block at the refusal boundary matched. Both reservations were zero and
the Pools exported cleanly. The two per-arm logs have the same hashes as
the preceding run; combined log SHA-256:
`6c182f361883a792aa6e5271da6a6d5a8d87c5f1926f99575b58c5813c930a84`.
This verifies VM crash recovery with the combined install, not physical
power loss or sustained performance.

### Refused filesystem destroy with a held sibling write

Run `--mixed-hold-pressure destroy` on one raw member, then add
`--mixed-pressure-mirror` for a two-member mirror. A funded destroy of a
detached filesystem must succeed. After named ublk writes reach capacity
pressure, a destroy must report `ENOSPC` without writing any member when
it cannot leave credit for the accepted FUSE write. The original file
descriptor must still sync, the Pool must export cleanly, and a fresh
boot must verify both data prefixes and the retained filesystem catalog
and root. This is a pressure and clean-reopen check, not a VM cut.

Use `--mixed-hold-pressure volume-destroy` for the named ublk variant.
A funded release while the sibling FUSE write is held must leave durable
reclaim work pending rather than spend the write's credit on deletion.
The unfunded release must append nothing. Cold reopen checks the exact
surviving volume names, both write prefixes and a full guard block in a
retained named volume.

### Large mounted named-volume release

Run `--mixed-release-cursor --mixed-release-oversized` on a disposable
128 MiB singleton, or add `--mixed-release-mirror` for a two-member mirror.
It releases a volume with more objects than one idle scan can check, then
releases a smaller victim while the primary ublk holds an unsynced write.
The Pool selects several bounded plans but hands off no objects while the
write holds credit. After the write syncs, both pending counts must reach
zero. The original file and block descriptors then sync and verify more
data. A separate boot verifies those bytes and the saved file snapshot.
This tests live drain, not physical reuse under pressure; the 16 MiB test
below checks that separately for a bounded plan.

Add `--mixed-release-seal-cut before` or `--mixed-release-seal-cut first`
to the singleton to stop at the next serial descriptor. The first test
stops before writing either span selector; the second stops after the first
selector's real `fdatasync`. The host verifies the expected selector pair
(`2/2` or `2/3`) before a separate boot checks the acknowledged prefix,
untouched holes, saved file snapshot, and absent released volumes.

Use `--mixed-release-cursor --mixed-release-scrub` to park the head on a
real read pin instead of the scan limit. The installed owner pauses a live
volume scrub between owner turns. The test destroys the scrubbed volume
and an unrelated volume while a primary ublk write holds credit. After
that write syncs, the later release must make progress before the scrub
can resume and verify all 16 payload references. The pin and the original
file and block descriptors stay open through that release. A separate boot
checks the surviving live data and file snapshot after the guest cut.

### Deferred release on a mounted two-member mirror

Add `--mixed-release-mirror` to `--mixed-release-cursor` to run the same
held-write workload with two direct raw members. Add `--mixed-release-scrub`
to keep an earlier release pinned until the later release drains. The
original FUSE and ublk descriptors verify new writes before the guest cut;
a fresh guest verifies the live file, primary volume and file snapshot.

Use `--mixed-release-mirror-cut` instead of `--mixed-release-scrub` to kill
QEMU after the first member syncs the retirement prefix but before the
second member retires its copies and the owner selects the successor
cursor. The separate boot verifies the acknowledged primary volume,
prior file bytes and snapshot, confirms that the victim name is gone, and
exports the Pool. The mirror cases have spare space: they establish live
retirement and recovery, not that retirement was necessary for the new write.

### Physical reuse after mounted named-volume release

Add `--mixed-release-mirror` to `--mixed-release-reuse` for a matched pair
of fixed 16 MiB raw members. Require an `ENOSPC` refusal before admission
with the victim retained. On a separate pair, require both inventories
to advance without reopening, and check that the new 64 KiB payload
physically overlaps a previously observed victim payload on each member.
The cold guest checks the live volume, file and snapshot. Use the separate mirror
retirement cut above to cut earlier, during the split deletion handoff.


Run `--mixed-release-reuse` on a disposable 16 MiB singleton member. Both
arms sync 120 direct 64 KiB writes to a separate victim volume, then 97 to
the primary volume. The retained-victim arm must refuse the next new 64 KiB
write with `ENOSPC`. The release arm destroys the victim after the first 72
primary writes, while an additional primary write is held unsynced. That
write must sync on its original descriptor. The test waits for both raw
inventory selectors to advance, not just for the logical object count to
fall. It completes the remaining writes and the new allocation without
closing the primary descriptor or changing the FUSE mount.

The host kills QEMU after both original handles verify their live bytes. It
compares the new 64 KiB raw frame with offsets and births observed while the
victim was still live and requires an overwrite of the victim's former
payload range. A separate boot verifies the full primary volume, mounted
file and saved file snapshot, confirms that the victim no longer exists,
and exports the Pool. This is a guest crash test on a local singleton, not
physical power-loss, mirror, native, cluster or performance qualification.

Add `--mixed-release-inventory-cut` to vary the crash point. The two arms
stop before the first selector write and after its real `fdatasync`, while
the original primary descriptors remain open and before any refill write.
The host checks the selector generations on the killed member (`2/2` and
`2/3`). A fresh boot verifies the acknowledged primary volume prefix, its
untouched holes, the live file and its snapshot before completing the
allocation. The test checks the repaired or advanced selector pair and a
third boot verifies the new bytes. The allocation after each cut uses a
new attachment; the uncut release arm separately proves same-handle reuse. Add
`--mixed-release-mirror` for the same two cuts on fixed 16 MiB members.
The host requires member B to stay at `2/2` at both cuts. In each mode,
the new payload has to overlap a pre-release victim birth on every member.

### Guest loss after the sixth refill

On the authorized Linux QA VM, a disposable QEMU/KVM guest used a 16 MiB
virtio block member with `cache=none`, Linux `7.0.0-44-generic`, and the
`89b8c5377` CLI. The foreground FUSE owner held a 505-block file reservation
and kept one ublk attachment open through six destroy/refill rounds. Each
replacement comprised 128 synced 64 KiB writes. Both Strict and Writeback
paused as soon as the sixth replacement's last `fsync` returned. The host
killed QEMU at that serial marker, with no final readback, detach, or export.

The host scanned the stopped guest's member image before any new import.
All 128 final payloads were present. In each profile some payloads had a
higher birth and occupied a range used by the fifth incarnation. A fresh
read-only import checked both 8 MiB volumes (including the surviving
volume's holes), all 505 reservation blocks, and the guard's bytes, inode,
mode, owner and xattr. SHA-256 of the entire member was unchanged after
read-only export. A separate writable boot verified snapshot rollback and
that the replacement remained exact. A cut after whole-volume live
readback and detach of the replacement also passed in both profiles.

QEMU loss removes guest memory and all guest owners. The host and backing
storage stayed powered; this does not model loss of their volatile caches
or certify a physical power cut. No performance claim follows from the run.
The CLI SHA-256 is
`ba5ec1d695b394ffe025b36be2a97c33c6a5ff6562f69cfb5c7e5fe826ffdf49`.
Console and fixture archive SHA-256:
`82880cf55b97987a0e76cee8883d72539a28505a9a9fbe8ba0541783cb55cc6a`.

### Cut at the receipt decision

`--mixed-receipt prepare` names the default cut for a replicated mirror:
stop after durable prepares on both members but before either member can
select. Reopen must keep the previous state.
Use `--mixed-receipt select` to stop after the first selector is durable but
before a client sync acknowledges. Reopen must finish that exact successor.
In the file-first selection arm, the runner first damages the other member's
prepared receipt and checks that read-only import refuses without modifying
any member. It then restores the byte and verifies recovery. Both phases
advance both carriers and verify exact data after export and a new kernel.

For `--mixed-mirror --mixed-receipt select --require-mirror-batch`, add
`--mixed-receipt-witness` to hold the second member before activation in the
volume-first arm. The first member must have synced both selecting copies
with an exact match to its witness. The runner erases those copies with the
guest off. Cold import must recover the exact ublk successor using the
witness and the lagging member's prepare, then advance both carriers and
export. This injects metadata loss into disposable VM images; it does not
simulate physical power loss.

For `--mixed-mirror --mixed-receipt select`, add `--standalone-target-probe`
to test refusal before writable recovery. After the volume-first cut, two
standalone attaches for a nonexistent volume must fail without creating
an ublk device or changing either member image. A fresh boot then attaches
the real volume from those same images, checks all 8 MiB including holes,
and detaches. The subsequent mounted checks sync new writes through both
carriers and verify exact cold recovery.

For the direct two-member mirror, add `--require-mirror-batch` to either
receipt phase. Before permitting the cut, the hook must see a single write
on each member containing the complete root frame, its prepared receipt,
and the zero tail. The root may follow complete dependency/receipt pairs
in the same write. Both writes must have a successful member sync before
the cut. This checks that the cuts exercise the batched path rather than
its serial fallback.

Add `--mixed-erasure` to run the same boundaries on a three-member `2+1`
Pool, or use `--mixed-erasure-3plus1` for four members with `3+1`.
Before recovery the guest checks the layout on every member label. Without
`--mixed-receipt`, the erasure test cuts after the root-header shard reaches
its placement-selected device and its data barrier returns, not after a full
root is written to a particular mirror member. Build the tested CLI with `block-volume,tidefs-local-object-store/distributed-repair`
for the erasure arm. These are QEMU interruption tests, not physical power-cut
or missing-member acceptance.

### Inventory evidence at a cut

The host probe distinguishes a plain span seal, a full inventory, a full
inventory with held workspace, and a selected delta tip. A delta tip does
not satisfy a full-inventory checkpoint witness. The guest omission probe
scans rows only for a settled, unheld full singleton inventory: a missing
row in a delta says nothing about the live rows inherited from its base.
These probes do not authenticate or replay the chain. The existing cold
import and exact-byte checks still establish the recovery outcome.
