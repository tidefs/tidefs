# Two-disk pack publication power cuts

Run this on disposable x86-64 Linux. The harness kills QEMU, not the host. It
creates two fresh 64 MiB image files for each cut, formats them as independent
ext4 filesystems, and preserves both images and console logs. It accepts no
existing disk or device path. Allow at least 768 MiB for images plus build and
initrd space. The cold boot uses the same two images without reformatting.

Build `canonical_block` (`cargo test --locked -p tidefsctl --features
block-volume --test canonical_block --no-run`) and use its matching
`tidefsctl` binary. The CLI must be passed by the absolute path recorded at
compile time. Use a matching Linux kernel and `ublk_drv` module, or pass `builtin` in
place of the module for a kernel with `CONFIG_BLK_DEV_UBLK=y`. Either needs
virtio-pci, virtio-blk, ext4, fs-verity, devtmpfs and fanotify permission
events. Build the initrd with a static BusyBox, static C compiler runtime,
`cpio`, `gzip` and (for compressed modules) `zstd`:

```sh
validation/pack-power/mkinitrd.sh "$cli" "$test_binary" "$busybox" "$module" "$work/initrd.gz"
python3 validation/pack-power/run.py "$kernel" "$work/initrd.gz" "$work"
```

The runner needs QEMU, `mkfs.ext4`, a private writable scratch directory, and
access to KVM (or pass `--accel tcg`). Leave room for one 1536 MiB guest plus
QEMU overhead. This keeps the kernel’s boot allocations from competing with
a large debug initrd. All TideFS and fanotify operations run
inside the test guest. Before publication the helper holds a permission event
on the staging or final inode; it does not change the pack or member. A third
cut waits for the real node job to complete. Run all three cuts on both the
single-frame format-4 writer and a format-5 writer preparing a two-frame pack. Each cold boot must admit the
exact pre-cut root, keep the same surviving inode, and recover the expected
live and snapshot data. Virtual power loss discards the guest and its caches;
it does not simulate failure of the physical host's drive or flush hardware.

Pass `--reuse` for a separate pair of cuts after publication. The original
ublk descriptor writes until the selected root names a newly allocated frame
at the exact former member slot of a packaged frame. The cold boot checks
that frame, the selected root, the sealed pack, and all live and snapshot
bytes. It also checks a read-only ublk export pinned to that root, refusal
with a missing pack or wrong root, unchanged member and pack, and a
subsequent writable attachment.

Pass `--replayable` for five cuts on the real local ublk device: before
its first redo store, after only the first sector of an intent is durable,
after an acknowledged `O_DIRECT` write without another checkpoint, and
during the next checkpoint after a full acknowledged intent window, and
during a single checkpoint that combines an acknowledged 4 KiB write with
an overlapping 8 KiB request. In both checkpoint cuts only the first sector
of the descriptor is durable; the boundary write has not returned success. The cold boot must retain the
acknowledged prefix without serving the boundary write. Each cold boot checks
the exact pre-cut root and live and snapshot bytes, then performs another ublk
write. Separate member tests cover partial persistence and a lost intent copy.

Pass `--replayable-prefix` to remove one copy of an acknowledged intent
while the original ublk device is still open. The next write must return
`EIO` and fence that owner without modifying the member. After the guest
cut, a new owner must recover the first write from its surviving copy,
verify the snapshot and untouched range, and complete another write.

Pass `--replayable-intent-read` to acknowledge two 4 KiB writes on the
same direct descriptor. Corrupt just the first intent's body in either
copy on the member, or leave both intact for the control. A read of an
unrelated hole must still return zeros. A read of the second write must return `EIO`
and fence the attachment if the earlier pair is damaged; otherwise it
must return the exact second write. The disk sequence and member image
must not change across the reads and refused write. After the guest cut,
verify the full 64 KiB live volume and snapshot, including holes, after
replay and a new durable write.

Pass `--replayable-redo` to cut after an acknowledged 8 KiB write seals a
checkpoint. Then inject cold read errors at the arena catalog, the backup
payload, or either redo header. With one surviving copy, the cold ublk
owner must restore the exact damaged bytes before serving, read the
acknowledged range, accept a new write, and preserve the snapshot. Header
recovery requires the exact pinned root. Stale and unpinned requests, an
unreadable header in another slot, and errors on both copies must return
`EIO` without changing the member.
If the authenticated primary header survives but neither copy can recover
the body, writable and read-only attachment must refuse without falling
back to an older root, even without a minimum generation or exact digest.
Exercise both an intact and a removed backup header.

Pass `--replayable-redo-flush` to erase one backup sector after an
acknowledged checkpoint while leaving both headers and the arena intact.
The serving ublk device still reads the written data. During shutdown,
damage to the tip or predecessor backup must prevent a clean final flush
without changing the member. A healthy member and damage only to an
expired backup must allow clean shutdown. Kill the guest after the
shutdown result, then use a fresh guest to verify the exact live volume
and snapshot and complete another synced ublk write.
Two arms first acknowledge a write in the stable intent window without
folding it. With predecessor backup damage, shutdown must refuse without
changing the member, and the fresh guest must replay that write. The
healthy arm must fold the intent and close successfully before the cut.

Pass `--replayable-redo-fold` to test foreground appends and folds. The
append cases issue a second 4 KiB write after damaging the backup body of
either retained redo generation, and include a healthy control. A healthy
append writes both intent copies without advancing the checkpoint. The
fold cases use an 8 KiB write or a 4 KiB write with a full intent window;
their healthy controls seal a successor. Damage must return `EIO` on the
original block descriptor and fence the attachment without changing the
member. After a QEMU kill, a fresh guest checks that the append faults
were repaired from the exact arena bytes, reads the acknowledged data
and holes, syncs another write, and verifies all 64 KiB of the live volume
and its unchanged snapshot after export.

Pass `--replayable-primary-order` to cut during the checkpoint after a full
acknowledged intent window. The fixture writes only the intercepted primary
header through the disposable guest disk at its FIEMAP-verified offset,
without flushing the member file, to simulate writeback reordering. Before
attachment, the cold boot must see the exact candidate primary and verify
both bodies. It then verifies the live volume, writes and syncs a new block,
and checks all 64 KiB of both the live volume and snapshot after export.
This forces one persistence order; it is not physical power-loss testing.

Pass `--replayable-full-tail` to cut after staging the last append slots
but before publishing a checkpoint. Cold attach must recover the exact
prior live and snapshot bytes and accept a new write by reusing a slot
outside both retained roots. Run once with intact mirrors and once with
one removed redo header. In the damaged case the exact pin permits repair;
an absent or wrong pin, or a failed repair write, must not change the member.

Pass `--replayable-native` instead to cut a snapshot-free replayable member
immediately after a real ublk write is acknowledged. Pass the matching
`tidefs_block_kmod.ko` as the sixth argument to `mkinitrd.sh`. The same cold
member must refuse native attachment with `EUCLEAN` before userspace recovery.
After ublk replay and detach, native must refuse the stale digest and read the
recovered bytes and hole using the new digest without changing the member.

Use `--native-replay-write` for cuts after the first native write
acknowledgment and after a full intent window rotates. Both cold boots check
native refusal before ublk replay, then exact native read-only admission.

Use `--native-replay-read` to acknowledge two writes on the same direct
native descriptor. Damage the first intent's body in either copy, or leave
both intact in the control. The original descriptor must read a disjoint
hole, then return `EIO` and fence on a read of the second write if the
prefix is damaged. The healthy case returns the exact pending bytes. The
read cases keep the same disk sequence and do not write the member after
fault injection. After the cut, native admission must refuse the pending
prefix; ublk must replay both writes and accept another synced write. The
reopened native read-only device must return all 128 sectors exactly.

Use `--native-replay-flush` for the same two-write prefix with `fsync`
on the original native descriptor after the damage. Either damaged copy
must make that flush return `EIO` and fence even disjoint reads. A healthy
flush succeeds without changing the member or folding the intents. The
cold boot checks native refusal, then ublk replay and exact native
read-only handoff, as in the read cases.

## Rehearse loss of an auxiliary NVMe tier

If the guest kernel builds NVMe as a module, set
`TIDEFS_TEST_NVME_MODULE_RELEASE` to the guest kernel's release when you
build the initrd. Install that release's modules on the test host first.
Use a CLI whose shared libraries resolve without `LD_LIBRARY_PATH` inside
the guest. Then run:

```sh
python3 validation/pack-power/run.py "$kernel" "$work/initrd.gz" "$work" --nvme
```

The runner creates a virtio disk for the authoritative member and a
separate emulated NVMe namespace for auxiliary packs. It verifies a pack
hit, removes only the guest NVMe controller, and checks that an open pack
descriptor returns `EIO`. The same ublk device must still return exact
data and commit a synced write. A second boot without the NVMe controller
opens the exact committed root read-only and verifies both written blocks
and a hole. This exercises the Linux carrier and device-loss fallback,
not physical NVMe performance or power loss.

## Drive a named pack move through the installed ublk CLI

On disposable Linux with KVM, build `tidefsctl` with `--features block-volume`
and run the following as root. The test uses a matching host `ublk_drv`
module and kernel with built-in ext4 and virtio support. It creates two new
images in `NEW_DIRECTORY`; it does not accept existing disks.

```sh
validation/pack-power/live-owner/run.sh NEW_DIRECTORY TIDEFSCTL KERNEL
```

The fixture seeds a snapshot before starting the attachment under test. On
that attachment, `block local-packs` must refuse a stale instance and an
unserved volume, configure a private fs-verity directory, move a chunk, and
return `moved: false` when asked again. The consumer reads the moved bytes
and submits another synced write through its original descriptor. QEMU is
killed with the descriptor open. A separate boot verifies the whole live
image, rejects the retired instance, and verifies the whole snapshot image
using rollback as a cold oracle only. This test covers local CLI admission and
an acknowledged move, not selector-boundary cuts, physical backing-space
reuse, native operation, or throughput.

On December 13, 2026, the release CLI from `e2ae7ea4a27c5ba5b42a4f21643ee3177f2a5d07`
passed on Linux `7.0.0-44-generic`. CLI SHA-256:
`684b1ef2150e22e2a65f5ffe3b7f8f482b18e310c9a53bf0caf107da9435a36d`.
The open descriptor kept diskseq 12 across configuration, move, retry and
another synced write. The separate boot matched both 64 MiB image hashes.
Write console SHA-256: `80b16c491af188bba10d4c3262b70e264689aba8f7ee9ff5b8a13acde44d724e`.
Cold console SHA-256: `e1802386c0c575484b3abe8fd8118b1cb78e13f567320ca873e7320a2358f1b1`.
The same source passed 43 live-owner unit tests. Rocq checked the narrow
instance gate and its emitted Rust predicate, not the queue wait or kernel I/O.

## Retire a named pack and use the freed backing space on ublk

Run `validation/pack-power/live-owner/run.sh NEW_DIRECTORY TIDEFSCTL KERNEL retirement`
with the same isolated Linux/KVM prerequisites. The fixture creates a snapshot
of a packed range before the tested attachment opens. It refuses to delete
that pack even after the live volume overwrites its range, and it also refuses
to retire the selected live pack. After overwriting the latter range, the
fixture fills the fs-verity backing filesystem until a new 64 KiB pack cannot
be allocated. The installed `retire` command removes both the staging and
custody links of the now-unreachable pack. The identical failed move succeeds
without removing the filler or changing the open ublk descriptor. The fixture
checks the returned filesystem capacity, uses the original descriptor for
more I/O, kills the guest, and compares whole 64 MiB live and snapshot images
in a separate boot.

`staging-cut` and `custody-cut` run on fresh images. The fixture interposes
`fsync`, lets the real syscall succeed, checks the exact victim names, and
stops the guest before the owner can acknowledge. The first cold retry must
finish retirement from custody alone. The second must report that custody is
already absent. Both cold runs check the live and snapshot images and reject
the old instance. These are guest kills at directory sync boundaries, not
physical power cuts. This does not test coalescing or sustained churn.

The runtime test `detached_pack_reader_blocks_retirement_until_its_last_pin_closes`
uses a real fs-verity mount via `TIDEFS_TEST_NAMED_PACK_MOUNT`. A reader that
alone still names the old pack prevents retirement and reads the old bytes
until its pin closes. The same test refuses a preexisting substitute at the
staging name, then retires successfully after restoring the exact alias. The
private, locked directory still requires cooperative namespace ownership;
prechecking an inode does not make `unlinkat` atomic against external writers.

On December 13, 2026, the release CLI from `f6a2e8cad17ef41d2f7a3389f709e719613bd4f0`
passed all four modes on Linux `7.0.0-44-generic`. CLI SHA-256:
`ce0a4f88401fdb1bfeb20d394c0a3f7eb512348e49f03c8f8a77f10ea1296326`.
The backing filesystem reported 663 free blocks before retirement, 681 after
retirement, and 663 after the new move. The descriptor kept diskseq 12. The
separate reader-pin test passed on a mounted fs-verity filesystem.

| Mode | Write console SHA-256 | Cold console SHA-256 |
| --- | --- | --- |
| `retirement` | `bf4e3d071227109de18f6082fff8958e8beb9420fedd677791807e51bb052189` | `1c139e8867c039ae9299863b81f6772e04c2bf2e0ddd95f01cc90bf4a49f05aa` |
| `staging-cut` | `2970850bc8984d09605baf09924b29724a1f3adf857d29e72cc3ad9371abbdfb` | `a125377780d3724133e2533d3305037f31f3b914061505fac4da668cf83b1b94` |
| `custody-cut` | `6367aa6cf74bb9b9a26b4e8e87ce22713d8ad2b6bd039b118375b3ea3abfce7c` | `07223e79c823d962a3a9440e3e511258d415469d01460b9dcd7b6dbafdff2b88` |

Rocq checked the root equality predicate used by the installed command and
the two namespace barriers under the model's durability assumptions. It
does not model ext4 allocation or the carrier's worker scheduling.

## Retire a named pack with a large selected root

Run `live-owner/run.sh NEW_DIRECTORY TIDEFSCTL KERNEL large-root` to
exercise retirement on a raw singleton whose selected catalog exceeds
64 KiB. The harness grows the catalog with ordinary snapshots before
attaching the live writer. It first fills the local pack filesystem and
checks that the replacement allocation fails with `ENOSPC`. Retirement
must then free backing blocks and allow the same allocation to succeed
without changing the attachment or its open descriptor. A separate boot
checks the exact live volume and saved snapshot.

The 64 KiB fast replacement limit does not govern pack retirement.
Retirement still checks the exact selected graph and read pins, and
charges the selector, receipt, root and generation marker against its
existing eight-read, 128 KiB framed budget before verifying them. Run
`retirement-over-budget` to check that a larger selected root leaves both
names of the unused pack intact and the saved snapshot readable. This is
not a claim that arbitrary catalog sizes permit live retirement.

## Retire a pack left before custody

The `unbound` mode of `live-owner/run.sh` reports `EIO` after the staging
directory sync and before the move binds its custody name. On the old
`5b4b6274…` CLI, the unchanged instance reported `retired: false` and left
the sealed inode in place, while a different move failed with `ENOSPC`.
The old write console SHA-256 was
`eebdf6a28cc9f541d7b7264e534ef308e134ac2fccc1cbe8bf7602520bd4f2b4`.

On Linux `7.0.0-44-generic`, the fixed release refused a different key, an
extra hard link, and the pack retained by the snapshot. Retiring the exact
staged pack freed 18 filesystem blocks (663 to 681). The previously
refused 64 KiB move succeeded on the original descriptor (diskseq 12),
using those blocks. Retrying the retired key returned `false`. A separate
boot after a whole-guest `SIGKILL` checked both 64 MiB image hashes, the
retired name's absence, and refusal of the previous instance.
Placement, retirement, both retirement directory cuts, coalescing, and
both coalescing selector cuts also passed.

| Tested evidence | Revision or SHA-256 |
| --- | --- |
| Source | `d98a8ec95577779b29e8611b18c5e42275ae42a9` |
| Release CLI | `260bdd8e4468ac803e1fadca49543e3eafa453b94718c4f335cffdcb4e460488` |
| Live console | `5c887af3af9b3fdb73cba217d80f45ea68b63149e256b7f74b16a91fe2723762` |
| Cold console | `b15095d6c4a89bf4f7aa9d9ad81ece33bab7759a29c8254d68a1247ece176a35` |

`VolumeHandleRetirement.v` checks the existing exact-root requirement and
the new sole-link guard. The refinement assumes the locked private pack
directory has no external writer and that the backing filesystem honors
directory sync. The test does not qualify physical power loss, automatic
candidate discovery, or removal of unsealed files.

## Seal before creating the staging name

In `live-owner/run.sh` mode `seal-before-name`, the fixture holds one
writable descriptor on the temporary inode. The real verity ioctl returns
`ETXTBSY`. The previous `tidefs/tidefs@d8cda3b33` owner left a staging name.
The fixed owner left neither a new name nor a change in free backing blocks.
A retry packed the same 64 KiB on the original ublk descriptor, diskseq 12.
An exact legacy unsealed inode also recovered through a move retry, after
`retire` correctly refused it. A separate boot after `SIGKILL` verified
the full live and snapshot hashes. The unbound retirement, ordinary
retirement, coalescing, and both coalescing selector-cut modes passed too.

| Tested evidence | Revision or SHA-256 |
| --- | --- |
| Source | `c7864c3fb0f2dff2b1770d5debda7c2234c36bda` |
| Release CLI | `83a839fe3f5c377975fb3b0d335dc8de4af3b8a316992e634539ca1cdd55760a` |
| Stock failure console | `95902927b447529632ed384d07bc2cd744993a95be7cc44eb8958a5cf2a8ad3a` |
| Fixed live console | `3f0a9ce14cf8b8224c1dd55643de9caefeca9a2ae5d38b493ae609b77acfbde0` |
| Fixed cold console | `3c97422c425840be0f8ede0ea35d9e690b8b31287a9bada1071d8e070e2b9cf6` |

`VolumeHandleRetirement.v` checks the order of the new link, not the
kernel's inode state or physical power-loss behavior. The fixture ran on
Linux `7.0.0-44-generic` with ext4 backing. No format or durability
contract changed.

## Coalesce sparse ranges and reclaim backing space on ublk

Run `validation/pack-power/live-owner/run.sh NEW_DIRECTORY TIDEFSCTL KERNEL coalesce`.
The fixture leaves four live pages, at a nonzero offset, in each of two
64 KiB packs in the same chunk. It verifies both old packs refuse retirement,
coalesces their surviving ranges, and checks their bytes, nearby raw ranges,
and a hole through the original descriptor. With the backing filesystem
constrained, a fresh pack allocation fails with `ENOSPC`. The same move succeeds
only after the two sources retire, with the filler still in place. Three more
coalescing and replacement cycles reuse the bounded space without closing
the descriptor or increasing the size of the backing filesystem.

The `coalesce-before` and `coalesce-after` modes instead cut at the first raw
normal selector, immediately before its write or after its first successful
sync. Both cold owners recover the same live and snapshot bytes. The cold
retirement gate distinguishes the choices: before the sync only the
unselected destination may retire, and after the sync only the two source
packs may retire. These are isolated whole-guest kills, not physical power
cuts. The separate fs-verity runtime test keeps both a snapshot and a reader
on a source pack to check that coalescing does not invalidate either reference.

The installed release CLI from `tidefs/tidefs@1328aa4f99061063bc4a2b32e03526faa510da0a` ran
all seven live-owner modes on Linux `7.0.0-44-generic` in KVM. The first
allocation at backing `ENOSPC` succeeded after retirement released 36
4 KiB filesystem blocks (`663 → 699 → 681` free). Three more cycles each
ended at 681 free blocks while the original descriptor stayed open
(disk sequence 12). A separate boot matched the full 64 MiB volume and
snapshot after each cut. The runtime's mounted ext4 fs-verity tests passed
three cases; the separate raw-extent pressure case was not run here.

The first coalescing-cut trials recovered live bytes but could not retire
unreachable backing. The repaired path settles recoverable selector
copies under the same Pool owner, then checks the exact selected receipt,
root and receipt-generation marker. If a newer unselected append hides
the root, it checks only the exact predecessor birth of the selected
receipt. No alternate root can authorize unlink.

`VolumeHandleRetirement.v` compiled and passed independent checking. Its
slice lemma assumes authenticated input and checked byte coordinates; it
does not model BLAKE3, fs-verity or Linux allocation. The generated Rust
slice expression matched the compiled proof output.

| Artifact | SHA-256 |
| --- | --- |
| Release CLI | `6671e8286a98e38f0d21c7e014bd7d2bda500860a79baa921b65aa10ac090b2c` |
| Carrier and ext4 runtime log | `36838587517bfb5e6df1bef7a257f7a9a4b0cbd7910555cc5eaa7a366b9780e0` |
| Narrow Rocq check log | `028c8f49fbae48ce3d2157c4fc70e7365ec811a36aa2f6ea05708feed1750ce6` |

## Reclaim a pack with two references to one slice

Run `live-owner/run.sh NEW_DIRECTORY TIDEFSCTL KERNEL shared-slice` on KVM
with Linux `7.0.0-44-generic`. Write the same 64 KiB at two offsets and
move both allocations to one sealed pack. Overwrite each first half,
leaving two references to the same 32 KiB tail. The stock CLI from
`tidefs/tidefs@66c2fac7b` returns no retirement candidate. The fixed
`coalesce` verifies both extents and writes the shared tail once.

The fixture fills the backing filesystem and checks `ENOSPC` on the next
64 KiB move before cleaning. On `tidefs/tidefs@56249d755`, the free-block
count was 670 immediately before cleaning, 678 after coalescing and
retirement, and 660 after the move succeeded. Both retained tails,
their new heads and the new allocation were checked through the original
open descriptor at disk sequence 12. The guest was killed with that
handle open. A separate boot matched both complete volume images (live
and snapshot) and refused the stale owner instance.

The `shared-before` and `shared-after` modes cut before the first selector
write and after its verified sync, respectively. Before the selector,
retirement still refuses the original pack and can remove the unused
candidate. After the selector, the inverse holds. Both cuts preserved
the entire live and snapshot images. The five existing coalescing and
retirement controls also passed. These are guest cuts, not physical
power loss or a mirror timing result.

The [checked slice identity](../../proofs/local-root/VolumeHandleRetirement.v)
uses the immutable pack key, absolute byte offset and retained length.
Equal identities read the same bytes from one output copy, assuming the
source key binds to the same authenticated bytes during the turn. The
Rust coalescer uses that identity only after source bounds and digest
checks; publication and retirement still use the existing Pool path.

| Evidence | SHA-256 |
| --- | --- |
| Stock write console | `e0f006abb2372a0eec3616d3a3f34c2d18a854691aeb9c25daed42b97afe4a2d` |
| Fixed release CLI on the tested revision | `c8ec31d4a5082a14967f5b7a1cfb9bdcbeef43ca6bf3108ec6d203d93f147530` |
| Integrated runs | `1595ec0047bf45605380038622ebc44112a1af17aac116a068756a6571191f1f` |

## Coalesce sparse packs beside a full pack

Run `validation/pack-power/live-owner/run.sh NEW_DIRECTORY TIDEFSCTL KERNEL output-subset`.
The leaf contains a fully retained 256 KiB pack and two 64 KiB packs
with one retained 4 KiB page each. The stock CLI from `tidefs/tidefs@df02066bc`
returned no former keys after a separate 64 KiB move failed with `ENOSPC`.

On `tidefs/tidefs@872ef3c05`, one turn returned the two sparse pack keys
and published an 8 KiB pack. Retirement raised free 4 KiB backing blocks
from 663 to 695; the previously refused move succeeded, leaving 677.
The original descriptor (disk sequence 12) read all affected ranges,
including the unchanged full pack. A separate boot recovered the full
64 MiB live volume and 64 MiB snapshot exactly and refused the stale
attachment. `output-subset-before` and `output-subset-after` cut the VM
at the first selector before the write and after its sync. Each cold
boot verified the appropriate retirement authority and exact volume bytes.

The [checked rules](../../proofs/local-root/VolumeHandleRetirement.v)
bound the prefix by source count and distinct retained bytes, and keep
all sources if they fit both bounds. The Pool authenticates nominated
slices and enforces the output bound again before publication.

| Evidence | SHA-256 |
| --- | --- |
| Stock refusal | `e5a6081f93a0edb459b74edf0842a0c0edef8d84a06487bcde3dc5aa3269492e` |
| Tested release CLI | `cd3dc72b7915c3770c1c49af05898fddc91b800f35ca739478e1f639a71f0964` |
| Controls and live/cold markers | `21160621f6a4c19dcc5c7f8a048afc8f068c9ce4da484e6360a24ee94b6ce7a8` |
| Rocq check and generated rule comparison | `8bd68544cb4bb5409677628a5c9cd8de323e426341ab02793d062ec1e66455e2` |

## Count distinct bytes against the coalescing limit

In `shared-wide`, nine logical ranges retain the same 32 KiB tail. The
stock CLI from `tidefs/tidefs@56249d755` returned no retirement candidate:
it counted 288 KiB against the 256 KiB output limit. The fixed coalescer
charges a slice only when it appends the first copy. It still verifies
each distinct source extent and expected digest before using a slice.
The four-source limit and the one-leaf work boundary stay in place.

On `tidefs/tidefs@0d0c10b4e`, compaction and retirement increased free
blocks from 670 to 678. The previously refused 64 KiB move then
succeeded, leaving 660. The original ublk descriptor remained open for
all nine tail and head checks and the new allocation. A separate boot
verified the complete live and snapshot volumes. The `shared-wide-before`
and `shared-wide-after` cuts also matched both volumes and proved that
only the unselected pack could retire. The `distinct-over-limit` control
kept both old packs when they contained 320 KiB of distinct slices;
all five source ranges and both complete cold volumes matched.

The [checked capacity rule](../../proofs/local-root/VolumeHandleRetirement.v)
preserves the output bound at each append and emits the Rust predicate
used at that point. This is local singleton evidence, not a change to
mirror timing, recovery ordering, or the on-disk format.

| Evidence | SHA-256 |
| --- | --- |
| Stock write console | `30e4476fa79c3883d9b06ee9b543405aa9388c5d9a430cc46be989a5b991ebfa` |
| Fixed release CLI on the tested revision | `a771c6e2ca71f2884bf90c825dca6548dc08b262d388f08e5c15ff01f0fdd90f` |
| Nine integrated cases | `b41ac6fa5d247097e4ecd2887e635e2341367ee20c5fbdfe502ee5f97800e6a5` |

## Coalesce overlapping ranges in one local pack

Use `shared-overlap` with `validation/pack-power/live-owner/run.sh` to
exercise one sealed 64 KiB pack with nine partially overlapping tails.
Their logical lengths total 72 pages, but they name just 12 physical
pages in that pack. The stock CLI from `tidefs/tidefs@baf15c803` returned
no retirement key after the test confirmed `ENOSPC` on the next move.

On `tidefs/tidefs@5f5c04496`, coalescing writes those 12 pages once in
source order. The existing Pool publisher still verifies every distinct
original allocation and controls selection and retirement. After retiring
the 64 KiB source, free space rose from 670 to 674 blocks of 4 KiB. The
original ublk descriptor (diskseq 12) then completed the move that hit
`ENOSPC`, consuming 18 blocks without changing the filler. All nine ranges
still matched. A separate KVM boot on Linux `7.0.0-44-generic` verified
64 MiB each of live and snapshot data and refused the stale attachment
instance.

`shared-overlap-before` and `shared-overlap-after` cut the guest before
the first selector write and after its first sync. Fresh boots verified
both full images and permitted retirement only of the unselected pack
in each case. The controls still refuse 320 KiB of distinct pages in one
turn and pass the ordinary, shared-tail, singleton and subset cases.
[The checked page-rank rule](../../proofs/local-root/VolumeHandleRetirement.v)
keeps each retained interval contiguous. The four-source and 256 KiB
output limits, durability steps and wire format are unchanged. These are
VM cuts, not physical power-loss qualification.

| Evidence | SHA-256 |
| --- | --- |
| Stock write console | `5782c5aabd2b6f4a6eb74903e6131694a027f5250d2966b72fc9fc298b483444` |
| Integrated optimized CLI | `ba4f69f053286ba2b1caace4356f2e65ffc679ee4b94fb8f76d7eb62c907c314` |
| Integrated Linux check log | `3a6b1af3250570895805c0e5bddd7d66516f502835d6ce2b617a43f3a9ad72f5` |
| Rocq/refinement check | `5ac08c2f15683f0d5c20cbeb02401e0c2ff28f71fcb9841328d9a1b77c5bdd0b` |

## Coalesce a smaller pack when backing space is tight

`coalesce-pressure` holds the original named ublk descriptor on Linux
`7.0.0-44-generic` in KVM. Two 64 KiB sources retain five and six pages.
Their 44 KiB combined destination fits the pack limit but not the space
left on the independent ext4 backing device. The stock CLI from
`tidefs/tidefs@444339b86` returned `ENOSPC` without creating a new name or
returning a retirement key.

A refusal while a new destination is still unnamed permits one smaller
attempt. The Pool uses the already authenticated bytes for one shrinking
source without rereading a pack. Once a name may exist or Pool publication
has started, errors follow the existing path instead. The retry returns
only the compacted source as a retirement candidate. The other source
remains selected.

Retiring the old pack increased free space from 663 to 674 blocks of
4 KiB. The same 64 KiB move that had failed with `ENOSPC` then succeeded
on the original descriptor (diskseq 12), using 18 blocks without changing
the filler. Separate boots in `coalesce-pressure-before` and
`coalesce-pressure-after` verified 64 MiB each of live and snapshot bytes
and checked which key could retire before the first selector write and
after its first sync. The four-source and 256 KiB output bounds and wire
format are unchanged. These are VM cuts, not physical power-loss tests.

| Evidence | SHA-256 |
| --- | --- |
| Stock write console | `6a218c6a913886ed33a25e061f4eea0065faa9d9bac2f25d05774a63bce6f85b` |
| First optimized CLI | `a40b1badb1e3c42092b5aaf84c11372729cfe2f3bf3f3f9a9c64a5eba79e697f` |
| First live reuse console | `59cb258f578a983eb9de67937f7a81dc9df12503c01405ee64f8ea70821287e4` |
| Cut and control log | `0d1e5e89f51dc6d49f3660881c9d67e540d296bc6fd4a473f080091d4592e483` |
| Rocq/refinement check | `828a9ba801b64b581f42ae7917862cb1d44838437a143a8630c19a63fe710f7b` |

## Coalesce under an ext4 project quota

Run `validation/pack-power/live-owner/run.sh NEW_DIRECTORY TIDEFSCTL KERNEL
coalesce-quota`. This uses the same pack layout and held descriptor as
`coalesce-pressure`, but the backing filesystem has free space. A project
hard limit leaves nine 4 KiB blocks available for new packs. The fixture
removes `CAP_SYS_RESOURCE` from the ublk owner so it can't override that limit.

Stock `tidefs/tidefs@f22b918ac` refused both a new 64 KiB pack and the 44 KiB
combined replacement with `EDQUOT`. The fixed owner compacted one source
into 20 KiB without rereading it. Retiring the exact old pack raised quota
headroom from 9 to 20 blocks; retrying the new allocation consumed 18 blocks
and succeeded on the original descriptor. The other retained pack and the
snapshot stayed in custody. A separate boot matched all 64 MiB of the live
volume and independently matched all 64 MiB of the snapshot.

With `coalesce-quota-before` and `coalesce-quota-after`, the host kills the
guest just before writing the first selector or just after syncing it. The
cold owner checks both full images and refuses to retire the selected pack
while allowing retirement of the other candidate. The existing filesystem-full
and failed-seal controls still apply. The test does not simulate physical
power loss. No format, durability, source-count, or pack-size limit changed.

## Reclaim a leaf with more than four source packs

Run `validation/pack-power/live-owner/run.sh NEW_DIRECTORY TIDEFSCTL KERNEL subset`.
The live 1 MiB leaf names five 64 KiB packs. Four retain one page each;
the fifth retains all 16 pages. On `tidefs/tidefs@3539d5541`, a new
64 KiB allocation failed with backing `ENOSPC` and coalescing returned
no candidates. On `tidefs/tidefs@9ac2ef785`, the owner selected the four
sparse sources and compacted them into one 16 KiB pack. Retirement raised
free 4 KiB backing blocks from 663 to 729. The same allocation then
succeeded, leaving 711. The original ublk descriptor stayed open
through readback at disk sequence 12. The fifth pack and a separate
snapshot pack still refused retirement.

The `subset-before` and `subset-after` modes kill the VM before the
first raw selector write and after its first sync, respectively. Before
selection, the old sources remained live and only the unselected compacted
pack could retire. After selection, the four old sources could retire;
the compacted pack and the omitted source could not. All three modes
recovered the complete 64 MiB live volume and 64 MiB snapshot exactly on
a separate boot and refused the stale attachment instance. `coalesce`,
`distinct-over-limit`, and `shared-wide` passed on the same release CLI
on Linux `7.0.0-44-generic` in KVM.

[VolumeHandleRetirement](../../proofs/local-root/VolumeHandleRetirement.v)
checks the source-prefix count and capacity and the rule that leaves
omitted keys unchanged. The owner still verifies each chosen allocation
and charges the actual output slice before staging. The root publication
and retirement guards are unchanged. This test does not qualify mirror
performance, native packs, or S3.

| Evidence | SHA-256 |
| --- | --- |
| Stock refusal log | `99c2cfd205c3d68a016e223d3d5d4c46b3a6bd8b1b11436e9e6376da82dabd71` |
| Tested release CLI | `3639a9a52d9b7dd872e4f581ce0831f1b6f11bf24418f13ce48ce482389dc325` |
| Six integrated cases | `91f0331d9f502f19e85f4bb23bb0efd3695b311fd37ffcb6d14439a83bd9a1b8` |
| Rocq check and generated rule comparison | `b05925b5bace827831ebda6bc18a174ca042d425e1fc21c9302c6c8376cdc362` |

## Retire a pack beside many raw volume allocations

Run `validation/pack-power/live-owner/run.sh NEW_DIRECTORY TIDEFSCTL KERNEL raw-key-budget`.
The test syncs 1,056 distinct 4 KiB raw allocations, with a hole between
each pair. These allocations cannot name an external pack. On
`tidefs/tidefs@66d5494ec`, a 64 KiB move failed with backing `ENOSPC`;
retirement of an unused pack then failed with `named pack retirement
exceeds the graph scan budget`.

On `tidefs/tidefs@d599ac96b`, the retirement scan no longer charges raw
volume payload keys. Retirement increased free 4 KiB backing blocks
from 663 to 681. The previously refused move succeeded, leaving 663.
The original ublk descriptor at disk sequence 12 read back all 1,056
raw blocks and holes after reuse. The snapshot's pack still refused
retirement. A separate boot matched the entire 64 MiB live volume and
64 MiB snapshot and refused the stale attachment instance. Ordinary
retirement, both directory-barrier cuts, and the over-budget selected
root refusal also passed on Linux `7.0.0-44-generic` in KVM.

The [checked projection](../../proofs/local-root/VolumeHandleRetirement.v)
keeps every tagged pack range. The same owner still reads and verifies
retained roots and map metadata. That revision still charged pack
ranges. Raw-object reclaim still charges raw keys. This change did not
raise a limit or change the on-disk format.

| Evidence | SHA-256 |
| --- | --- |
| Stock write console | `9c830c04b67b0255f0a357f6bb6eca0d55ef8e2cd1f36d6a60d96cb7b42baa01` |
| Tested release CLI | `7758bfb5c2e54b03d67f813e46a57d41bfd5c865638f1bd621aef9f6f85554a9` |
| Five integrated cases | `131583c90e7a1e6fbea25930193a393ad89b506f4dd5febd3601ac3c39c1d066` |
| Rocq check and generated rule comparison | `389f5e500612e61821329d2a75b26439ba724bac3c9d99620f2f4546437fb870` |

## Refuse Btrfs backing on the serving ublk disk

Run `validation/pack-power/live-owner/run.sh NEW_DIRECTORY TIDEFSCTL KERNEL btrfs-backing`
on a disposable KVM host. Install `btrfs-progs` or set `MKFS_BTRFS` and
`BTRFS` to the extracted binaries. Use matching Linux Btrfs modules and
fs-verity support. The test used Linux `7.0.0-44-generic` and btrfs-progs
`6.6.3-1.1build2`.

The fixture mounts Btrfs on the serving ublk disk, creates a subvolume
with a different filesystem device number, and bind-mounts the
subvolume. `tidefs/tidefs@99419bb2d` timed out on the recursive path.
`tidefs/tidefs@ad2d79113` refused both names without selecting a pack
directory. With the recursive filesystem still mounted and the original
ublk descriptor open, it accepted single-device Btrfs on a separate
virtio disk, moved a pack, and completed another synced write.

The admin thread reads the Btrfs identity from the held directory and
enumerates the matching sysfs block nodes. The complete roster and its
walk share the [checked 64-link budget](../../proofs/local-root/VolumeHandleRetirement.v).
The queue checks the result before the Pool probes for verity. When
`statx` sets the verity bit without advertising it in the mask, the
seal check requires a successful `FS_IOC_MEASURE_VERITY` on that same
inode. The Pool still verifies exact bytes. Keep the mount and block
graph stable. This does not resolve every anonymous filesystem. Live
admission now [refuses a loop with an unidentified source](#refuse-an-unidentified-loop-source).

In each of eight cases, a cold boot after a whole-VM kill verified all
64 MiB of the live volume and all 64 MiB of its saved snapshot and
refused the stale attachment. The controls cover direct, stacked and
loop backing, ordinary placement, coalescing that enabled a previously
refused allocation on ext4, and cuts on both sides of the first
coalescing selector write. The Btrfs case does not measure reuse or
physical power loss.

| Evidence | SHA-256 |
| --- | --- |
| Stock write console | `b16ba61af4e27a6f13faaf8150dc545fe07fd7d45e364d0bd27b21997024cc8f` |
| Published release CLI | `b2c28cb70ad4ff13c353924a9a72140d6e23010147d42970503f464ee6574e10` |
| Eight published carrier cases | `017c09c4ac5b9f0e3ecf68fd8e4eb2e755008eb759272062993d137bbdff9aae` |
| Rocq and generated rule checks (same rule and caller bodies) | `0911fc671434cb6c39813ea25978f0bf50f57455161d4c48611b6b006ba42482` |

## Refuse a loop-backed pack directory on the serving ublk disk

Run `validation/pack-power/live-owner/run.sh NEW_DIRECTORY TIDEFSCTL KERNEL loop-backing`.
The fixture mounts ext4 on a loop backed by a file in ext4 on the serving
ublk disk. `tidefs/tidefs@3e0cf0bcb` timed out after starting configuration.
`tidefs/tidefs@99419bb2d` refused that directory and its bind alias without
selecting backing or creating a pack. The same attachment then configured
an independent loop, moved a pack, and completed another synced write
while the recursive backing stayed mounted.

The admin thread reads loop backing identities by device, not by opening
the recorded filename. The serving queue compares the collected block
identities with its own disk before handing the held directory to the
Pool. The walk is bounded at 64 links. Keep the mounted backing graph
stable and independent. If the source device is anonymous, admission
[refuses the loop](#refuse-an-unidentified-loop-source) instead of
assuming there are no more dependencies.

On Linux `7.0.0-44-generic` in KVM, a cold boot after each of seven VM kills
matched all 64 MiB of the live volume and all 64 MiB of the snapshot and
refused the stale attachment. The cases include both coalescing selector
boundaries. The reader waits for a complete console marker before a cut.

| Evidence | SHA-256 |
| --- | --- |
| Stock write console | `228709e74b94cc467d9286a34cdaba0312e38ad8abd5259cbb6b6a17034782b5` |
| Published release CLI | `936b3feb57944c5bc23f40c570eed1a1a732d4e3059e6493de8decf66b241622` |
| Seven published carrier cases | `7e3ab7209c0d4d23cd6a572cfee38a8d18e4113fbc1f780b11c19d9cddc27e1a` |
| Published Rocq and generated rule checks | `e29501b61d06c4873894556953e22cef63dce2637be6231bf2e7869d0a763191` |

## Refuse an ext4 journal on the serving ublk disk

Run `validation/pack-power/live-owner/run.sh NEW_DIRECTORY TIDEFSCTL KERNEL ext4-self-journal`.
The ext4 data device is independent, but the mount overrides its external
journal with a copy on the original serving ublk device. With a recursive
journal, `tidefs/tidefs@8e3160c8f` entered live configure and returned an
unknown result after timing out. The mount's directory device did not
identify the journal.

`tidefs/tidefs@25a78d2cc` asks the held ext4 mount for its live journal with
`GETFSMAP`, then adds it to the same bounded block dependency walk as the
data device. An incomplete observation refuses before Pool admission.
The result depends on the kernel reporting the mounted journal and on
keeping the mount and block graph stable. Rocq rechecked the roster
closure and shared budget in `VolumeHandleRetirement.v`; it does not
verify kernel device discovery.

The Linux `7.0.0-44-generic` integration build `tidefs/tidefs@b7ad2c34f`
refused the recursive backing and its bind alias without selecting a
pack directory or adding entries. Still on the original descriptor, it
configured independent backing, moved a pack, and synced a new write.
`ext4-independent-journal`, `placement`, and `loop-backing` also passed.
After each whole-VM kill, a fresh guest matched all 64 MiB of the live
volume and all 64 MiB of the saved snapshot and refused the stale
attachment instance. No format or foreground write policy changed.

| Evidence | SHA-256 |
| --- | --- |
| Stock recursive-journal console | `c91019bdff012b52a4c1a74e8bf7cb33e4b984f3ef9a26b4691000db69b0abf1` |
| Integration release CLI | `d5d348c8f45bbe6d65982a47f536ef509ff20a4eb0cc0465c060c32b69393f4d` |
| Recursive override write console | `c4767f6eab9a72e56735338e64bad0a408ea11bc3906bfaedb3b3a6b3da8d97d` |
| Recursive override cold console | `de40513a1f10ca2451f2e43ea1a4bdfad00e062a35babb53376e0f2cd604866c` |
| Independent journal write console | `06b0b4711a92e56ead4d83e92c72ba7bcc7f95c54b06acb2bc66e7204a678bbb` |
| Independent journal cold console | `a8ea69ae60995d44872ce646abec80556d6fb4a8882d9fbb27537bcffab5f6e7` |

## Refuse a loop image with a recursive ext4 journal

Run `validation/pack-power/live-owner/run.sh NEW_DIRECTORY TIDEFSCTL KERNEL ext4-loop-journal`.
Mount ext4 on a loop backed by a file on a second ext4 filesystem. The
outer filesystem's data device is independent, but its external journal
is the serving ublk device. The earlier direct-journal fix did not see
that indirect dependency: `tidefs/tidefs@b7ad2c34f` returned an unknown
result after entering configure and timing out.

`tidefs/tidefs@2a0bf9fe5` matches the held image's device and inode to the
kernel loop binding before it queries the image's mounted ext4 journal.
It charges both observed edges to the same walk and refuses missing or
mismatched identities before configuration. `VolumeHandleRetirement.v`
checks the observed-edge rule, closure and budget, not the kernel's
reporting or the stability of the operator's mount and block graph.

On Linux `7.0.0-44-generic`, `tidefs/tidefs@33d194a4a` refused a bind
substitution of a different image inode before selecting backing. After
removing the substitution, it refused the real loop backing and its
bind alias. It then configured independent backing, moved a pack, and
synced a new write through the original descriptor. Direct recursive
ext4, independent external-journal, ordinary ext4, independent loop, and
Btrfs-loop refusal cases passed too. Separate cold boots after each VM
kill matched the full 64 MiB live and saved images and refused the stale
attachment instance. There is no foreground write or format change.

| Evidence | SHA-256 |
| --- | --- |
| Stock write console | `b08fe960089e11f0f9178857bc7d2a38355ae674ef7425b25d3136cf0361edd7` |
| Integration release CLI | `de277ddd926622629ca8a98623c3e80e43496bf7e0a047f69540baa948d18dc4` |
| Recursive loop write console | `078ebcdb25dfc97048c5bce14fb95fadf1aef641be2825c8db98dee9c71ecea6` |
| Recursive loop cold console | `6ddfb007b959e004525dd1fe2aea17c30fef32a37b94197e3e91dbce3a29daa5` |

## Refuse an XFS log on the serving attachment

Run `validation/pack-power/live-owner/run.sh NEW_DIRECTORY TIDEFSCTL KERNEL CASE`
with `xfs-self-log`, `xfs-loop-log`, or `xfs-independent-log`. The runner
requires `mkfs.xfs` and the matching XFS kernel module. The recursive
cases keep the XFS data device independent but mount the external log
on the serving ublk device. They test a direct directory and an ext4
loop image hosted by XFS, respectively. Stock `tidefs/tidefs@33d194a4a`
returned an unknown result after configure timed out in both cases.

`tidefs/tidefs@e964e6108` inspects geometry on the held filesystem. An
internal XFS log uses the data device already in the walk; an external
log requires a separate mounted device observation. Realtime XFS is
refused because this probe does not establish its complete roster.
The checked rule in `VolumeHandleRetirement.v` requires an observed
external log and sends that edge through the existing bounded walk.
The rule assumes truthful kernel observations and a stable block graph.

On Linux `7.0.0-44-generic`, `tidefs/tidefs@50e81ba4e` refused both
recursive cases and their bind aliases before selecting backing. The
original attachment then moved a pack on independent storage and synced
another write through the original descriptor. The independent XFS-hosted
loop still accepted placement. Plain ext4, a recursive ext4 loop journal,
and an independent ext4 journal passed too. Separate cold boots after
all six VM kills matched the full live and saved images and refused the
stale attachment instance: 128 MiB per image in the recursive XFS cases,
64 MiB in the controls. This does not change write ordering or format.

| Evidence | SHA-256 |
| --- | --- |
| Stock direct write console | `cc9b263d07ecaf3e205ef8c230ddefc3e40c6f6044a975d9e2abd7b4cace6034` |
| Stock loop write console | `2a1037f6037b1e6ea016777b5143891f06609052e0bc9cc6e475f8dbee52c391` |
| Integration release CLI | `4348421480146735ce33da2f20cabd3ca439abec5c555593497da1d941ffd981` |
| Direct XFS cold console | `5239a957220d578ef70edd4a344212d9d0158284ac6b92a6a8355af297864af7` |
| XFS-hosted loop cold console | `c76fbf1e4375045699c58fea2b5ab6d13c553c2ca1256845dbe625b84455ea86` |

## Refuse an unverified loop host filesystem

Run `validation/pack-power/live-owner/run.sh NEW_DIRECTORY TIDEFSCTL KERNEL f2fs-loop-backing`.
The runner needs the matching F2FS modules and `mkfs.f2fs` (or `MKFS_F2FS`
pointing to the extracted tool). It mounts ext4 on a loop image stored
on F2FS. The primary F2FS device is independent, but the serving ublk
attachment is a second member. Stock `tidefs/tidefs@50e81ba4e` mounted the
candidate and timed out during configure with an unknown result.

`tidefs/tidefs@e9273634d` no longer treats the image's `st_dev` as a
complete roster. For regular loop images, the held-file probe requires
an ext4 or XFS host whose extra devices it can check. The separate
Btrfs check for a direct backing directory is unchanged. The fallback
rule in `VolumeHandleRetirement.v` checks the accepted filesystem kinds;
it assumes the held descriptor reports the mounted filesystem correctly.

On Linux `7.0.0-44-generic`, `tidefs/tidefs@1eeaca6c1` refused the loop
and its bind alias before selecting a directory. The original descriptor
then moved a pack to independent storage and synced a new write. After
a VM kill, a separate boot recovered the full 128 MiB live image and
128 MiB snapshot and refused the stale attachment instance. Seven
placement or refusal controls recovered both 64 MiB images, except the
recursive XFS control, which recovered two 128 MiB images. The first
attempt at that XFS control returned owner busy on the bind alias; a
fresh run with the same binary and fixture passed. The test does not
establish performance or support for F2FS pack backing.

| Evidence | SHA-256 |
| --- | --- |
| Stock write console | `61a7a5243068a52dc540d79b38b4e78c5a32555a52be5b0c3942bd47588c73b0` |
| Integration release CLI | `18190af949354314caaa68779350b21365fe2b97c4521ca7e5f6c0b44782a076` |
| F2FS-loop write console | `6ced230d8a0429eb7841a098dca8b58cd7d8628b41b3f74ab3757bb7ba64e514` |
| F2FS-loop cold console | `fb58b13d9c9669cc9723e71e3e227d1b8beb325b7fdf03a8c59cf924abf69cb3` |

## Refuse backing on a sibling ublk disk

Run `validation/pack-power/live-owner/run.sh NEW_DIRECTORY TIDEFSCTL KERNEL sibling-backing`.
The original live owner serves two volumes. The test puts a writable
ext4 filesystem on the sibling, then tries to configure a pack directory
on it while both disks remain open. Stock `tidefs/tidefs@1eeaca6c1`
timed out with an unknown result after both disks started serving.

`tidefs/tidefs@9b4438160` refuses any ublk disk found in the completed
backing graph. A sibling shares the original Pool lock, and the kernel
block graph does not describe the storage used by arbitrary ublk
servers. The checked rule in `VolumeHandleRetirement.v` excludes nodes
classified as ublk from every admitted dependency path. It assumes
truthful kernel identities and a stable block graph.

On Linux `7.0.0-44-generic`, `tidefs/tidefs@a791bce10` refused the
sibling path and its bind alias before selecting a directory. The
original disk then moved a pack on independent storage. Both original
file descriptors synced new writes without changing either disk
sequence. After a VM kill, a separate boot matched the full 64 MiB
original volume and its 64 MiB snapshot, and the full 32 MiB sibling.
The stale pack attachment instance was refused. Plain placement,
self-backing, stacked backing, and the independent XFS log control
passed. The loop control stopped before the refusal on its first run;
it passed with the unchanged binary and fixture on retry. This does
not change write ordering or establish timing parity.

| Evidence | SHA-256 |
| --- | --- |
| Stock write console | `625d2bdec159d1e6dccbea48b1e51255419250be7ea14913644ccacff5e32343` |
| Integration release CLI | `3e0d6ff62aa39ec805344ae7e7153c603c17b80657b325f05a5ef19c0234c170` |
| Sibling write console | `8eb7822dd821062b715f9220798c853677b08f59f81cef4c07072f1603ae2d3c` |
| Sibling cold console | `aefd0f1128ab3db3ffd2b63ebb838429126323c668bb6d8f57eb1ed5778fcc71` |

## Refuse backing on Linux NBD

Run `validation/pack-power/live-owner/run.sh NEW_DIRECTORY TIDEFSCTL KERNEL nbd-backing`.
The runner needs the matching Linux `nbd` module and `qemu-nbd` on `PATH`
(or an absolute `QEMU_NBD`). The guest uses a Unix socket and no network
interface. It mounts ext4 over NBD, whose server reads and writes the
original ublk disk. The kernel reports no slave device for that server.
Stock `tidefs/tidefs@a791bce10` timed out with an unknown result on this
configuration.

`tidefs/tidefs@0aaa6b179` refuses any NBD node in the backing graph
before the Pool probes the directory. `VolumeHandleRetirement.v` checks
that an admitted dependency path cannot reach a node classified as an
opaque frontend. The rule assumes truthful kernel identities and a
stable graph. It does not validate the storage behind an NBD server.

The locked release build from `tidefs/tidefs@12d433d03` ran the final
fixture on Linux `7.0.0-44-generic`. It refused the directory and its bind
alias without selecting either. The original descriptor then moved a
pack to independent storage, read the moved bytes and a separate guard,
and synced a new write. The runner killed QEMU with that descriptor open.
A separate boot matched the complete 64 MiB volume and 64 MiB snapshot
and refused the old attachment instance. Plain placement, sibling ublk,
and stacked-device controls also passed. No format or write ordering
changed. This test does not qualify performance.

| Evidence | SHA-256 |
| --- | --- |
| Stock write console | `c34feb290c363ff8201e8f6c4f16d095a8d362f46dd3aeadf396f5d2b900d6a9` |
| Integration release CLI | `c6e8c4942cad92e2fe19ff27427d9e19ff7636bc60f6584478d0c6680899018e` |
| NBD write console | `81714d080aea9c6e3788fde71e87cc07a4f86310a486dfc7d947f01c94050fa7` |
| NBD cold console | `51e2243f687399f30780088dab35b466f5597cbc8b567264dec7618af3d4740e` |

## Refuse backing on Linux iSCSI

Run `validation/pack-power/live-owner/run.sh NEW_DIRECTORY TIDEFSCTL KERNEL iscsi-backing`
on disposable x86-64 Linux/KVM. The runner needs the iSCSI TCP initiator and
SCSI disk modules for `KERNEL`, `tgtd`, `tgtadm`, `iscsid`, and `iscsiadm`.
Set `ISCSI_TOOLS` if the four tools are outside `PATH`, and add libraries
from extracted packages to `LD_LIBRARY_PATH` if needed. The guest has no NIC;
the target and initiator communicate on guest loopback only.

The fixture serves the original ublk disk through a loopback iSCSI target
and mounts ext4 on the initiator's SCSI disk. The stock CLI returned an
unknown result while configuring a pack directory on that mount. Linux
reported the SCSI disk under an iSCSI session but showed no block slave
pointing to the serving ublk disk.

On December 14, 2026, the fixed release build passed on Linux
`7.0.0-44-generic`. Runtime `tidefs/tidefs@cc41b9b1f` rejects that session
ancestry in the completed block graph; fixture `tidefs/tidefs@3de02676f`
checks the mounted path and a bind alias before selection. The original
descriptor kept diskseq 12 while moving a pack onto independent storage,
reading the moved bytes and a separate guard, and syncing a new write. The
runner killed QEMU with the descriptor open. A separate boot matched the
complete 64 MiB volume and 64 MiB snapshot and refused the stale attachment
instance. Plain placement, sibling ublk, NBD and stacked-device controls
passed with the same binary. No on-disk format or write ordering changed.

The checked `VolumeHandleRetirement.admitted_pack_roster_excludes_disallowed_nodes`
rule requires a complete enumerated graph and faithful, stable kernel paths.
It does not identify a target's storage or prove unrelated transport paths.
This test does not qualify performance.

| Evidence | SHA-256 |
| --- | --- |
| Stock CLI | `c6e8c4942cad92e2fe19ff27427d9e19ff7636bc60f6584478d0c6680899018e` |
| Stock write console | `99715c1715850143f2e32656f34b6acbb7c407eff366480d7408752bf541e201` |
| Fixed release CLI | `41de4c0496e6c4bcae7b56f773b50ba37cac2ff920190dad8a3c30dfbc14d6f2` |
| Fixed write console | `0751d1e7e6371ae64445f52b0c18a3656eb192935ad77ed408b48c97ccf0f9d3` |
| Fixed cold console | `95bf1d4418bc91fb0638b6cb7182761d340d4f3940a36e11ec94ce5a40a44ab3` |

## Refuse an unidentified loop source

Run `validation/pack-power/live-owner/run.sh NEW_DIRECTORY TIDEFSCTL KERNEL btrfs-loop-backing`
with the same Btrfs tools and modules as `btrfs-backing`. The fixture
mounts ext4 on a loop backed by a file inside a Btrfs subvolume on the
serving ublk disk. `tidefs/tidefs@ad2d79113` timed out during configuration.
`tidefs/tidefs@6fb0894d1` refused the directory and its bind alias before
enqueueing the request. The loop source had no block identity. Admission
does not reopen the recorded filename to guess the underlying device.
Use a backing directory whose loop source has a verifiable block identity.

With the original descriptor open and the recursive filesystems still
mounted, the same owner configured an independent loop, moved a pack,
and completed another synced write. After the whole-VM kill, the cold
boot matched all 64 MiB of the live volume and all 64 MiB of the saved
snapshot. The exact build passed eight more controls, including a real
ext4 reuse allocation and both coalescing selector cuts. No format change.

| Evidence | SHA-256 |
| --- | --- |
| Stock write console | `faac69e7ec99e462a7932ba0a2e3a81281ab23a3ae96f2b0f81e8b3f02eead2f` |
| Published release CLI | `c7aa3318dde38abf57ed522f9253be89dd28f84136415e77cf5e287ade70a4fb` |
| Nine published carrier cases | `60d91dfcc91aa2bb4adce8808cfc333595c8da70bfb6182a4af526d91fa47b1a` |
| Rocq and generated rule checks (same rule and caller bodies) | `11f50025c2b8c761515c3043f930f4402f3a8f2902d0b8cc1050c82ea2b56bdc` |

## Refuse stacked backing that depends on the serving ublk disk

Run `validation/pack-power/live-owner/run.sh NEW_DIRECTORY TIDEFSCTL KERNEL stacked-backing`.
The fixture mounts verity-enabled ext4 on two device-mapper linear layers
above the original ublk disk. `tidefs/tidefs@fd3d42314` could not detect
that dependency and timed out. The [bounded check](../../proofs/local-root/VolumeHandleRetirement.v)
in `tidefs/tidefs@3e0cf0bcb` refused the mount and its bind-mount alias
without selecting a directory. The same attachment then configured a
separate device-mapper stack over a virtio disk, moved a pack, and
completed another synced write while the first filesystem stayed mounted.

The check follows up to 64 sysfs dependency links, including partition
parents. It refuses an incomplete walk for a block device. Keep backing
storage independent: this check cannot see arbitrary filesystem-level
dependencies or guard against changes after admission. The
[later loop test](#refuse-a-loop-backed-pack-directory-on-the-serving-ublk-disk)
checks the extension through block-addressable loop backing.

After a whole-VM kill, the cold boot matched all 64 MiB of the live volume
and snapshot using direct I/O and refused the stale attachment. Ordinary
placement, direct self-backing, coalescing reuse and both selector cuts
also passed on Linux `7.0.0-44-generic` in KVM.

| Evidence | SHA-256 |
| --- | --- |
| Stock write console | `0cdc4d4afd7905599bfb1b9762f253aebe9749786a295fce49a0bedba479a63f` |
| Published release CLI | `27aa7b7f7b32745d9abd5e798a01f15f3268045ccc6e240dca1e7a125c42d5a7` |
| Six published carrier cases | `b1e67e6a3043d2c5da86bdaadad195c9c0cd5b6d7be3646085fb98255283751a` |
| Published Rocq and generated rule checks | `52042db4a23381480b480e1c93cf4f4b2544a49cf73216dd3286b9f2f6fc5fad` |

## Refuse a pack directory on the serving ublk disk

Use independent local storage for named packs. Do not mount the backing
filesystem on the volume that reads those packs, including through an
intermediate block layer. The admission check detects the serving disk
and its direct partitions from the held directory's device identity. The
[stacked backing test](#refuse-stacked-backing-that-depends-on-the-serving-ublk-disk)
exercises the later extension to sysfs block dependencies.

Run `validation/pack-power/live-owner/run.sh NEW_DIRECTORY TIDEFSCTL KERNEL self-backing`.
The fixture mounts a verity-enabled ext4 on the original ublk disk and
bind-mounts its private pack directory under a second name. Stock
`tidefs/tidefs@690e3f110` timed out when configuring the direct path.
`tidefs/tidefs@fd3d42314` definitively refused both names, left the pack
directory empty, and reported no selected backing. With the same pool,
mount and original descriptor still open, it accepted an independent
backing, moved a pack and completed another synced write. The separate
cold boot matched the full 64 MiB live and snapshot images and refused
the stale attachment. Ordinary placement, coalescing reuse and both
selector-boundary cuts also passed on Linux `7.0.0-44-generic` in KVM.

The admin thread resolves the directory before enqueueing the request.
The ublk queue checks that exact descriptor before it lets the Pool probe
or publish. The [checked rule](../../proofs/local-root/VolumeHandleRetirement.v)
uses the kernel's device identity and sysfs parent relationship. The Pool
still checks custody and selects the backing through its usual publisher.

| Evidence | SHA-256 |
| --- | --- |
| Stock write console | `934dd57b50648003d37e3eea6f26285e0720bb76ad14ce09880734106fac6f00` |
| Published release CLI | `de13147ec28675abf4605ceacfa5bc1a77f8e9e2c99f61ccb9d620c17bb1bb5a` |
| Published carrier cases | `5fcf951db99f2a66afaf13be7dfe3d8fcc3ab5c88b8942a426313bceb3c95b3f` |
| Published Rocq and generated rule checks | `04bb44fdd2f1adaecc81e86d7f12bcc56367fbc40ac03e404e886ae70e4c3aad` |

## Shrink a pack when the first fitting source cannot shrink

Run `validation/pack-power/live-owner/run.sh NEW_DIRECTORY TIDEFSCTL KERNEL coalesce-single-fit`.
The fixture keeps one complete 33-page pack next to a 64-page pack with
only 36 retained pages. Their 69 retained pages do not fit in a single
64-page output. `tidefs/tidefs@90ac18a0b` chose the complete pack and
reported no candidates; a new 256 KiB pack still could not fit.

`tidefs/tidefs@690e3f110` left the complete pack in place and wrote an
exact 144 KiB pack for the retained pages of the second source. It
returned only the old 256 KiB key as a retirement candidate. Free 4 KiB
backing blocks went from 711 before coalescing to 672 after it and 738
following retirement. The previously refused 256 KiB allocation then
succeeded, leaving 672 free blocks. The original ublk descriptor (disk
sequence 12) read the moved bytes and accepted another synced write.
After a whole-VM kill, the cold boot matched the entire 64 MiB live
volume and snapshot and refused the stale attachment. The complete and
snapshot packs remained in custody. Five existing output-limit and
selector-cut cases also passed on Linux `7.0.0-44-generic` in KVM.

The cleaner still uses one four-source window. It tries other fitting
singletons only if the initial attempt picked one source and could not
shrink it. The [checked bound](../../proofs/local-root/VolumeHandleRetirement.v)
applies to the first attempt and its continuation together. Each attempted
source and its selected ranges are authenticated, and the original output
cap, publisher, and retirement checks still apply.

| Evidence | SHA-256 |
| --- | --- |
| Stock write console | `d49d196eba3765d6645f2075846d2c51cb3308c83769989f57eb570a1a683d48` |
| Published release CLI | `9ce54985f684000286d041226254ad02c89977dec43066c8ecc4149cd5e9abe1` |
| Six published carrier cases | `6e61ef121e071a220cb62b371b36f22ef45638dcb1136ba16f18a7c855a2f168` |
| Published Rocq and generated rule checks | `39f252c937dc7570d0d7dbf9194f9f7f0e8e29764b0c902aa693a9f473380482` |

## Move retained raw slices into a local pack

Run `validation/pack-power/live-owner/run.sh NEW_DIRECTORY TIDEFSCTL KERNEL sparse-move`.
The fixture discards all but two nonadjacent 4 KiB pages from a 64 KiB raw
allocation. On `tidefs/tidefs@05e389aa0`, the live move failed with
`ENOSPC` because the full allocation did not fit the constrained backing.
On `tidefs/tidefs@90ac18a0b`, it wrote an exact 8 KiB pack. Free backing
space went from 663 to 659 4 KiB blocks, including the pack's verity and
allocation overhead. The original ublk descriptor, at disk sequence 12,
read the exact pages and holes and accepted another synced write. The
separate cold boot verified the full 64 MiB live volume and snapshot.

The `sparse-before` and `sparse-after` cases kill the whole guest before
writing the first selector and just after its first sync, respectively.
Both fresh boots verify the full live and snapshot volumes and reject the
old attachment instance. Before selection, the new pack can be retired;
after selection, the live volume protects it. Ordinary placement, shared
slice coalescing, bounded output selection, and retirement beside 1,088
pack ranges were also checked on Linux `7.0.0-44-generic` in KVM.

Movement authenticates at most 256 KiB of full source allocations per
turn and shares the [checked slice placement rules](../../proofs/local-root/VolumeHandleRetirement.v)
with coalescing. The pack still uses the existing format and canonical
publisher. These results do not qualify write-path throughput.

| Evidence | SHA-256 |
| --- | --- |
| Stock write console | `7e0f7efa7b69cdd5bab67d05eec39ec3e9ececdfc1e40091f81f5626deeb5be9` |
| Published release CLI | `c346446a901589c003001d0be9ab08139c17c6f1e0e2154f99fec762e098e7bc` |
| Seven published carrier cases | `b02d200d13b99bec0cb13ad5335edeadab7da45c55dc9597efaa352f636785aa` |
| Published Rocq and generated rule checks | `c5f46717f8e2729283d9f46c17d74c669f9643fd09787233882658705a1bcf38` |

## Retire a pack beside many retained pack ranges

Run `validation/pack-power/live-owner/run.sh NEW_DIRECTORY TIDEFSCTL KERNEL pack-range-budget`.
The fixture writes 1,088 distinct 4 KiB pages separated by holes and
packs them into 17 retained keys. With backing space constrained, a
64 KiB move on `tidefs/tidefs@370f7a6e8` failed with `ENOSPC`. Retirement
of an unused pack then refused because the graph scan exceeded its
budget on ranges belonging to other keys.

On `tidefs/tidefs@05e389aa0`, retirement raised free 4 KiB backing blocks
from 663 to 681. The previously refused move succeeded, leaving 663.
The original descriptor (disk sequence 12) read every packed page and
hole, accepted another write, and still refused retirement of a live
pack. All 17 retained keys and the snapshot's pack stayed in custody.
After a whole-VM kill, a fresh boot matched both complete 64 MiB volume
images and refused the stale attachment instance. The raw-key budget,
ordinary retirement, both directory-barrier cuts, and the over-budget
selected root refusal also passed. These tests used Linux
`7.0.0-44-generic` in KVM, with a Rust 1.88.0 release CLI build and
`--features block-volume`.

The [checked membership rule](../../proofs/local-root/VolumeHandleRetirement.v)
recognizes a key only in tagged pack spans. Retirement still walks all
admitted live volumes, snapshots, and open reader pins; metadata and
selector limits still apply. The separate raw-object reclaim path still
collects and verifies exact pack ranges. There is no format change.

| Evidence | SHA-256 |
| --- | --- |
| Stock write console | `d839dc67058f5ef766a4b398384bebdaadba1c45751d30b06f28cb799571861f` |
| Published release CLI | `5760466353d18f26d4cee896cf173cd521d7107970674b146c199e259b7a8562` |
| Six published carrier cases | `ace16fb8bf25b26fe17736a3dbaa280bc7e8188b61d9d420d41c5426404914bb` |

## Recover a coalescing result after a timeout

Run `validation/pack-power/live-owner/run.sh NEW_DIRECTORY TIDEFSCTL KERNEL coalesce-late`.
The fixture holds the serving owner after a real pack custody `fsync`
until the control request times out. Once released, the owner finishes
publication. On `tidefs/tidefs@9d4a2fa46`, `status` reported the same
attachment and no publication fence, but not the former pack keys.

On `tidefs/tidefs@a184fedf5`, human and JSON status identified the same
attachment, turn 1 and chunk 2. JSON reported both exact former keys
without another coalesce. Retirement raised free 4 KiB backing blocks
from 663 to 699; the previously refused move succeeded, leaving 681.
Three more churn cycles kept that bound with the original descriptor
open (disk sequence 12). After a whole-VM kill, the fresh attachment
reported no old coalescing result, refused the old instance, and read
back the full 64 MiB live volume and 64 MiB snapshot exactly. Ordinary
coalescing and retirement, both selector cuts, and both directory cuts
also passed on Linux `7.0.0-44-generic` in KVM.

The [checked result rule](../../proofs/local-root/VolumeHandleRetirement.v)
keeps one result when the requester misses the reply. The attachment
records it only after the Pool call succeeds and before trying to reply.
Status does not retry publication or grant retirement authority. This
is not durable job status or recovery of an older turn.

| Evidence | SHA-256 |
| --- | --- |
| Stock refusal log | `bddb2cca55d28bcd7c72c059f2894bf539004a094eb6f8a8857d51e937fe9b06` |
| Tested release CLI | `0c49e4be2348076339688fc94b813e5b202b988895112a8a12958c2e73ef6070` |
| Seven integrated cases | `a60f3513d537449c533a5674da6ace33fb297ab2b8132eba504483df96bc5dfe` |
| Rocq check and generated rule comparison | `970237b09d6c0fab9958c34bfbdf2c4e28f08167e06366af8cf07e1dcb03c695` |

### Keep the coalescing result across a no-op retry

The `coalesce-late` case now retries after the timed-out turn commits but
before reading status. On `tidefs/tidefs@5a739fe2c`, the new turn returned
an empty list and replaced the result for turn 1 in status. With the former
keys missing, the test stopped at a pack move that still needed space.

On `tidefs/tidefs@63468669e`, the retry still returned an empty list.
Status reported turn 1 with both exact keys. The fixture used those keys
to retire the former packs. Free 4 KiB blocks rose from 663 to 699; the
move that hit `ENOSPC` then succeeded and left 681. Three more churn cycles
returned to the same free space on the original ublk disk and descriptor
(disk sequence 12). A separate boot after SIGKILL verified the full 64 MiB
live volume and 64 MiB snapshot, empty status for the new attachment and
refusal of the old instance. Ordinary coalescing and cuts before and after
the first selector also passed on Linux `7.0.0-44-generic` in KVM.

Status keeps one nonempty result in memory; a later coalesce with new
candidates replaces it. It is not a job history or retirement authority.
The checked transition ignores no-ops, failures and reply delivery when
deciding whether to replace the saved result.

| Evidence | SHA-256 |
| --- | --- |
| Stock write console | `f06e1ddb2905e3730065e4c1a7a0887f26112272acae833228592a60bbfeb45f` |
| Integrated CLI | `01557f85087aa7e290f2f57eedf14abe6ecdb904cb24d6651cbe608243b2ce8b` |
| Retry and reuse console | `fbc3cc9caeecf20aac536050d64e11a59ffba50032a60589b39e2e60b1bc7a43` |
| Cold recovery console | `0b9a1ef4d797ba3a7fc5b8fa15fcfd7d2ef86861d700c3cbc2a59c5cca6075da` |
| Rocq/refinement check | `6256fef3610981b97005e69100d46e4f058367de05545995245c39ebc2d226d8` |

## Exercise a Pool-selected local pack on ordinary named ublk

The ignored `storage_backend::pack_ublk_test::selected_local_pack_funds_a_new_write_on_original_named_ublk_fd`
carrier in `tidefs-block-volume-adapter-daemon` uses an isolated Linux guest with
ublk, a private fs-verity ext4 mount, and two independent disposable raw members.
Build the test with `--features ublk-host,tidefs-pool-runtime/root-sync-fault`.
In the guest set `TIDEFS_TEST_ISOLATED_UBLK=1` and point
`TIDEFS_TEST_NAMED_PACK_MOUNT`, `TIDEFS_TEST_NAMED_PACK_CONTROL_MEMBER`, and
`TIDEFS_TEST_NAMED_PACK_MEMBER` at the mount and the raw members. Do not run
these cuts on an existing Pool. Each cut uses fresh images. Stop QEMU with
`SIGKILL` at the indicated marker, then boot the same images with the same mode
and the marker's payload in `TIDEFS_TEST_NAMED_PACK_WITNESS`.

| `TIDEFS_TEST_NAMED_PACK_CUT` | Stop at | What the live carrier checks |
| --- | --- | --- |
| `retire-custody` | `NAMED-PACK-CUSTODY-CUT` | Replace a selected victim's staging entry and unlink its old staging name after verifying the pack ranges for that exact raw retirement. Confirm the original ublk descriptor still reads the victim after the raw birth is gone. |
| `1` | `NAMED-PACK-CUT` | Compare with an equal-capacity unmoved control that reaches `ENOSPC`. Confirm address overlap with a retired birth, another acknowledged allocation, and all live bytes on the original descriptor. |

Require the same witness in `NAMED-PACK-COLD` and a passing test in the second
boot. The cold test checks the recovered root, exact live and snapshot bytes,
and the absence of the retired raw birth. These tests cut the guest, not
physical power to the backing media.

### Cut pack publication at the raw selector

Use `TIDEFS_TEST_NAMED_PACK_CUT=selector` on the same guest fixture, with the
pack arm on `/dev/vdc`. Preload the shared library built from
`validation/power-cut/checkpoint-cut.c` only on the writer boot. Create
`/named-pack-selector` and `/cut-selector` before starting the fixture;
the Pool creates `/arm` after syncing pack custody. Use a fresh disk set per
arm. In the first arm, also create `/cut-before-selection`. Kill the guest at
`M2:named-pack-before-first-selector`. In the second arm, leave that marker
file absent and kill at the first durable selector marker. Do not preload
on the cold boot.

Use the acknowledged count and raw birth from `NAMED-PACK-BASE` in the cold
witness. Use the root from that marker before selection, or the root from
`NAMED-PACK-SUCCESSOR` after selection. Pass the pack key from
`NAMED-PACK-SUCCESSOR` as `TIDEFS_TEST_STAGED_PACK` in both cold boots;
set `TIDEFS_TEST_NAMED_PACK_EXPECT_PREDECESSOR=1` only in the first arm.

On Linux `7.0.0-44-generic` at `04eff7363a7c1130e6850429d4959c834062b937`,
the cut before selector generation 69 recovered the predecessor and read
without the new pack. The cut after the first selector sync recovered the
successor. Withholding its selected pack failed the read even though the
old raw birth still existed. Restoring the pack returned the exact live
bytes. Both cold boots verified all 64 acknowledged chunks and the snapshot.
Run log SHA-256: `d75a842ed1c4e6fe192d7ee760eb49820b5d74cea663837ab2f106c4652d04f6`.
This verifies root selection around publication, not raw retirement or
physical power loss.

The Pool links the held, sealed inode into its private `.selected` directory,
syncs the inode and both directories, and checks cold reachability and inode
identity before publishing the root. Selected reads never fall back to the
staging name. [`VolumeHandleRetirement.v`](../../proofs/local-root/VolumeHandleRetirement.v)
checks the inode equality decision used here and models independent bindings
for selected and staging entries. This assumes the backing filesystem honors
hard-link and directory-sync semantics and that only the Pool owner controls
`.selected`. It does not guard against privileged tampering with that private
namespace or qualify pack unlink, coalescing, or mirror performance.


### Refuse an unfunded pack move without allocating backing bytes

Set `TIDEFS_TEST_NAMED_PACK_CUT=pack-no-space` in the same fixture as the
`1` mode. On its move arm, the live owner temporarily raises the raw data
watermark, then attempts a move on the serving backend. The test requires
`ENOSPC`, an unchanged root and member frontier, and an empty backing
directory. It restores the watermark and retries without reopening.

The control `tidefs/tidefs@45c73a1c3` refused the append but left a 64 KiB
staging file and `.selected`. The fix invokes custody after the ordinary
append planner has funded the exact successor and before issuing raw
writes. `VolumeHandleRetirement.v` checks this call order, taking funded
admission and verified custody as inputs, not modeling media I/O.

On Linux `7.0.0-44-generic`, the integrated `tidefs/tidefs@9ac6fd47401cb66eb5e92b37186121f87d1108fa` test binary left the backing
directory empty on refusal. The retry on disk sequence 14 reused an old
raw payload range at chunk 147 and acknowledged chunk 205, where the
unmoved control returned `ENOSPC`. A whole-guest `SIGKILL` before close
was followed by exact live and snapshot verification. Two independent
selector cuts recovered the exact predecessor before the first selector
and the exact successor after its sync. The daemon library reported 313
passes and no failures (one ignored, two isolated fixture cases filtered).

Test binary SHA-256:
`d1d9cf3de0fd146cc96b9682f375593371872fe368db77b7d1e184f8fc07fe6e`.
Integrated log SHA-256:
`2cbb3be9358fd554840825a9aeef7640929219ec9b2f95d30da49630c7060b7b`.
This covers preflight refusal, not external cleanup after a later fault,
physical power loss, installed operator commands, or performance.

### Refuse cold open with missing selected packs

Run `live-owner/run.sh ARTIFACTS TIDEFSCTL KERNEL cold-custody`. The writer
uses the original ublk descriptor to read a snapshot-backed extent, then
replaces it on the live volume and packs a second extent. The harness kills
QEMU while that descriptor is still open. On the next boot, it tries to
attach with an empty bind mount at the backing path. It then restores the
mount and removes only the `.selected` link for the first pack, leaving its
staging link and the pack referenced by the live image intact.

Both attempts must fail before exposing a ublk disk. The test hashes the
whole Pool member before and after each refusal. Restoring the missing
link lets a separate cold attachment verify the complete 64 MiB live and
64 MiB snapshot images. The old owner instance is refused. Before the fix,
replacing the mount let a new owner move another range into the empty
directory, leaving selected ranges on two different backings.

Pool open now validates the pack ranges in the selected live and snapshot
volume maps before completing recovery. This reads referenced pack ranges
and their map metadata, not ordinary raw payloads or unreferenced backing
files. Work scales with the selected references, including snapshots that
share a map. The checked rule in `VolumeHandleRetirement.v` assumes a
complete authenticated map traversal and stable owner-controlled custody.
No on-disk fields or write barriers change.

On Linux `7.0.0-44-generic`, `tidefs/tidefs@3349f8fc9` passed this test and
the placement, staging-cut, custody-cut, coalesce-before, coalesce-after,
unbound, and retirement controls, with exact cold images in all eight.
The cold-custody cut held disk sequence 12. CLI SHA-256:
`70c9c3d22820d2bb5c1badb94a12f206d3bd4b79c1b2d72b42ea100274d3bc5c`.
Cold console SHA-256:
`94d50a14e30daf0ff89148536109d04451a281c428cf0ce4a806fbbf889d791e`.
This covers local ublk custody, not native or remote backing, physical
power loss, or throughput parity.


### Refuse an opaque backing graph on cold open

Run `live-owner/run.sh ARTIFACTS TIDEFSCTL KERNEL cold-nbd-backing` on
Linux/KVM with the matching `nbd` module and `qemu-nbd`. The writer places
packs on an independent ext4 disk and syncs a write on the original ublk
descriptor. The guest is killed with the descriptor open at disk sequence
12. On the next boot the test mounts the same ext4 filesystem and sealed
inodes through Linux NBD, whose server is reached by a guest Unix socket.
The kernel reports no block slave behind that NBD frontend.

Stock `tidefs/tidefs@7ac8c316a` attached and read the selected bytes. With
the fix (`tidefs/tidefs@7256d87a1`), attach refuses before exposing a
ublk device. A whole-member hash confirms the refusal did not change the
member. After mounting the same disk directly, the guest checks all
64 MiB of live data and 64 MiB of snapshot data and rejects the old
attachment instance.

Live configuration and cold open now inspect the same held directory
and apply one block-graph rule before accepting it. The checked
`VolumeHandleRetirement` rules assume complete, stable kernel graph
observations. They do not authenticate the storage behind an opaque
frontend, model physical power loss, or establish performance.

The optimized CLI from `tidefs/tidefs@c7c28ff33` passed on Linux
`7.0.0-44-generic`. Missing selected custody, live NBD refusal, independent
ext4 external journal, and the cut after the first synced selector all
recovered exact live and snapshot bytes with the same build.

| Evidence | SHA-256 |
| --- | --- |
| Stock CLI | `5095e7358c0899d9504c77a74d5849447cb43a59083a9633c6d5a4d8b9e37bd8` |
| Stock cold console | `d9513f0e46cbe16e1358ee8bc29f542f1e4cf296518c173848177353fa9f8a2f` |
| Integration CLI | `99f8a4d432dfdadd689333996cc5792f1132309802676e384e67b5173c186266` |
| Fixed write console | `76d806f101f0d10558d76ee1fd8244a12f52d0e8a695fe6982f8649c001c2646` |
| Fixed cold console | `3f06f115c9b6b1ea43b5e2cc6a7fcf6888a9254585aa18dba4c667d3e8808b00` |


### Refuse volatile local pack backing

Run `live-owner/run.sh ARTIFACTS TIDEFSCTL KERNEL volatile-backing` on
Linux/KVM with `brd` and device-mapper. Stock `tidefs/tidefs@945b41c90`
selected a pack on ext4 over a device-mapper mapping of `/dev/ram0`.
The original ublk descriptor could read the moved extent. After the
runner killed QEMU, recreating the same RAM-backed mount and directory
could not restore the sealed pack. Cold attach refused with missing bytes.

The shared backing check in `tidefs/tidefs@a0200e4d6` rejects known
volatile Linux block devices (`brd` and `zram`) wherever they appear in
the observed dependency graph. This does not certify durability of other
storage. The test refuses both direct and stacked `brd`, then moves a
pack to persistent storage and syncs new bytes on the same ublk descriptor
at disk sequence 12. After a guest cut, the test copies the entire backing
filesystem to RAM. Attach refuses even though the sealed pack is present
and the whole Pool member hash stays unchanged. After restoring persistent
backing, a fresh attach verifies the complete 64 MiB live and 64 MiB
snapshot images and rejects the previous attachment instance.

The release build from `tidefs/tidefs@b9df2f3e6` passed on Linux
`7.0.0-44-generic`. Cold NBD refusal and three live coalescing and reuse
cycles also passed with exact images after their guest cuts. The checked
`VolumeHandleRetirement.admitted_pack_roster_excludes_disallowed_nodes`
rule requires a complete, stable graph and faithful node classification.
This run exercised `brd`, not `zram`, physical power loss or throughput.

| Evidence | SHA-256 |
| --- | --- |
| Stock CLI | `96fcee55e6173a312b3ac62d9d17acb4d83aeabe2c7e44dfec4d575aad501b25` |
| Stock write console | `ccfeb9d6344cfe2336760b334d2885997aa7ee6bf9ca93bc841253db7b977648` |
| Stock cold console | `074334103eb3a620630329e28d198dc883b9491861b944029829f1b321075a5f` |
| Fixed CLI | `60a83864dea7262df65f9b3754006c6fe28fac3208f1f993d39b6f75a54eb681` |
| Fixed write console | `18b2df153daf14b113769ece62555963eb6442e96dffffec9481cf02e64a3c04` |
| Fixed cold console | `5d9e761b6f890c679e2567c87d7ea39f67b0167779483b9edcbd30dcb08f16f9` |

### Refuse Linux null block pack backing

Run `live-owner/run.sh ARTIFACTS TIDEFSCTL KERNEL null-blk-backing` and
`null-blk-named-backing` on Linux/KVM. The stock CLI from
`tidefs/tidefs@b6e8e0736` selected a 64 KiB pack on ext4 over dm-linear
with memory-backed `null_blk`, under both `nullb0` and `tidevolatile`.
The original ublk descriptor read the moved bytes. After the runner
killed QEMU, recreating the RAM disk did not restore the sealed pack.
Cold attach refused because its bytes were missing.

The shared backing check identifies `null_blk` by the registered block
major, not the disk name. Both fixtures refuse direct and stacked RAM
backing, then move a pack to persistent ext4 and sync new bytes through
the original descriptor (disk sequence 12). On a separate boot, the
fixtures copy the persistent filesystem to RAM, with the selected pack
and seal intact. Cold attach refuses without creating a ublk device
or changing the raw Pool member hash. With persistent backing restored,
new attachments verify the full 64 MiB live and 64 MiB snapshot images
and refuse the previous attachment instance.

The release build from `tidefs/tidefs@f7151fd89` passed both modes on
Linux `7.0.0-44-generic`. The `brd`, device-mapper snapshot and ordinary
persistent placement controls passed on the same CLI. The checked
`VolumeHandleRetirement.admitted_pack_roster_excludes_disallowed_nodes`
rule assumes a complete, stable graph and faithful kernel observations.
This prevents new selection on the refused devices; it cannot recover
missing packs and does not qualify physical power loss or throughput.

| Evidence | SHA-256 |
| --- | --- |
| Stock CLI | `6af9dd0e720b7a7270e8440ad26bfd91010f17a7ae79aa5791c85bedae16dfd2` |
| Stock default-name cold console | `13f22d3f95fde3533ec9fc9bbccf9dce1c873d1b0481aae601cc152601da58f8` |
| Stock custom-name cold console | `f22c3d1719b66eb45df52e7373c3ac7888f635fb10127e6e74fdcfb3a5d0a12c` |
| Fixed CLI | `637b0694493270afb5550062ff1cd46d9c19ce28969a656022cd57d4fccb7790` |
| Five live/cold runs | `775b350c48bbbccb1d6e5cbd7dba3ef32572ceedd2caf5126a41b6657b7a8cb2` |

### Refuse Linux SCSI debug pack backing

Run `live-owner/run.sh ARTIFACTS TIDEFSCTL KERNEL scsi-debug-backing`
on Linux/KVM. The stock CLI from `tidefs/tidefs@c45489bb7` accepted a
64 KiB pack on ext4 over dm-linear backed by `scsi_debug`. The original
ublk descriptor read the moved bytes. After the guest cut, a new SCSI
debug disk at the same path did not contain the sealed pack, and cold
attach refused with missing bytes.

The fixed CLI checks the kernel's SCSI host driver, not the disk name
or the configurable product label. It rejects the debug disk directly
and through dm-linear. The fixture then moves a pack to persistent
virtio-SCSI and syncs new bytes on the original descriptor at disk
sequence 12. On a separate boot, cold attach refuses an exact copy of
the sealed backing on the debug disk without changing the raw Pool
member. With persistent backing restored, a fresh attachment verifies
the full 64 MiB live and 64 MiB snapshot images and rejects the previous
attachment instance.

The release build from `tidefs/tidefs@51fdb7524` passed on Linux
`7.0.0-44-generic`, as did the custom-name `null_blk` and persistent
virtio-blk controls. The checked backing rule assumes a complete, stable
graph and faithful kernel observations. This prevents unsafe placement;
it does not recover already missing packs or qualify write performance.

| Evidence | SHA-256 |
| --- | --- |
| Stock CLI | `45bd17e06c86c696b7000b8b813c1e4d8a78da203503eb83312f01e3fecec216` |
| Stock write console | `d7f8129a67b9aa1992cd45e2f8f42b819ce316ca22cdb8b30d6563b897fabcdd` |
| Stock cold console | `6cae48eade6453bbbc44821be2c7e7b7962ee614f59643fd7f700bfc7d823300` |
| Fixed CLI | `53fd14998e98b24ff292064e0bc1130f7a0e6a9ada3f789225c098383c44f763` |
| Three live/cold runs | `fbba5c72209aac1efce52af480be02718495496e9dff1820205f119e867beb22` |

## Share RAM with replayable frame images

Compare `tidefs/tidefs@277a3f685` with `tidefs/tidefs@055fe8bec` on
`experiment/replayable-image-ram`. Build the full CLI and `canonical_block`
test suite from the experiment. Build one initrd per CLI with `mkinitrd.sh`,
placing the CLI at the absolute path recorded in the test binary. Boot each
initrd on Linux `7.0.0-44-generic` in a fresh guest with two disposable
64 MiB ext4 images and `point=replayable-image-ram` on the kernel command line.
No device from the host is passed through.

When the Linux RAM policy is configured, the candidate reserves one 128 KiB
cell for a Pool's retained verification images. It allows up to 16 sectors,
charging one extra sector per entry for its placement and index. No-space
admission disables retention, not writes or fresh verification. Without a
configured policy, the legacy 2,048-image limit remains. This is a Pool-wide
reservation, not per-dataset accounting or a bound on process RSS.

With the only host slot occupied, the candidate kept writing and reading
exact data over ublk without holding a cell. On reattach with room available,
the candidate held a cell, excluded a duplicate Pool claim, and blocked a
whole-slot consumer and a policy change. Clean detach released the cell.
Reopening the member verified the written blocks and a hole. The unmodified
CLI passed the full-node I/O portion but failed the live reservation check.
A focused frame test refused changed bytes with and without an image, and
the Rocq image admission and authentication lemmas passed.

This test does not qualify performance. The runtime stays experimental.

| Artifact | SHA-256 |
| --- | --- |
| Control CLI | `1e816ec9e119255b44d548dc21dfde0e0fb048904a9db4230111093601a96a00` |
| Candidate CLI | `200fcad52afb3e5bf911d37820e5f4246e61ba6f2bab0b38be701eafadd0900a` |
| Shared test suite | `feac3450f49909aed01f6ccbddbab07a49f8ed4fdd093edc1f55e0a99eca1242` |
| Control console | `24822f3a7282c4fcce4803c5e448bbb61163b76dda98cfd3da2e5374d0b3ba53` |
| Candidate console | `187e82529072a3d92fd4f3ade8943850e9dc7a2c65b5117aec062c983390700a` |

## Isolate replayable frame images by dataset

Compare the previous Pool-wide build from `tidefs/tidefs@98f8013f6`
with `experiment/replayable-dataset-images` at `tidefs/tidefs@d27c41c99`.
Use the initrd procedure above with the experiment's `canonical_block`
test suite and `point=replayable-dataset-images` on Linux `7.0.0-44-generic`.
Use fresh guest images for both arms.

The candidate charges one 128 KiB host cell per authenticated dataset
that retains verification images, with up to 16 sectors per cell. It
still caps the member at 2,048 images. Pool catalog, lifecycle, and
allocator frames are verified without retaining templates. All checks
still read the current sector; a cached image only avoids rehashing an
exact match. With no configured policy the global image ceiling remains,
but there is no separate per-dataset ceiling.

The fixture seeded two volumes in one replayable Pool, then held the
first volume's allowance while writing to the second over Linux ublk.
The candidate reserved the second volume's own cell, bypassed retention
for the first volume while its allowance was occupied, and left room
for an unrelated claim. The previous build completed the writes but
failed the dataset-specific reservation assertion. Clean detach released
the reservations. A fresh read-only member view recovered the first
volume, the second volume's writes, and its hole. The earlier full-node
bypass trial also passed with the candidate.

The focused member tests and the Rocq image authentication and dataset
accounting checks passed. This is a node-local correctness result, not a
performance qualification or a cluster-wide budget.

| Artifact | SHA-256 |
| --- | --- |
| Pool-wide CLI | `200fcad52afb3e5bf911d37820e5f4246e61ba6f2bab0b38be701eafadd0900a` |
| Per-dataset CLI | `9d37d167e67b9608cd83fc349e9277aa439f6e4f77bb4e200df92e3e2bde0ddc` |
| Shared test suite | `5942da4339831033e5f2caf5850f05e192499830db01f6d7ba1e8fa6b5ad1879` |
| Pool-wide console | `1fee5560b6d582fe19ce9f19c12cdc07b524b3edaa1c71116e343dd6518d02b2` |
| Per-dataset console | `53739d0bc781b902660cbc70bda6e475ec4ce227c84b200b0ac328ca1a9d30ca` |
| Full-node bypass console | `3af7bd5a3e6e9d9dbf88ab617ff261c7439c9ef1436dfbe95b54237cb8e00869` |

### Require ext4 write barriers for local pack custody

Run `live-owner/run.sh ARTIFACTS TIDEFSCTL KERNEL ext4-barrier-backing`
for direct ext4 backing, or `ext4-barrier-loop-backing` to put the
pack filesystem in a loop image hosted by ext4. The loop case disables
barriers on the outer ext4 filesystem only.

Stock `tidefs/tidefs@d2a2b04b1` acknowledged a move into either
configuration and read the selected bytes on the original ublk descriptor.
On Linux `7.0.0-44-generic`, the block trace on the write-back pack disk
recorded 11 requests in the direct case and 26 in the loop case. None
carried a flush or FUA flag. This observed a missing barrier, not
physical power loss.

The fixed Pool refuses to configure or open those mounts with barriers
disabled. Disabling barriers after configuration also refuses the move
without creating a staging entry. Re-enabling barriers lets the original
ublk descriptor read the moved extent and complete another synced write.
The successful moves issued flushes to the pack disk. After a QEMU kill,
the fixture disables barriers again with the same sealed inode present.
Cold attach refuses before exposing a device, and a whole-member hash
shows the refusal did not change the member. Restoring barriers recovers
all 64 MiB of live data and 64 MiB of snapshot data. The old attachment
instance cannot issue a move.

`VolumeHandleRetirement.admitted_pack_ext4_mount_reports_barrier` checks
the option required for each observed ext4 filesystem. The running Pool
checks the kernel's effective options for the held graph, including ext4
loop image hosts. Keep that graph and its policy stable during each
custody operation. This does not certify the underlying devices or
qualify the durable-write performance gate.

The optimized CLI from `tidefs/tidefs@b6b26365d` passed both refusal
and recovery cases. The accepted direct move had 8 requests carrying
flush or FUA flags; the loop move had 16. The same build passed three
live coalescing and reuse cycles and the ext4 external-journal control.

| Evidence | SHA-256 |
| --- | --- |
| Stock direct write console | `c8dd091b91dfac08139fe6469e54c67df836f4f1d3632ef55352bbb429552bb3` |
| Stock loop write console | `261505c87c554dccbb01da2ef74ca627d1f3d7ff5330d3b71976a20d19128938` |
| Fixed CLI | `b4816d1659d3129531b39dacca75380357fe5c3788ff4ea26eee68bef30cc6a1` |
| Fixed direct cold console | `b4b8b35dd8627c680c3064d30b0cb10da94f4f5cd633da95436a8edfef9a5901` |
| Fixed loop cold console | `d2461d4c7875ec2e8006ac89aaaec01ad6bb11c3ebfc51a868484ce408382431` |

### Require Btrfs write barriers for local pack custody

Run `live-owner/run.sh ARTIFACTS TIDEFSCTL KERNEL btrfs-barrier-backing`
with the Btrfs tools and modules used by `btrfs-backing`.

On Linux `7.0.0-44-generic`, stock `tidefs/tidefs@9c39bc01a` accepted
an independent Btrfs mount with `nobarrier`. It selected a sealed pack
and read it on the original ublk descriptor. The complete trace had
31 requests to the write-back pack disk, with no flush or FUA flag.
This observed a missing barrier, not a physical power-loss outcome.

The new check refuses the disabled mount and its bind alias. Disabling
barriers on the already-configured mount refuses a move without creating
a pack entry. Restoring barriers lets the original descriptor move the
pack and complete another synced write. The successful move issued 12
flush or FUA requests. The guest is killed without closing the writer.
Cold attach refuses while barriers are disabled and the original sealed
inode is still present. No block device is published, and the raw member's
whole-device hash is unchanged. Restoring barriers recovers all 64 MiB
of live and 64 MiB of snapshot data and rejects the old attachment instance.

`VolumeHandleRetirement.admitted_pack_btrfs_mount_has_no_nobarrier`
checks the required observation. TideFS uses the held directory's mount
ID to read effective Btrfs superblock options from a bounded mountinfo
scan. A missing or incomplete row fails closed. Keep the graph and its
write-barrier policy stable during each custody operation.

The optimized CLI from `tidefs/tidefs@efba18d6e` also passed the ordinary
Btrfs backing and unidentified loop controls, both ext4 barrier cases,
and three live coalescing cycles that made room for a refused allocation.
This does not qualify performance or change the on-disk format.

| Evidence | SHA-256 |
| --- | --- |
| Stock write console | `bdfbdc0623daa051e51501412e51e99271dd62811c6eb3e72f8c9701fe8d2072` |
| Integrated CLI | `bb19276a52c6d8e44e5f89e7ec0dc22d7ea7815704995e5af536b74291828a18` |
| Fixed write console | `585e8e7685bdeca0516ca4fe27e93c14102f596c7b84992386e65411600d969f` |

### Refuse transient device-mapper snapshot pack backing

Run `live-owner/run.sh ARTIFACTS TIDEFSCTL KERNEL dm-snapshot-backing`
with `dmsetup`, an enabled device-mapper driver, and the Linux snapshot
and buffer I/O modules. The guest uses two distinct virtio disks for the
snapshot origin and copy-on-write data.

On Linux `7.0.0-44-generic`, stock `tidefs/tidefs@debfa5bb9` approved a
transient snapshot (`N`), selected a sealed pack, and read it on the
original ublk descriptor. The host killed the guest while that descriptor
was open. After recreating the same snapshot with the same two disks,
the configured directory was empty and cold attach failed on the missing
pack. This is actual loss of the transient mapping after a guest reboot,
not a failure of the physical disks.

The fixed Pool refuses the transient snapshot before it selects a pack
directory or creates a pack entry. It accepts a persistent snapshot (`P`)
and moves a pack without changing the open ublk attachment. After a
separate guest kill, an outer transient mapping presents the exact inner
snapshot's sealed inode. Cold attach refuses it without changing the
raw member hash or creating a block device. With just the persistent
snapshot, fresh attachment recovers all 64 MiB of live and 64 MiB of
snapshot bytes and rejects the old attachment instance.

`VolumeHandleRetirement.admitted_dm_snapshot_reports_persistent_metadata`
checks the required positive metadata observation. Linux reports the
exception metadata in active status. TideFS uses the status ioctl, not
the target configuration. Device-mapper-backed packs require access to
`/dev/mapper/control` and `CAP_SYS_ADMIN`; failure to read complete active
status refuses custody. This assumes a stable graph and target tables
during custody. It does not certify every target, guarantee that a COW
device cannot fill, or change ordinary Pool members or the on-disk format.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Stock write console | `f7c9047f44bcdb74907cf762a25f6114d0171386fa9b324b3ab7e707db549257` |
| Stock cold console | `deeed44c46a04819b760e7f92858170f2f25565c812c887c3009394e75e19c9d` |
| Integrated CLI, `tidefs/tidefs@f16a8ac04` | `ede6797ca7e0b8f46603c6c275b085e576db2393dddb3e09468d9da9d7d75e20` |

## Read-only catalog RAM

Use `experiment/readonly-catalog-ram` at `tidefs/tidefs@bcaf367de` to
build the `canonical_block` test and its CLI. Boot separate guests with the
same kernel and fresh ext4 member and tier disks. Pass
`point=readonly-catalog-ram` to the guest initramfs. For the control, use
the CLI from `tidefs/tidefs@726403a00` at the absolute executable path
recorded in the test. The mirror regression uses `point=readonly-mirror`.
The test needs a fresh private `/run` because it initializes host policy.

On Linux `7.0.0-44-generic`, the candidate took the exact dataset's
shared node RAM cell when available and released it on detach. The
control left that cell free while attached. When a whole-slot consumer
held the only slot, the candidate attached without retaining the
catalog image; policy updates worked after the consumer released its
slot, even with the read-only export still attached.

Both candidate arms read exact data and holes directly through ublk. A
byte change in a sibling's catalog row made both reads fail with `EIO`.
After restoration, the same device returned the original bytes and
holes. The mirror regression also passed with an untrusted runtime
anchor: one surviving root copy served reads without repair or takeover.
The 38 focused Rust tests and two Rocq checks passed. This covers the
optional catalog copy, not the decoded placement map, total process
memory, or any clustered path. No performance claim is made.

| Artifact | SHA-256 |
| --- | --- |
| Control CLI | `7dffa1d1794b1280f8f357c17c6ff832ede4f750ccef8fa98a2be3579bee199b` |
| Candidate CLI | `5705196c841dc9476ff3da47352cd11c813f7981a88ad75b1e9d191d120147b8` |
| `canonical_block` test | `19373a6634c418df032478549f0fb85047156061a322f02b986e778b07a96b86` |
| Control console | `f3a0a160954e47c808c6030680d907d1a93c9d20c46375c5922bc68474ab1951` |
| Candidate console | `f4f31760d0c39385eee0ed484e35c34bf6f9853d958cd448763910c4b1cc6eb5` |
| Mirror regression console | `3c2fc1da5e141e6f642da3edff8a93968d43b26a41a1e22c034aff82bb818af7` |
