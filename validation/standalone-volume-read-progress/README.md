# Standalone named-volume read progress

Run this fixture as root in a disposable Linux 7.0 or newer guest with
`/dev/ublk-control`, a C compiler, Python 3, and a block-enabled `tidefsctl`.
The scratch directory must be private and on an ordinary local filesystem.
The fixture creates and removes only its own loop member and ublk devices.

## Recover after a provider barrier error

Use a new guest with a private `/run` and no TideFS owners. Run
`python3 -IB run.py "$ctl" "$scratch" --cold-receipts provider-fault`.
Only the fixture's provider gets the member fault. The first dirty FLUSH
must be waiting on the checkpoint when the provider fails its barrier.
Wait for retirement to stop. Require `EIO` on both FLUSH attempts and on
the sibling's direct read and write, with the original owner, provider
and both devices still present. Then kill the private provider. Both
queues must exit without a signal to the owner. Reattach and verify the
last synced bytes on both volumes. Write and flush a different sibling
block, then attach both volumes again. Only the new write may appear.
Appended but unselected bytes are not evidence of recovery.

## Hold the shared READ worker

Use a new guest with at least four CPUs, a private `/run` with no
`/run/tidefs`, and permission to trace the test service. For example:

```sh
python3 validation/standalone-volume-read-progress/run.py \
  /path/to/tidefsctl /var/tmp --hosted-payload --primary-blocks 8 --require-overlap
```

The fixture gives its own production provider a four-CPU view. It requires
two READ workers and stops one at `splice` from this trial's loop member,
before the first payload-sized transfer. The primary must still be waiting
when the sibling returns. Repeat with `--primary-blocks 1` for the single
block case or add `--write-sibling` for a synchronous sibling write. All
cases check exact bytes through the devices after a fresh attachment.
These are progress tests. Do not use the forced CPU view for timing.

## Owner-side read control

An interposer in the standalone owner cannot stop the shared provider's
native transfer. Use the command below only for an owner that issues the
member read itself:

```sh
python3 validation/standalone-volume-read-progress/run.py \
  /path/to/tidefsctl /var/tmp --primary-blocks 8 --require-overlap
```

The fixture creates two named volumes under one standalone Pool owner and
writes a distinct 64 KiB allocation to each. After a clean stop, a test-only
interposer holds the first payload-sized member read for a 32 KiB `O_DIRECT`
request on the primary volume. A 4 KiB direct read is then issued on the
sibling volume through its separately opened Linux device. To check the
single-block path, omit `--primary-blocks 8` and keep `--require-overlap`.

An implementation that releases the shared Pool mutex after pinning the
exact allocation prints `standalone sibling read completed during held
payload`. A control build without the range-read path must run the 32 KiB
case without `--require-overlap` and print `standalone sibling read waited
behind the Pool owner`. Both reads must return exact bytes, both attachments
must stop cleanly, and a fresh reopen must verify both 64 KiB allocations.

To hold the first read of the primary allocation's exact receipt instead,
add `--hold-allocation-receipt`. The fixture matches the receipt by key,
not by read size. For an eligible 32 KiB read, add `--primary-blocks 8`
with `--require-overlap` on the fixed build and without it on the
`tidefs/tidefs@1bf853c60` control. Both builds allow overlap during a 4 KiB
receipt hold or a payload hold. Add `--check-range-fallback` for the 32 KiB
case: verify exact bytes with an unreadable receipt, refuse damage outside
the reply but within the allocation without touching the read buffer, and
verify the restored bytes on the same descriptor and after reopen.

Add `--staged-receipt` to the 32 KiB case to overwrite the leading block
before holding the receipt. The candidate must let the sibling read finish
and return the staged block with the verified committed bytes. The baseline
holds the Pool during the receipt read. The same damage checks apply, and
the staged overwrite must survive FLUSH and clean reopen.

Use `--cross-leaf-receipt --hold-allocation-receipt --check-range-fallback`
for a read across the 1 MiB leaf boundary. This holds the second allocation's
receipt. Add `--require-overlap` for the candidate. The fallback check damages
that receipt, then damages the second allocation outside the returned slice.

Replace `--cross-leaf-receipt` with `--same-leaf-receipt` to test two
allocations within one leaf. The reply must include the zero block between
them. The second receipt and allocation get the same damage checks.

Use `--absent-neighbor left` or `--absent-neighbor right` instead of
`--cross-leaf-receipt` to check a hole beside a single allocation. The reply
must put the zero block on the chosen side and preserve the data block.

Use `--mapped-padding` instead to read one 32 KiB allocation between two
4 KiB holes in the same leaf. Use `--full-mapped-padding` for the same
allocation in a 1 MiB read at a 1 MiB offset. The block trace checks that
the latter is one request. Add `--write-sibling` to check a synced sibling
write, and `--check-range-fallback` for unreadable receipt and damaged
payload checks.

For the mirror comparison, use `--pair-mirror --hold-allocation-receipt
--mapped-padding --write-sibling`. Add `--require-overlap
--check-range-fallback` on the candidate: the sibling must sync during the
held receipt read, and a damaged peer receipt must still return exact
bytes and both holes. Replace `--mapped-padding` with `--same-leaf-receipt`
to hold the second allocation's receipt. Omit the two candidate flags on
the in-leaf baseline. Use `--cross-leaf-receipt` instead of
`--same-leaf-receipt` to hold the second receipt across a leaf boundary.
For that comparison, omit `--require-overlap --check-range-fallback`
on the cross-leaf baseline and add both flags on the candidate.
Replace `--mapped-padding` with `--absent-neighbor left` or
`--absent-neighbor right` to hold the one allocation beside a cross-leaf
hole. Both placements require overlap and exact data and zeros on the
candidate, including after a damaged peer receipt forces guarded fallback.

For the bounded mirror pair with outer holes, use `--short-padded-pair
same` or `--short-padded-pair cross` instead of `--mapped-padding`. Both
read 20 KiB in one request. The candidate must let the sibling sync during
the held second receipt and recover exact bytes with a damaged peer
receipt. Use `--short-padded-pair wide-gap` without `--require-overlap`
to verify that a two-block interior gap still holds the owner.

Use `--full-padded-pair` to hold the second allocation's receipt in the
same 1 MiB range. Use `--full-padded-triple` without `--require-overlap`
for the guarded control with three allocations.

Use `--full-cross-padded-pair` to start the 1 MiB read at a 512 KiB offset,
with one allocation in each leaf. The hold targets the right allocation's
receipt. Use `--full-cross-absent-leaf left` or `--full-cross-absent-leaf right`
for the same read with one leaf missing. The hold targets the sole allocation.
Use `--full-cross-mapped-hole left` or `--full-cross-mapped-hole right`
when the leaf on the chosen side is present but its only data lies just
outside the request. Reopen checks that block as well as the read range.
Use `--full-cross-pair-beside-hole left` or `--full-cross-pair-beside-hole right`
when both allocations are on one side. The right variant maps a block just
before the request so the hole is in a present leaf. Both hold the second
allocation receipt.

Use `--full-cross-shared-allocation` when both spans come from one FLUSH.
The hold targets their shared receipt. With `--check-range-fallback`, the
damage check corrupts a byte in the allocation outside the requested range.
Use `--short-shared-allocation` for the same check in a single 24 KiB read
at a 4 KiB offset within one leaf.
Use `--short-sparse-pair` for that read with the two spans in distinct
allocations. The hold targets the second receipt;
`--check-range-fallback` checks both allocations.
Use `--full-shared-spans` for three sparse spans of one allocation in a
single 512 KiB read at 1 MiB plus 4 KiB. As with the two-span probes, the
damage check targets a byte outside the requested range.
Use `--sparse-two-allocations` for the same read with the middle span in
a separate allocation. The hold targets its receipt, and
`--check-range-fallback` checks both allocations.
Use `--cross-leaf-scatter` for a 1 MiB read starting at 512 KiB, with two
spans in the left leaf and one in the right. The hold targets the right
allocation's receipt.
Use `--short-cross-leaf-scatter` for the same three-span layout in a
48 KiB read starting 24 KiB before the leaf boundary.

The hold establishes sibling progress, not speed. It does not cover
mounted or clustered carriers.

## Hold the volume map

Use `--interior-read 1 --hold-volume-map --primary-blocks 8` to hold the
bottom map of a two-level volume map. On the candidate, add
`--require-overlap`. Use `--interior-read 1 --hold-volume-map --absent-leaf
--require-overlap` for a hole that the bottom map proves. Use
`--interior-read 5` for the deepest supported map. A build that detaches
only one interior node still waits at that depth; the current build must
allow overlap, refuse a damaged map and reopen exact bytes.

Use `--hold-volume-map --primary-blocks 8` to hold the map for a populated
32 KiB request. Use `--hold-volume-map --absent-leaf` for a 4 KiB read of
a hole in the next leaf. The fixture follows the seeded allocation's key
back through its leaf to the exact primary map. Use `--require-overlap`
on the fixed build and omit it on the control. The receipt and payload
controls still allow overlap. Each map run warms both paths, damages the
primary map, and requires both reads to fail without touching the read
buffer. Both return exact bytes or zeros again after restoration.

Use `--hold-volume-leaf --mapped-hole --primary-blocks 256 --write-sibling
--require-overlap` for a traced 1 MiB hole read across a mapped leaf and an
absent one. Both builds allow the sibling sync during the hold. The leaf
read count distinguishes the baseline (two) from the fixed build (one).
The probe also checks damage refusal and exact zeros after reopen.
Use the same command with `--primary-blocks 128` for a 512 KiB hole
entirely inside the mapped leaf. The baseline also reads that leaf twice;
the fixed build reads it once.

Three rotated timing orders checked 4,096 warm direct reads per size
and arm on Linux `7.0.0-44-generic`, using the same workload and OpenZFS
2.4.1 kernel reference as the range comparison below. A separate 32 KiB
trace counted seven member reads and 68,415 bytes on both builds.

| Arm | 4 KiB IOPS / p95 | 32 KiB IOPS / p95 |
| --- | ---: | ---: |
| Range-only control | 1,813 / 0.590 ms | 1,769 / 0.594 ms |
| Level-zero map handoff | 1,901 / 0.610 ms | 1,757 / 0.606 ms |
| OpenZFS zvol | 9,545 / 0.112 ms | 7,404 / 0.132 ms |

Throughput variation exceeded the 5% noise allowance. These results
show sibling progress during the hold, not an uncontended speedup or
parity. Leaf I/O still holds the owner on populated reads.

| Artifact | Revision or SHA-256 |
| --- | --- |
| Control CLI, `tidefs/tidefs@fbd5c3b58` | `30c7ea64c590798f73a710ada33042aa72fe09c1c25d2e366f60050fe34d4a8e` |
| Tested CLI, `tidefs/tidefs@d2c217338` | `41c227272776b6ee37502e6741dac852411fce1be692a0c932fea894822e6b99` |
| Linux carrier and timing log | `1e23d7b1328f81a8f1cd9144bf00681e8ca262618e23ef9d7ec072dfd62117ee` |

## Read staged blocks during a sibling member sync

For standalone reads of staged data, run `--pending-read full` on the
baseline and add `--require-overlap` on the candidate. The primary export
stages 32 KiB, including one zeroed block, before the fixture holds an
actual sibling member sync. The primary must return exact bytes before
release. `--pending-read partial` stages only seven of the eight blocks
and must wait. Both exports are checked after clean reopen.

Use `--pending-read wide-full` for a 128 KiB read at a nonzero offset.
Add `--require-overlap` for the candidate. With `--pending-read
wide-partial`, the final block is not staged and the read must wait.

Use `--pending-read empty` to read zeros from an untouched primary export
during the sibling sync. Add `--require-overlap` for the candidate. Use
`--pending-read mapped-hole` to read the same zero range from a populated
volume; that read must wait for the Pool owner.

Use `--pending-read empty-overlay` to stage one block on each side of a
leaf boundary before the first map is published. Add `--require-overlap`
for the candidate. The read checks both staged blocks and the intervening
zeros during the held sibling sync. A clean reopen checks the same range
after the first FLUSH.

Use `--pending-read full-empty` or `--pending-read full-empty-overlay`
for the 1 MiB versions. The Linux block issue trace checks that each probe
submits one read at the requested nonzero offset. Use `--pending-read
full-mapped-hole` without `--require-overlap` for the guarded control.

Use `--pending-read known-holes` to stage the last block of a committed
allocation and read it with seven adjacent holes. Add `--require-overlap`
for the candidate. `--pending-read wide-partial` must still wait when the
last block needs committed payload; `--pending-read mapped-hole` must wait
when no staged edit has captured the leaf map.

Use `--pending-read full-captured` for the traced 1 MiB read across two
dirty leaves. It checks staged data, a discarded block and known holes.
Use `--pending-read full-captured-partial` without `--require-overlap`
for the control that still needs one committed block.

## Hold the private copy after write admission

Run `validation/mounted-volume-preparation/instrument.py SOURCE copy` in
disposable source copies of the baseline and candidate before building.
Run both with `--hold-edit-copy --edit-primary write --write-sibling`.
Add `--require-overlap` for the candidate. The fixture gates the copy into
the private map after capacity admission, not a member syscall. The sibling
must write and sync while the primary write is still held. Both volumes
must reopen byte-for-byte. Use an uninstrumented build for the
[append-limit zero-range checks](#zero-a-mapped-range-at-the-append-limit).

## Hold the predecessor map during a dirty FLUSH


<a id="installed-flush-map-walk-5466ee2c"></a>

The [disconnected install of `tidefs/tidefs@5466ee2c`](../offline-transfer/README.md#offline-verified-5466ee2c)
passed seven real standalone ublk trials on packaged Linux `7.3.8`.
The sibling synced while a primary FLUSH held a bottom node when the walk
needed six nodes, whether the edits used separate bottom nodes, separate
parents, or shared ancestors. The corresponding seven- and eight-node
controls waited for the hold to release. A damaged held map returned
`EIO` without changing the Pool selector; the original descriptor retried
the staged edit after repair. All seven trials reopened both devices and
checked exact direct reads.

Rocq 9.0.1 closed four `DirtyVolumeMap` properties covering node counts,
the walk bound and predecessor births. The runtime trial covers a local
singleton and clean reopen, not crash durability or sustained performance.
Guest console SHA-256: `66863bc7514d23f03f1cd6b924621bbb9c460f13b5d9c38b3d025790cbea6fcf`.

Use `--hold-volume-map --flush-primary --write-sibling --require-overlap`
with ordinary standalone ublk. The fixture stages an aligned overwrite
before arming the hold. The sibling writes and syncs before the primary
FLUSH returns. Both volumes must reopen with the exact bytes. Omit
`--require-overlap` for a control that holds the owner during the map read.

Use `--hold-volume-map --flush-primary --fault-flush-map --require-overlap`
for the refusal case. The sibling only reads. The primary FLUSH must
return `EIO` without advancing the Pool selector. Restore the damaged map
byte and retry on the same descriptor without restaging the write. Reopen
must return the exact overwrite and both sets of unchanged bytes.

Add `--flush-map-level 2` to either case to hold the bottom predecessor
node in a three-level map. `--flush-map-level 1` checks the existing
two-level overlap.

Add `--three-bottom-flush` to the two-level case to stage edits in three
branches and hold the third bottom node. Use `--fault-flush-map` to check
that damage leaves the selector unchanged and that the same descriptor
can retry after repair.

Use `--bottom-flush-width 8` with the same two-level map hold to test the
last node within the standalone walk budget. Omit `--require-overlap`
on the six-node baseline.

With `--flush-map-level 2 --bottom-flush-width 3`, the three edits are
64 GiB apart and use six descendant slots, including their parent nodes.
Require overlap on the current build. Four edits use eight nodes. Use
`--bottom-flush-width 5` without `--require-overlap` for the guarded
ten-node control.

With `--flush-map-level 4 --bottom-flush-width 3`, the edits are 256 MiB
apart. The three bottom nodes share three ancestors below the root, so
the sibling write can sync during the hold. With `--flush-map-level 5`
the walk needs seven nodes. It waits on the six-node baseline and
allows overlap on the eight-node build.

For a four-level map, combine `--flush-map-level 3` with
`--flush-pair-boundary branch` to stage an 8 KiB overwrite across 256 MiB
and hold its second bottom map node. Use `--flush-pair-boundary outer`
to test the 64 GiB split. Both fit the standalone walk budget; require
overlap on the current build.

For a five-level map, use `--flush-map-level 4` with no pair boundary for
the single-path overlap and fault cases. Add `--flush-pair-boundary branch`
or `--flush-pair-boundary outer` to check two paths at the same depth.
Both fit the six-interior-node budget; the baseline with a four-node
admission limit waits.

Use `--flush-map-level 5` for the same standalone checks at maximum
map depth. The single-path case and `--flush-pair-boundary branch`
(256 MiB split) allow overlap. The `--flush-pair-boundary outer` case
crosses 64 GiB and also allows overlap on the eight-node build. Add
`--fault-flush-map` to either split to verify that damage to the second
bottom node does not advance the selector.

With `--flush-map-level 5 --flush-pair-boundary top`, the staged 8 KiB
overwrite crosses 1 EiB on a sparse volume. The two paths need ten
descendants. Omit `--require-overlap` on the eight-node baseline and add
it on the ten-node build. Use `--fault-flush-map` to check refusal without
selection and retry on the same descriptor.

To hold packing instead, use `instrument.py SOURCE flush-pack` from
`validation/mounted-volume-preparation` on disposable source copies. Run
`--hold-serial-pack --flush-primary --flush-map-level 4
--flush-pair-boundary branch --write-sibling`; add `--require-overlap`
only on the candidate. Keep `--hold-volume-map` on the uninstrumented
guarded-read and damaged-map controls.

To exercise a declined pin read, use the same `flush-pack` instrumentation
with `--hold-serial-pack --short-flush-map --flush-primary --write-sibling`.
Add `--require-overlap` only on the candidate. The fixture injects a short
read at the exact predecessor map, confirms it happened before packing,
and checks the original FLUSH and exact reopen after releasing the hold.

To test an occupied permit, use `flush-pack-credit` instrumentation and
add `--short-map-occupied` to that command. An empty-map serial FLUSH holds
the permit through the short read and subsequent packing. Add
`--require-overlap` on the baseline only: the sibling write passed on the
baseline and waits on the fixed build. Omit `--short-map-occupied` and add
`--require-overlap` to check the free-permit path on the fixed build.

For packing beyond the map-node budget, run `--hold-serial-pack
--wide-flush-map --flush-map-level 4 --flush-primary --write-sibling`.
The four edits touch separate 64 GiB branches of a five-level map. Add
`--require-overlap` for the candidate, optionally with `--pair-mirror`.
For the guarded singleton control, replace `--hold-serial-pack` with
`--hold-volume-map` and omit `--require-overlap`.

To hold a sibling's actual member sync before issuing the wide FLUSH,
replace `--write-sibling` with `--pack-during-sync`. With `--require-overlap`,
the candidate must reach packing while the sync is held. Releasing packing
must not select a root or complete either FLUSH before the sync is released.

With `flush-pack` instrumentation, run `--hold-serial-pack --pack-during-sync
--flush-primary --flush-map-level 5 --flush-pair-boundary top` on a plain
singleton. Both builds must pack during the held member sync without
selecting a root. The fixture then holds the real second bottom-node read
and starts a sibling write and sync. Add `--require-overlap` for the build
that reuses the leaf pack after verifying the map outside the lock. Check
both volumes' data and the adjacent holes after reopen.

Add `--pair-mirror` to the serial packing comparison and the guarded map
read control to run on two raw members. Omit `--require-overlap` for the
guarded map read. Use `--flush-pair fault --pair-mirror` for the mirrored
selector-failure and recovery check.

For a bounded serial mirror FLUSH, run `--flush-primary --pair-mirror
--flush-map-level 4 --flush-pair-boundary outer --hold-volume-map
--write-sibling`. Add `--require-overlap` for the build that verifies both
copies off-lock. On that build, repeat with `--short-mirror-map` to check
guarded fallback. To pack during a held member sync before the map hold,
replace `--hold-volume-map --write-sibling` with `--hold-serial-pack
--pack-during-sync` and use the `flush-pack` instrumentation. In each
comparison, check that the primary FLUSH doesn't publish or reply early
and that both volumes and the adjacent holes reopen exactly.

For the deepest serial mirror comparison, use `--flush-map-level 5
--flush-pair-boundary top` with the same direct map hold. The eight-node
baseline waits; the ten-node candidate must let the sibling sync during
the second bottom-node read. Repeat with `--short-mirror-map` to check
fallback and exact reopen. `--flush-pair success --pair-mirror` still
requires one selecting generation on both members.

### Signed deepest mirror FLUSH

The [disconnected install of `tidefs/tidefs@bb73a1a3`](../offline-transfer/README.md#offline-verified-bb73a1a3)
ran the checked-in fixture through two actual Linux ublk devices on
packaged Linux 7.3.8. The sibling write synced during the held deepest
map read. With a short read injected on the peer, the fixture observed
guarded fallback as well as overlap. Neither primary FLUSH replied
early. Both subsequent cold attaches verified the updated bytes and
adjacent holes. The first short-read trial stopped at an assertion that
expected no overlap and did not verify fallback or reopen.

The paired success arm selected generation 8 on both members and all
three volumes reopened byte-for-byte. In a separate one-member selector
fault, both FLUSH requests returned `EIO` and both retries stayed fenced.
A fresh attach recovered the complete successor in this trial. The
fixture also permits the exact predecessor, but not a mixture. This is
an injected I/O failure, not a physical power cut or throughput result.

Rocq and `rocqchk` checked `DirtyVolumeMap` on the tested revision. The
model bounds the two-path read and requires the owner, root, and observed
node births to agree before using its result. It does not prove media
persistence or measure scheduling progress.

| Artifact | SHA-256 |
| --- | --- |
| Four-arm ublk repeat | `cca4172bf8e7997b561c1c8fa90c30b7bec892d11dae23431ddab386180ffc51` |
| Initial run with the short-read assertion stop | `8a6fcb1eb1c119698144570ddd69393475cb8da13c110df8f6a094e9aa617e92` |
| Combined Rocq check | `7c15d37475987637d47ba3806c1cdfa508dc440fa3b4b12c3f393873745db830` |

### Signed deepest ready-pair FLUSH

The [disconnected install of `tidefs/tidefs@dc0544005`](../offline-transfer/README.md#offline-verified-dc0544005)
ran the two-ready-request fixture on packaged Linux 7.3.8. An unrelated
clean FLUSH completed during the held deepest sparse-map read, before
either paired request replied or selected a root. Both requests selected
one generation (9) on both members. An injected short peer read still
allowed overlap and fell back to the guarded mirror. All three named
volumes reopened byte-for-byte in both trials.

In two other trials, a failure before selection and a one-member selector
failure both returned `EIO` to both callers and fenced both retries. Fresh
read-only attaches verified the complete predecessor in the first case
and the complete successor in the second, with no mixed result. This is
not a physical power cut or a throughput comparison.

Rocq and `rocqchk` checked `DirtyVolumeMap`: `mirror_pair_work_bounded`
bounds the combined candidates at 44, and
`mirror_pair_wide_side_keeps_eight_paths` preserves the detached work bound
on the wide side. The model does not prove thread scheduling or media
persistence.

| Artifact | SHA-256 |
| --- | --- |
| Four-arm ublk run and Rocq check | `c8f7b49a2812efe1da3d936e3ad3c2253e1d8baad176805f5d132a6dfef5c2f5` |
| Normalized guest outcomes | `abe87a31b49800679b1b5a783cbee05f49373b43f30c52cdba78528fd391fdfd` |

### Signed cold ready-pair FLUSH

The [disconnected install of `tidefs/tidefs@963aab361`](../offline-transfer/README.md#offline-verified-963aab361)
held the first receipt reservation append on a cold mirror with Linux
7.3.8 ublk. Neither FLUSH replied or selected a root during the hold.
Releasing it selected only generation 7 on each member. Failing that
append in a separate arm selected no successor: both FLUSHes and both
retries returned `EIO`. All three volumes reopened byte-for-byte in
both arms, with the original bytes in the failed arm.

Rocq and `rocqchk` checked `ReceiptCeiling`: the reservation requires
both exact copies, a failed marker fences both requests, and repricing
requires a funded, verified marker. These are not timing or power-cut
results. Run and model log SHA-256: `c63020b5cd14a329f7547334a25b82c66d1c4890cac7c4c989a946512632f866`.

## Hold an interior map node

The unshipped two-level experiment uses one shared raw pin for up to
two map nodes and one leaf. It
rechecks every observed identity under the same Pool owner before
using the result. It retains no map between requests. The mounted and
clustered paths do not change.

On `experiment/two-level-ublk-map`, add `--two-level-map` to
`--hold-volume-map --primary-blocks 8` or `--hold-volume-map --absent-leaf`.
The fixture holds the exact interior node of a 257 MiB primary volume.
Use `--require-overlap` for the candidate. The sibling direct read
finished during the hold for both candidate runs and waited in both
control runs. Both builds refused populated reads and inner holes when
the interior node was damaged, without changing the caller buffer. A
hole at a missing root edge still returned zeros. Root damage caused
all three paths to refuse. Both restored and reopened with exact bytes.

For timing, use 1 GiB loop members for both carriers and the same 257 MiB
volume geometry. Seed and sync the same 512 KiB and reopen and warm it
for each batch. Run 4,096 random 4 KiB direct reads in each of three
rotated orders: zvol/control/candidate, candidate/zvol/control, then
control/candidate/zvol. The reference used `ashift=12`, 4 KiB volume
blocks, checksums on, compression off, `primarycache=all`, and
`sync=standard`. All reads returned exact bytes on Linux `7.0.0-44-generic`
with OpenZFS 2.4.1 kernel modules.

| Arm | Run 1 IOPS / p95 | Run 2 IOPS / p95 | Run 3 IOPS / p95 | Median IOPS / p95 |
| --- | ---: | ---: | ---: | ---: |
| Control | 2,385 / 0.606 ms | 1,880 / 0.984 ms | 2,045 / 0.627 ms | 2,045 / 0.627 ms |
| Candidate | 2,340 / 0.644 ms | 1,910 / 0.667 ms | 1,994 / 0.635 ms | 1,994 / 0.644 ms |
| OpenZFS zvol | 12,855 / 0.092 ms | 11,187 / 0.123 ms | 13,310 / 0.105 ms | 12,855 / 0.105 ms |

Throughput varied beyond 5% in every arm. The handoff established
sibling progress, not an uncontended speedup. It missed the OpenZFS
target and stays off `master`.

| Artifact | Revision or SHA-256 |
| --- | --- |
| Control CLI, `tidefs/tidefs@5b3b89fbe` | `7ad7a246b41cb301ec66914298c2857f7b25d9e897dc86d769d5ba689bb0f5dd` |
| Candidate CLI, `tidefs/tidefs@e08277f35` | `c14d650102bff6321bb321dfee8f64ce8770cb8141325fa059231c065484f717` |
| Matched timing log | `e7249c6c21b46717432466ed2a739ce96a237c839ba30fca7b969d9a553d593a` |

## Hold the span leaf

Use `--cross-leaf-map split --hold-volume-leaf --require-overlap` to hold
the second leaf of a clean read across two map branches. Use `flat` to
test two leaves under one map node. The `over-budget` probe crosses 1 EiB
and needs ten interior nodes. Omit `--require-overlap` on the six-slot
baseline and add it on the ten-slot standalone build. Each case checks
damage to the second leaf and exact reopen.

Use `--hold-volume-leaf --primary-blocks 8` for a 32 KiB data read, or
`--hold-volume-leaf --mapped-hole` for a 4 KiB hole in the existing leaf.
Use `--require-overlap` on the shared map and leaf build and omit it on
`tidefs/tidefs@d2c217338`. Add `--write-sibling` to append and `fsync` a
4 KiB block instead of reading. The sibling's append must survive reopen.
The map, allocation receipt, and allocation payload controls still allow
overlap. The fixture warms populated and
sparse paths before damaging the leaf. The populated read and the hole
within that leaf must refuse without changing the caller buffer. A hole
in a different, absent leaf must still return zeros. After restoration,
the same descriptor returns exact data or zeros and both volumes reopen
with exact allocations. These holds test progress, not speed.

For a clean standalone mirror read, run with `--pair-mirror
--write-sibling --hold-volume-leaf --interior-read 5`. Add
`--require-overlap` on the candidate and omit it on the baseline. Omit
`--interior-read 5` for the flat case. To shorten the peer's exact copy,
use `--hold-volume-map --interior-read 5 --short-mirror-map` in place of
the leaf hold. The sibling must be the only request to advance the
selector on either member; the primary must not reply early. Both
volumes must reopen with exact bytes. To hold the second leaf, replace
`--interior-read 5` with `--cross-leaf-map split`. Omit
`--require-overlap` on the single-leaf-only baseline. On the two-leaf
candidate, also test `flat` and `over-budget` (the 1 EiB split), and add
`--short-mirror-map` to the 64 GiB split to shorten the peer's second
leaf read.

A separate 64 MiB raw Pool test held the shared pin with a due checkpoint.
The checkpoint advanced neither the append frontier nor the usage
history while pinned. It reclaimed the history after release. The ublk
write check does not fill the member or establish sustained reclaim.

The 32 KiB trace stayed at seven reads and 68,415 member bytes. Three
rotated timing orders checked 4,096 warm direct reads per arm and size.
At 32 KiB the map-only control, shared map and leaf build, and OpenZFS
2.4.1 kernel reference measured 2,468, 2,533, and 11,022 median IOPS and
0.456, 0.455, and 0.085 ms median p95, respectively. Timing variation
exceeded the 5% allowance. This is a progress improvement, not a speedup
or parity result.

| Artifact | Revision or SHA-256 |
| --- | --- |
| Shared walk timing build, `tidefs/tidefs@ea7082386` | `cd1663bf903b0d95561d9754ad7d51e796d95d631ecd747e83b9a5043c986edc` |
| Integrated carrier build, `tidefs/tidefs@13f200d4b` | `a8a3c701b84cfc736c6513787dddad10b20dbc78cd950bcee8602fa764102b72` |
| Timing and paired holds | `149c32a4aee3fae96208132c04ee9a88d232badf3b7d99427c966bdb612aa710` |
| Integrated carrier log | `ee1992ce2f8e806fcdca0d5e45319c2167f3703f76abefc238bef4ce74a0ea28` |

To spend append credit with a read pinned, use `--hold-volume-leaf
--primary-blocks 8 --exhaust-while-pinned`. On Linux `7.0.0-44-generic`,
the test synced 222 successive 64 KiB overwrites on a 16 MiB member,
then got `ENOSPC` from the next direct write. The sibling still returned
its last acknowledged bytes. The paired raw selectors may advance for a
serial seal; the test also checks the selected descriptor to distinguish
that seal from inventory installation. After release, the idle worker
must install an inventory before the retry. Both volumes must reopen
with exact bytes after the retried write syncs.

This reproduced once on `tidefs/tidefs@13f200d4b` and three times on
`tidefs/tidefs@392e69ba2`. The latter also passed the ordinary roomy
member test: a sibling append synced before the held read was released.
These are capacity and progress checks, not throughput results.

| Artifact | SHA-256 |
| --- | --- |
| `tidefs/tidefs@392e69ba2` CLI | `8ae0d25b31808096d88f4d33fd78f627bdd6442528ff1a12bde02e1e619b4fbe` |
| Linux carrier log | `3bcecbd6aac213ed7d8ec1f5a06d5e4a3d4d3217ce60a4e67417c190bf55126d` |

To release the hold while write 223 is pending, add `--resume-at 222`.
The checkpoint-turn build must sync the original write without a caller
retry. The test verifies inventory installation and both volumes after
reopen. The integrated Linux build passed three times, with 133.5–135.4 ms
from pin release to successful sync. Keeping the pin through the drain
budget still produced `ENOSPC`. A focused adapter test confirmed that
new reads waited while an already accepted write could flush.

In the separate warm 32 KiB QD1 run, the control and candidate both read
seven member frames (68,415 bytes). Median p95 was 0.449 ms for the
control, 0.457 ms for the candidate, and 0.101 ms for the OpenZFS zvol.
Run-to-run spread exceeded 5%; this is not a speedup or parity result.

| Artifact | SHA-256 |
| --- | --- |
| Integrated CLI, `tidefs/tidefs@9dced56f8` | `367e07937fd108a50e2a1a39b0448d2f49e3d94d208a70b3ec98ac2c8bf63eab` |
| Integrated carrier log | `39d83c5dabff94631484864988b6cad19f824430835c1dc9d1cacc1a24cafeac` |
| Timing log, candidate `tidefs/tidefs@be7d8e380` | `03c696828d4e1c32052341c7ed93c7e1ead9255800aaa6be43a7de8040805dfc` |

## Wake an append-limit checkpoint before decoding a leaf

Run `instrument-leaf-wake.py SOURCE` in disposable source copies before
building the baseline and candidate. On each, use `--hold-volume-leaf
--exhaust-while-pinned --resume-at 222` with `--hold-edit-decode wait` on
the baseline and `--hold-edit-decode overlap` on the candidate. The fixture
waits for the sibling's reserved checkpoint, then releases the exact
member read while holding the primary at leaf decoding. On the candidate,
the original sibling write must sync and advance the inventory selector
before decoding resumes. The primary must not reply early, and both
volumes must reopen with the exact written bytes.

For the clean read variant, instrument with `instrument-leaf-wake.py
SOURCE read`. Add `--primary-blocks 8` and use `--hold-read-decode wait`
on the baseline or `--hold-read-decode overlap` on the candidate. Check
the exact read reply after releasing the decode gate and the unchanged
primary bytes after reopening.

To hold payload range assembly instead, instrument with
`instrument-leaf-wake.py SOURCE payload`. Run `--primary-blocks 8
--exhaust-while-pinned --resume-at 222` without `--hold-volume-leaf`.
Add `--hold-payload-assembly wait` on the baseline or
`--hold-payload-assembly overlap` on the candidate. The fixture holds
the exact seeded allocation read before holding assembly.

## Finish an observed hole while a checkpoint drains

Instrument both source copies with `instrument-leaf-wake.py SOURCE
terminal-hole`. Run with `--hold-volume-leaf --exhaust-while-pinned
--resume-at 222 --mapped-hole --terminal-hole wait` on the baseline and
use `--terminal-hole overlap` on the candidate. Hold the woken turn
after the leaf read releases its pin and before it retakes the owner.
Only the candidate returns zeros during the hold. Use `--terminal-hole
data-wait` without `--mapped-hole` to check a populated range on the
candidate. After release, the original writer must sync without a caller
retry and both volumes must reopen exactly.

Add `--terminal-cross-hole` to both hole runs to read the last block of
a mapped leaf and the first block of an absent leaf. Use a baseline that
already has the single-leaf optimization. Linux tracing must show one
8 KiB read rather than two requests that could finish separately.

To cover a reservation that starts between map completion and owner
reentry, instrument both builds with `terminal-reentry`. Run with
`--hold-volume-leaf --exhaust-while-pinned --resume-at 220 --mapped-hole`
and use `--terminal-hole reentry-wait` on the baseline or
`--terminal-hole reentry-overlap` on the candidate. A second read on the
third volume completes its map while admission is still open. Keep the
first read's pin held so the pressure write can reserve but not select.
The candidate must return exact zeros before the first pin is released.
Use `--terminal-hole reentry-data-wait` without `--mapped-hole` to check
that a populated read still waits. Verify all three volumes after reopen.

## Retry an unfenced transfer within a reserved checkpoint

With the `terminal-hole` instrumentation, run `--hold-volume-leaf
--exhaust-while-pinned --resume-at 222 --mapped-hole --terminal-hole overlap`.
Add `--reserved-history-fault refuse` for the baseline and
`--reserved-history-fault resume` for the candidate. After the reader
replies but before the reserved writer retakes the owner, arm one EIO
on a historical receipt header of the exact member. The original
candidate write must sync without a caller retry. Use `exhaust` on the
candidate to fail both attempts: the write must return EIO without
selecting an inventory, and reopen must show the exact predecessor.

## Retry the foreground retirement pass before staging a write

Instrument disposable sources with `instrument-leaf-wake.py SOURCE
foreground-transfer`. This disables only the periodic idle worker for
these runs so it cannot consume the fault. On a 16 MiB named singleton,
run `--foreground-history-fault refuse` on the baseline, and `resume`
and `exhaust` on the candidate. A single historical receipt-header EIO
must stop the baseline without selecting an inventory. It must let the
candidate replan, select and sync the original write without a caller
retry. The `exhaust` run injects the same error again and requires EIO
with the selector unchanged. Check the acknowledged bytes, adjacent
hole and unrelated volume after clean reopen.

## Give the reserved checkpoint priority over a clean FLUSH

Instrument with `instrument-leaf-wake.py SOURCE deadline`. Run with
`--hold-volume-leaf --primary-blocks 8 --exhaust-while-pinned --resume-at 220`.
The extra volume holds a clean export. After the writer reserves the turn,
send a clean FLUSH while the read pin is still held.

- On the pin-free-only baseline, use `--zeroout timeout --expired-turn
  wake-overlap`. Hold the clean FLUSH's actual member sync and release the
  read pin. The write still returns `ENOSPC` and all volumes reopen at the
  predecessor.
- On the candidate, use `--zeroout resume --expired-turn drain-resume`.
  The clean FLUSH must not enter the member barrier while the pin is held.
  Release the pin and check that the original zeroout syncs without another
  ioctl. Check all three volumes and the mapped zeroed tail after reopen.
- Use `--zeroout timeout --expired-turn drain-timeout` on the candidate to
  hold the pin past expiry. The FLUSH must then enter its real barrier,
  with the selector unchanged and the predecessor exact on reopen.

Use `--zeroout timeout --expired-turn settle-refuse` to hold the
checkpoint's own member sync past the admission deadline. The checkpoint
must settle, the original zeroout must return `ENOSPC`, and the waiting
clean FLUSH must resume. Reopen must show the exact predecessor. Use
`--zeroout resume --expired-turn settle-resume` on the baseline, which
applies the zeroout after the deadline.

For the earlier pin-free case, use `terminal-hole` instrumentation with
`--hold-volume-leaf --exhaust-while-pinned --resume-at 220 --mapped-hole
--terminal-hole overlap --late-clean-flush defer` on the candidate.
`--late-clean-flush admit` is the historical control before the pin-free
rule: it admits one clean FLUSH while pinned and another after pin release.

## Zero a mapped range at the append limit

To use `BLKZEROOUT` instead of the boundary write, run:

```sh
python3 validation/standalone-volume-read-progress/run.py "$CLI" "$ARTIFACTS" \
  --hold-volume-leaf --primary-blocks 8 --exhaust-while-pinned --resume-at 222 --zeroout resume
```

The original ioctl must wait for pin release without a caller retry. After
`fsync`, a fresh standalone owner must read the zeroed 64 KiB, the adjacent
hole, and the unchanged sibling data. With both disks closed, a shrink
through the zeroed range must refuse because those blocks are still mapped.

Use `--zeroout timeout` to keep the read pinned and require a wait before
the ioctl returns `ENOSPC`. Both volumes must reopen with their previous
acknowledged data. Use `--zeroout early-refusal` on the older build to
reproduce immediate refusal. These checks cover admission and clean reopen,
not physical power loss or performance parity.

For the historical baseline that admitted FLUSH during drain, instrument the
disposable source with `instrument-leaf-wake.py SOURCE read`. Run the
same timeout probe with `--resume-at 220 --expired-turn overlap`. The
third volume used for the clean FLUSH moves the append limit to 220.
Use `--expired-turn wait` on the baseline. Both runs must preserve the
selector during the hold and reopen all three volumes exactly.

On that historical baseline, to release the read pin while a clean FLUSH holds
the Pool lock, instrument with `instrument-leaf-wake.py SOURCE deadline`
and use `--expired-turn wake-overlap`. The original `BLKZEROOUT` must
return `ENOSPC` during the held sync and reopen the predecessor. With
`--expired-turn wake-wait`, the baseline waits for the sync, applies the
zeroing after expiry, and reopens the successor.

The default Nix install from `tidefs/tidefs@bc1e6f5b7156fe14cda2f4db7242a2d88149636d`
passed both zeroout cases and the ordinary write control on Linux
`7.0.0-44-generic`. The same package passed `--ordinary-ublk-map` in KVM:
a fresh guest recovered the zeroed bytes and mapping after a cut following
`fdatasync`. The pressure test uses clean export and reopen; the cut test
does not hold a read pin.

| Artifact | Digest |
| --- | --- |
| Installed `tidefsctl` (SHA-256) | `9d0484d6f734e55d175b334992280a9fd966a200e1dbf569a3666d2844424abe` |
| Installed NAR (SRI) | `sha256-FJGHX0qhmD5+6nqbwwkeugNdSs7VTa1ADZ9Lam2y3wA=` |
| Prior installed `tidefs/tidefs@f755ac7a9` early refusal log (SHA-256) | `2b07e415366f05dcffbdd2f533a3a6dead8c4f649f965ca0ce09e2575a5fac5c` |
| Pin release and exact reopen log (SHA-256) | `a83a76a9e96358b709b59f01e8edf1ab35d21017d1fc4b2f5e81f2daea6f4093` |
| Timeout and exact predecessor log (SHA-256) | `0df9815ffb7dcede67f9a2fe363247b77264434e2194dba9268ffcb29de8e253` |
| Zeroout guest cut log (SHA-256) | `38da7829c189581d912b4be5fe5395a01b5be048ca6da4edfc20cd550d473112` |

## Matched standalone range read

On Linux `7.0.0-44-generic`, a separate trace of the 32 KiB request read
one allocation receipt instead of two. Member calls fell from 8 to 7,
and requested bytes fell from 68,908 to 68,415. Both builds verified the
same 512 KiB working set and returned zeros for a sparse range. The trace
was not part of timing.

Three rotated timing orders each checked 4,096 warm direct reads at each
size and per arm. Both TideFS builds read the same packed volume. The
single-device OpenZFS 2.4.1 kernel reference used `ashift=12`, 4 KiB
volblocks, `checksum=on`, `compression=off`, and `sync=standard`. All arms
used equivalent loop backing. Medians were:

| Arm | 4 KiB IOPS / p95 | 32 KiB IOPS / p95 |
| --- | ---: | ---: |
| Control | 2,648 / 0.450 ms | 2,497 / 0.454 ms |
| Range handoff | 2,834 / 0.408 ms | 2,624 / 0.434 ms |
| OpenZFS zvol | 13,376 / 0.083 ms | 10,790 / 0.098 ms |

The 4 KiB read path did not change. At 32 KiB, the small timing difference
between builds does not establish a general speedup. The reference exceeded
the 5% noise allowance and remained far ahead. This check does not qualify
other hardware, Ceph, or higher queue depths.

| Artifact | Revision or SHA-256 |
| --- | --- |
| Control CLI, `tidefs/tidefs@1bf853c60` | `b825b590cfe6593b2bf08c0081a70ec69387491e45579e657f4dc70a7ba74928` |
| Integrated CLI, `tidefs/tidefs@fbd5c3b58` | `30c7ea64c590798f73a710ada33042aa72fe09c1c25d2e366f60050fe34d4a8e` |
| Integrated carrier and timing log | `661924c10329247bef0bc0c1aee2d1b055f7b667a2631b701f887a9d366a8dff` |

## Two ready FLUSHes share one Pool publication

```sh
python3 validation/standalone-volume-read-progress/run.py "$CLI" "$SCRATCH" --flush-pair success
python3 validation/standalone-volume-read-progress/run.py "$CLI" "$SCRATCH" --flush-pair fault
```

Stage one direct 4 KiB overwrite on each of two volumes. Hold a third
volume's clean FLUSH in a real member sync, then send both dirty FLUSHes
through their Linux devices. Neither may reply during the hold. After
release, look for one new canonical Pool root, not two. Reopen all three
volumes and check both edits and the unchanged guard.

On a singleton, the fault arm returns `EIO` before the first normal receipt selector write,
after the batch prepared its root. Both FLUSHes and both same-descriptor
retries must fail. Stop the fenced owner and reopen the two predecessors
and the unchanged guard. The presence of a prepared root in the raw image
does not show that recovery selected it. This is a carrier ordering and
recovery test, not a throughput or physical power-loss measurement.

Add `--pair-mirror` to run the same probe on a two-member raw mirror.
The healthy run must write one successor generation on each member. In
`--flush-pair fault`, the probe refuses the first normal selector write on
both members; all three volumes must reopen at their predecessor images.
In `--flush-pair fault-one`, it refuses only one member. Both callers and
retries must still get `EIO`, but recovery can finish a complete selection
from the other member. The two volumes must reopen as an exact pair,
never a mix of the predecessor and successor. The guard must stay exact.

### Hold a committed map read during a FLUSH pair

Run `--flush-pair success --hold-pair-map` on both revisions without source
instrumentation. Add `--require-overlap` for the candidate. A real member
sync first queues both FLUSHes. The fixture then holds the exact primary
volume-map read and requires a third export's clean FLUSH to finish before
the read is released. The paired requests must not reply or select a root
early. Check one successor generation and exact reopen of all three volumes.
Run `--flush-pair fault` to check selector failure and recovery of both
predecessors.

Use `--pair-map-level 1` or `--pair-map-level 2` for the two- and three-level
regressions. Both hold the bottom node. For the four-level comparison, add
`--pair-map-level 3 --pair-map-split branch` and require overlap only on the
candidate. With `--pair-map-split outer` and no `--require-overlap`, the
split exceeds the node budget and the third export must still wait. All
success cases require one successor generation and exact reopen. Run
`--flush-pair fault --pair-map-level 3 --pair-map-split branch` to check
selector failure with both paths staged.

For five levels, run `--pair-map-level 4` and require overlap only on the
candidate. Add `--pair-map-split branch` and omit `--require-overlap` for
the control: a second bottom path exceeds the same node budget. Run
`--flush-pair fault --pair-map-level 4` for the five-level selector fault.

### Hold packing for two populated FLUSHes

Build both revisions with the `flush-pack` instrumentation in disposable
source copies. Run `--flush-pair success --hold-pair-encoding`, adding
`--require-overlap` for the candidate. A third export's clean FLUSH must
finish while the pair is held at the payload hash. Add `--pair-mirror`
on both revisions to compare a complete raw mirror. Both requests must
share one successor generation per member, and all three volumes must
reopen exactly. With `--hold-pair-map --pair-mirror` instead of the packing
hold, omit `--require-overlap`: the third FLUSH must wait during the map
read. On an uninstrumented build, use `--flush-pair fault` to check refusal
and predecessor reopen. On a mirror also run `--flush-pair fault-one
--pair-mirror` to check recovery without a mixed result.

To check pairing in the presence of a serial-only request, run an
uninstrumented build with `--flush-pair success --wide-flush-map
--expect-generations 2`. The wide FLUSH queues between two eligible
FLUSHes while a clean member sync is held. Use `--expect-generations 3`
on the baseline. Add `--pair-mirror` to check both members. All four
volumes must reopen with the exact edits, neighboring data, and holes.

To check a full ready slot, build with `flush-pack-overflow` and run
`--flush-pair success --pair-mirror --overflow-during-sync`. The fixture
waits for the follower to occupy the slot, then issues a third dirty
FLUSH. Add `--require-overlap` for the candidate. Both builds must publish
two generations per member and reopen all four volumes exactly.

Add `--serial-credit` to queue a second serial FLUSH while the first is
at the packing hold. With `--require-overlap`, only the first serial FLUSH
may reach packing before the member sync is released. The baseline lets
both reach packing. Both runs must publish three generations per member
and reopen all five volumes exactly.

Add `--credit-miss-pack guarded` to keep the first permit occupied across
member-sync release. While the second serial FLUSH is held in packing, a
clean FLUSH must wait for the owner. Use `--credit-miss-pack detached` on
the baseline that limits only packing before the first owner acquisition.

Also add `--late-serial` to issue the second serial FLUSH after the pair
has published and released the owner. The first serial request still
holds the packing permit. The clean FLUSH must wait during the late
request's packing on the candidate and pass it on the baseline.

With `flush-pack-follower` instrumentation, run `--flush-pair success
--pair-mirror --pair-in-flight leader-first --early-follower overlap`.
The leader must publish and reply after the first member sync is released
but before the follower resumes packing. Two later FLUSHes still publish
serially while the follower holds the slot. Use `--pair-in-flight serial`
on the immediate baseline: the first pair waits for packing and publishes
once. Both runs must reopen all five volumes exactly. The older `paired`
control allows the two later FLUSHes to publish together instead.

With both `packed-pair-owner` and `flush-pack-follower` instrumentation,
run `--flush-pair success --pair-mirror --hold-pair-map --lone-ready paired`.
The probe holds the lone FLUSH's predecessor read, then holds a second
clean member sync so two later FLUSHes can arrive together. After the
second sync is released, those two must publish once while the lone
FLUSH is still held. Use `--lone-ready serial` on the baseline, which
requires two publications. Both builds must reopen all four volumes
byte-for-byte.

With `packed-pair-owner` instrumentation, run `--flush-pair success
--pair-mirror --hold-pair-map --packed-pair-owner relock --require-overlap`
for flat mirror maps. A third export must sync before the held map read
returns. On the baseline, use `keep` and omit `--require-overlap`. Both
builds must select one generation per member and reopen byte-for-byte.
Add `--short-mirror-map` on the candidate to shorten the exact peer copy
after the held read. The existing guarded reader must still let both
requests finish.

Add `--pair-map-level 4 --pair-map-split outer` to hold the second bottom
node of a five-level mirror map at the 64 GiB split. On the flat-only
baseline, use `--packed-pair-owner keep` without `--require-overlap`.
The newer build must let the third export sync during the hold. After
reopen, check both allocations and the adjacent hole. Repeat with
`--short-mirror-map` to check guarded fallback on the deeper map.

For the sparse 1 EiB split, use `--pair-mirror --pair-map-level 5
--pair-map-split top` with `--flush-pair success --expect-generations 2`
on the serial baseline. On the candidate, replace `--expect-generations 2`
with `--hold-pair-map --require-overlap`. Both members must select one
generation after the third export syncs during the hold. Repeat with
`--short-mirror-map`, then with `--flush-pair fault` and `fault-one`
without the hold. The fault arms fence both callers and must not reopen
a mix of updates.

Use `--flush-pair success --pair-mirror --cold-pair serial` on the cold
baseline. The fixture skips the warming write and holds the first receipt
reservation append. Use `--cold-pair success` on the candidate: neither
caller may reply or select during the hold, and both must publish in one
generation after release. With `--cold-pair fault`, fail that marker
append: both callers and their retries must get `EIO`, no successor may
be selected, and all volumes must reopen with the predecessor bytes.
Omit `--pair-mirror` for the same checks on a raw singleton.

Run `--flush-pair fault --pair-mirror --packed-pair-owner relock` without a
map hold to check that both requests are fenced and reopen the exact
predecessor. `--flush-pair fault-one --pair-mirror` allows recovery to finish
selecting the complete pair, never a mixture of the two states.

For a populated singleton, run `--flush-pair success --pair-map-level 4
--hold-pair-map --require-overlap --packed-pair-owner relock`. Both packs
must finish during the held member sync. The pair still releases the lock
for map reads, so a third export can sync before the held read returns.
Use `late-pack` instead of `relock` on the baseline, where packing waits
for the member sync to finish. Both success cases select one generation
and reopen the three volumes byte-for-byte.

To check the shared raw read slot, run `--flush-pair success --pair-map-level 4
--hold-pair-map --packed-pair-owner relock --disjoint-pair-read shared-pin`.
The fixture holds the pair's leader map and a third export's cold map,
then issues a clean FLUSH on a fourth export. Use `separate-pins` on the
baseline, where the fourth export waits for the cold map to return.
Both runs check that the pair selects only after release, that it selects
one generation, and that all four volumes reopen byte-for-byte.

To check leader reuse after a clean refusal, run `--flush-pair success
--hold-pair-map --require-overlap --pair-refused-reads 1`. Use `2` on the
baseline. The fixture damages the follower's map during the held leader
read. Only the leader may publish before the follower's map is restored;
the follower must get `EIO`, then flush its staged edit on the same
descriptor. Both edits and the guard volume must reopen exactly.

Add `--pair-refused-leader` to damage the leader instead and count the
healthy follower's reads. Use `1` for the build that returns the verified
pack with the follower's export, and `2` on the baseline. Only the
follower may publish before the damaged map is restored.

### Hold encoding for two first FLUSHes

Build both revisions with the `flush-semantic` instrumentation in disposable
source copies. Run `--flush-pair success --first-flush-pair --hold-pair-encoding`;
add `--require-overlap` for the candidate. A third export must complete a clean
FLUSH while the pair is still encoding and has not selected a root. The pair
must then publish one generation and all three volumes must reopen exactly.
With an uninstrumented build, run `--flush-pair fault --first-flush-pair` to
check that neither request succeeds and both empty predecessors reopen.

To hold a real member sync before the pair starts, replace
`--hold-pair-encoding` with `--encode-during-sync`. With `--require-overlap`,
the first encoder must reach its hold before the sync is released, but
neither request may reply or select a root. Repeat with `--flush-pair fault`
to verify that the same schedule preserves both empty predecessors.

To hold the follower rather than the leader, build with `flush-pack-follower`
and add `--first-follower-during-sync` to the `--encode-during-sync` run.
Both requests must reach the ready slot. Add `--require-overlap` for the
build that packs the follower early; omit it on the baseline. The same
check works with `--flush-pair fault`.

To check the lock after both requests finish packing, build with
`packed-pair-owner` and run `--flush-pair success --first-flush-pair
--packed-pair-owner keep`. Use `relock` on the baseline. Repeat with
`--flush-pair fault`: both requests must return `EIO`, and retries must
stay fenced. Both empty predecessors must reopen exactly.

For a populated mirror, build with `flush-pack` rather than `flush-semantic`
and run `--flush-pair success --pair-mirror --encode-during-sync`. Add
`--require-overlap` for the candidate. Repeat with `--flush-pair fault` to
check that both requests refuse and the populated predecessors reopen.

## First dirty FLUSH on a volume with no map

Run `validation/mounted-volume-preparation/instrument.py SOURCE flush-semantic`
in disposable copies of both sources before building. Run both with
`--unseeded-primary --flush-primary --write-sibling`; add `--require-overlap`
for the candidate. The fixture holds volume-root encoding, not the member
sync. The sibling sync must finish while the primary FLUSH is still held.
Both volumes must reopen byte-for-byte. Run `--unseeded-primary --cold-receipts fault`
with an uninstrumented build to check fencing and recovery of the empty map.

## First dirty FLUSH after reopen

```sh
python3 validation/standalone-volume-read-progress/run.py "$CLI" "$SCRATCH" --cold-receipts count
python3 validation/standalone-volume-read-progress/run.py "$CLI" "$SCRATCH" --cold-receipts fault
```

The fixture seeds and exports two volumes, reopens them, then syncs one
4 KiB overwrite. It counts member sync calls during that first dirty FLUSH
and checks exact bytes after another reopen. The fault case returns `EIO`
at the first reservation sync; the same descriptor must remain fenced, no
successor Pool root may be appended, and the next owner must read both prior
images. Add `--pair-mirror` to run the same check on two direct raw members.
On the mirror, `count` and `fault` observe the first member; `count-right`
and `fault-right` observe its peer. Run each member separately. The
[mirror reservation crash gate](../power-cut/README.md#recover-an-interrupted-receipt-reservation-on-an-ordinary-ublk-mirror)
also checks a cut during repair. The count fixture measures member sync
calls, not throughput or p95.

## Hold a committed leaf during a fresh overwrite

```sh
python3 validation/standalone-volume-read-progress/run.py "$CLI" "$SCRATCH" \
  --hold-volume-leaf --write-sibling --edit-primary write --require-overlap
python3 validation/standalone-volume-read-progress/run.py "$CLI" "$SCRATCH" \
  --hold-volume-leaf --write-sibling --edit-primary fault --require-overlap
```

The fixture holds the exact committed leaf read of a fresh 4 KiB overwrite.
The sibling must write and sync before the held request replies. For the
control, omit `--require-overlap` to require the sibling to wait. The fault
case damages one leaf byte, requires `EIO` on the overwrite, and checks that
restoring the leaf exposes the unchanged predecessor. The same descriptor
then retries and syncs. Both cases verify both volumes after clean reopen.

Add `--primary-blocks 128` to test a 512 KiB overwrite within one leaf,
or `--primary-blocks 256` for a 1 MiB overwrite crossing two leaves at the
default offset. The Linux block issue trace verifies one data request per
attempt. The 1 MiB probe also checks zero blocks throughout the request.

With `--primary-blocks 256` on the default map, use `--edit-primary zero`
or `--edit-primary discard` to check a single 1 MiB `BLKZEROOUT` or
`BLKDISCARD`. Use `zero-fault` or `discard-fault` to check refusal on
damage and retry on the same descriptor. After reopen, the resize checks
distinguish mapped zeroes from discarded blocks and untouched holes.

Add `--edit-map-level 5` to exercise a six-level primary map. Run the
baseline without `--require-overlap`, then require overlap for both the
write and fault cases on the candidate. Use `--edit-map-level 1` or `2`
for the two- or three-level regression.

With `--edit-map-level 5`, add `--edit-pair-boundary branch` to hold the
second leaf of an 8 KiB overwrite across 256 MiB. Its paths fit the
nine-object budget. The fault case checks both halves before retrying.
The same-depth `--edit-pair-boundary outer` case crosses 64 GiB and needs
ten objects. Omit `--require-overlap` on the six-slot baseline and add it
on the standalone seven-slot build. Run `--edit-primary fault` to check
damage refusal, the unchanged predecessor, and retry on the same descriptor.
Use `--edit-pair-boundary top` for an 8 KiB overwrite across 4 PiB in a
sparse volume. It uses nine interior nodes; the seven-slot baseline
waits, and the nine-slot standalone build must pass with `--require-overlap`.

Use `--edit-pair-boundary deepest` for the 1 EiB split. Omit
`--require-overlap` on the nine-slot baseline and add it on the ten-slot
build. Keep `--write-sibling` for both `--edit-primary write` and
`--edit-primary fault`. The fault run checks both halves of the unchanged
predecessor before retrying on the same descriptor.

For standalone mirrors, add `--pair-mirror` to the `write` case at the
`outer` split. The baseline waits; require overlap on the build that
verifies both copies off-lock. On that build, repeat with `--short-mirror-map`
to shorten the peer leaf read, and run the `deepest` split without the
short read. The sibling sync must complete before the primary replies.
After reopen, check both volumes and the holes next to the edited range.

The checkpoint witnesses distinguish a full inventory (with or without held
workspace) from a selected delta. Advancing to a delta does not satisfy a
checkpoint assertion. Unchanged-selector assertions still compare the
settled selection; cold reads still establish the data outcome.
