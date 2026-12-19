# Offline resize of an ordinary named volume through Linux ublk

Run this check as root on an authorized Linux QA host with no other ublk
attachments or ublk tests running. It needs `/dev/ublk-control`, free loop
storage for one 768 MiB disposable image, Bash, Python 3, and util-linux tools
including `blkdiscard`.
Set `CLI` to the installed `tidefsctl` and `SCRATCH` to an existing private
scratch directory outside the checkout:

```sh
unshare --mount --propagation private bash \
  validation/named-ublk-geometry/run.sh "$CLI" "$SCRATCH"
```

The test writes three marked 4 KiB sectors and flushes through the real
ublk device. With the device open, it requires the live owner's explicit
resize refusal and checks that kernel capacity, disk incarnation, and data
are unchanged. After clean detach, it verifies that shrink refuses a mapped
tail without changing any member bytes. It reattaches to verify the old
geometry and synced data, then discards the tail through the Linux block
device. After export, it shrinks, checks end of device on a new attachment,
then regrows and checks every byte in the new geometry, including the zeroed
discarded range. Each attachment must export cleanly. The runner prints the
case directory. Its log must end with `NAMED-UBLK-OFFLINE-GEOMETRY-PASS` and
`CASE-EXIT=0`.

This test does not qualify online resize, general discard behavior, crash
durability, clustered carriers, or performance.

## Discard and refill a nearly full raw singleton

On the same authorized Linux QA host, use a CLI built with `block-volume`
and run the two modes serially. The mounted mode also requires FUSE and
an existing `/run/tidefs` (the runner uses a private tmpfs there).

```sh
for carrier in standalone mounted; do
  unshare --mount --propagation private bash \
    validation/named-ublk-geometry/discard-refill.sh "$CLI" "$SCRATCH" "$carrier"
  unshare --mount --propagation private bash \
    validation/named-ublk-geometry/discard-refill.sh "$CLI" "$SCRATCH" "$carrier" --restart-after-discard
done
```

The test uses one disposable 256 MiB loop member per case. It keeps an
independently synced 256 KiB guard, fills with incompressible O_DIRECT
writes, then performs 256 KiB Linux discards with an `fsync` after each
and no pacing delay between requests. After ten seconds idle, every
accepted discard must read as zero and the same descriptor must refill
at least as far as the first fill. It kills the writer and compares the
entire volume, including the guard and untouched tail: standalone uses
Linux user recovery on the same disk incarnation; mounted opens a new
read-only Pool owner and block-device incarnation. Look for
`NAMED-UBLK-DISCARD-REFILL-PASS` and `CASE-EXIT=0` in each `result.log`.
The restart mode also kills the first owner after the final discard sync,
without an idle delay. It checks the zeros and refills through a recovered
writable owner, then performs the same second cut and cold readback.
To check near-full mounted discard and refill beside a durable file
reservation, run the grant case serially for both coherency profiles:

```sh
for profile in strict writeback; do
  unshare --mount --propagation private bash \
    validation/named-ublk-geometry/discard-refill.sh "$CLI" "$SCRATCH" mounted \
    --restart-after-discard --with-file-grant "--coherency=$profile"
done
```

This mode syncs a 4 MiB unwritten file before filling the volume. It requires
at least 232 MiB on the first fill, every discard FLUSH, and a refill to at
least the same offset after owner loss. It checks the reservation and its
zero bytes before refill, converts and syncs it before the second cut, then
compares the entire volume and file and checks that read-only import did not
change the member. If a discard FLUSH fails, the runner still checks the
last synced contents and exits nonzero.

Add `--with-retained-snapshot` to either grant case to keep an authenticated
volume snapshot with mapped data that the live fill overwrites. After the
second cut the runner scrubs the snapshot through the read-only live owner,
then verifies that this import did not write the member. The snapshot does
not change the first-fill, full-discard, or refill assertions.

### Repeat near-full discard after recovery

Run this acceptance test for both mounted profiles. It needs one 256 MiB
disposable loop member at a time:

```sh
for profile in strict writeback; do
  unshare --mount --propagation private bash \
    validation/named-ublk-geometry/discard-refill.sh "$CLI" "$SCRATCH" mounted \
    --restart-after-discard --with-file-grant --with-retained-snapshot \
    --three-rounds "--coherency=$profile"
done
```

Keep the same snapshot, guard, and file reservation on the same member
through three rounds. Each round discards every mapped range except the
guard, syncs those discards, kills the owner before idle, and refills to
at least the original first-fill offset through a new disk incarnation.
The final owner cut checks the full live volume and converted file exactly,
then verifies the retained snapshot and an unchanged read-only member.
A short round stops the workload without skipping the cold check.

On Linux 7.0.0-44 both profiles filled to 243,531,776 bytes and
refilled to 244,056,064 bytes in all three rounds. Each round released
all mapped ranges except the guard. The original source `1dffc6b710`
hit `ENOSPC` in round two after syncing only 1,835,008 bytes of discard.
The cold check passed even in that failed case. See the
[product backlog](../../docs/PRODUCT_BACKLOG.md#local-block-volume-and-shared-transaction-owner).

Pass `--mirror` with the same options to run the acceptance test on a
complete two-member raw mirror. The case uses two disposable 256 MiB
loop members and checks that read-only reopen leaves both unchanged.
At baseline `9a66587831`, both profiles filled to 243,269,632 bytes but
synced only 1,310,720 bytes of discard before FLUSH returned `ENOSPC`.
The final read-only verification and snapshot scrub still passed.

On VM104 with Linux 7.0.0-44, the fixed mirror filled to 243,269,632 bytes
and refilled to 243,531,776 bytes in all three rounds in Strict and
Writeback. The singleton control refilled to 244,056,064 bytes in every
round. An additional Strict run at each of three boundaries killed the
import process after one interim member, after both interim members, or
after the first member selected the final append window. All three kept
the snapshot and file grant, completed all rounds and passed exact cold
verification. These extra runs used process probes on the same CLI, not
physical power cuts.

| VM104 evidence | SHA-256 |
| --- | --- |
| CLI | `b25bb9c7cbcdacc2fd89a8188407dd83ed2c045eb43c4c4a2f9495fb23a9255c` |
| Mirror Strict | `68fe0dd106fbff0c820079630b28f02be9160be8023ea1b8b8164657d391a5a6` |
| Mirror Writeback | `296c7159fa7f536f9d9e42974d3e17b15a88796907b6bd2af3f21dbc8752d258` |
| Singleton Strict | `daee83019312db2c936eb160d17854fe89577d0868165cec2bebd55f7b48bbaa` |
| First interim member | `c7bff5771ed3e6fe9e066e9758b3b438ac92889201a865f34f098827153a483f` |
| Both interim members | `c730f3ef9ebfb8c1ed4a646dbb228b63b690099f0c215d1e1d50fb477de5a15f` |
| First final member | `eeee4f280e511769484b87575ae968b0cee7db0b32f7a74e4e9345bdd508b61f` |

The loop-member tests above cover process recovery, not mapped zeroout.

### Reproduce the complete 2+1 refusal

Use `--erasure` instead of `--mirror` in the three-round command above.
This creates three 128 MiB loop members and the same 256 MiB logical
volume. Require at least 240,910,336 bytes on the first fill, success for every
discard and FLUSH, and three refills to at least that initial
offset. The mirror keeps its original member sizes and acceptance floor.

On VM104 with Linux `7.0.0-44-generic`, the optimized runtime from
`45131c7ffc` filled to 240,910,336 in both profiles. After six 256 KiB
successful discards and FLUSHes, the next `BLKDISCARD` at 1,835,008
returned `ENOSPC` before a FLUSH. Both runs recovered the full live volume
(guard, cleared holes and uncleared data), the exact converted FUSE file,
and a successful retained-snapshot scrub. Read-only import changed none
of the three members. Both mirror controls refilled to 243,531,776 in
all three rounds. This is a failing 2+1 acceptance test with successful
process-loss recovery, not a capacity, parity, or power-loss result.

In a matched instrumented Strict control, the refused discard needed
34,076 charged bytes, with no pending peer claim. The Pool's 6,005,694
bytes of raw Data append credit left 29,630 after the 5,976,064-byte
file floor. Its aggregate available bytes (36,744,663) did not buy that
claim. The probe logged before returning the existing refusal; neither
stock nor probe admitted the request. The [Pool design](../../docs/design/pool-writeback-and-reuse.md#fund-named-discard-on-a-complete-raw-erasure-roster)
keeps this distinct from the logic deciding which data may be retired.

With exact hole-only leaf pricing, a copy of that same refusal admitted the
next 256 KiB discard and synced it under each profile. After `SIGKILL`, an
unmodified read-only owner recovered the whole volume, original unwritten
FUSE reservation and retained snapshot. Neither read-only reopen changed
any member, and the original captured images were never written. Fresh 2+1
runs still filled to 240,910,336, but discarded seven ranges rather than six
before `ENOSPC` at 2,097,152. Both recovered the converted FUSE file and the
full expected volume and passed retained-snapshot scrub. Neither completed
a refill round. Both mirror controls still reached 243,531,776 bytes on
all three refills and recovered exactly after process loss.

An offline interior-relocation trial used disposable copies of the original
refusal, before file conversion. After a `SIGKILL` following the first
member install, stock Strict and Writeback both recovered the same data and
still refused the discard. After all three installs, stock under both
profiles synced the discard at 1,835,008, changed the first 4 KiB of the
newly writable interior range on every member, and refused the next
256 KiB discard at 2,097,152. After killing the mounted owner, stock
read-only import recovered the full volume, retained snapshot and original
unwritten FUSE reservation. Read-only import did not write the test copies. The original captured
members remained unchanged. This establishes one physical
reuse on both profiles; it does not pass three-round refill or power-loss
qualification.

| VM104 evidence | SHA-256 |
| --- | --- |
| CLI, optimized stock | `9efa6b2e34c3b1517ddea95ba42a282433a749930d91da7a7a77d95c4045abbc` |
| Stock 2+1 Strict / Writeback | `faa9370dea83b57e40d30b6e489659ce254a585c6d3865c65ce4379f6c809b5b` / `803e88bd2cf9673b38174a8d8b4ecdd139287c421489b0eaebd5f782a614c401` |
| Stock mirror Strict / Writeback | `fd15c2b83e41a9a4ca5bb277f6cd044de683aabbb0d4206312f42243693cc249` / `83130de5a2538e41a32a9739e8004e829ea98a856b9b3a212290fa477ad88623` |
| Strict stock/probe pair with the `--erasure` runner | `aa7736ba2a7f0b8c1aabe4a4b877a738dae8886d29ab7397da270827418ccd67` |
| Read-only census at the Strict refusal before file conversion | `bdc8b7c9e2b447ce3f56628d5a4aa6b00dc2887e363712e7d32ba246aebb7b5d` |
| Exact copied cutoff, four-object deletion / stock | `a8f90a316dc2a2f38c1b7dbe87bca01b915f53456f6ba5268f7b50e0b981b6ff` / `77d23373161ef9cb6a361c36b456610a48628dae108d83ca1070d6d1880547c0` |
| Read-only full-cohort Store placement quote | `0a2b7ca9f9a394f5f2dc7c23b06241fba81a4152bf118b49223422520ac95118` |
| Read-only interior placement census | `2b672ff15e6df83c788b2530dd19c59660c5d604e599a51a50795eb70956b9ae` |
| Interior-relocation trial CLI (offline installer only) | `537e8586e3e27c274ce6b8a8dd163963efa2e672079925ccbfd62252f316116a` |
| Mixed and complete interior install, Strict and Writeback | `14c39ab56a78f3353f15556d1a1e62cb0fd8334498de5e4dbf4d255a43e1438a` |
| CLI, optimized hole-only leaf pricing | `81518ec057fc18b27763f77089eb53d60a4bdbb05756a105aa5d78fc7422f54d` |
| Exact copied cutoff, hole-only pricing and stock cold read | `e43e34b08e3cd9820d06a2067993dd5c794002ceb3d1bdddfd213a97905ebd16` |
| Fresh 2+1 hole-only pricing Strict / Writeback | `e9691af5c5585ac622fbda4a7baab936618b3be0c3f65d7567cb7a65d5fc8c47` / `74301dd8491ef06cbacd75ffb2d61681f00d3a79bc56fb62f03f4df1aa636940` |
| Fresh mirror hole-only pricing Strict / Writeback | `e9160ca982c58f6995c66917f104bfd1224c0b2e7dfbf31a8d550001e99d6e43` / `bd617219aaac7e9c740ad9bf13899251850d170fa78f478a4a4f5178f094e11d` |

On copies of the next cutoff, the shipped hole-only price still refused the
eighth discard. A private offline placement trial with copy-on-write
inventory leaves then let both profiles sync twelve additional 256 KiB
discards. A separate process cut between the first and second selector on
one member recovered the exact previous image, and writable reopen repaired
the mate before the next funded discard. The matched narrow-window trial
refused the first 256 KiB refill. A later selection with enough Data credit
accepted it. A further trial used a former shard sector on each member for
checkpoint metadata after exact retirement. In both profiles the actual
ublk refill synced and recovered the full 256 MiB image, the original 4 MiB
unwritten FUSE reservation and the retained snapshot. Read-only reopens did
not change the member bytes. These trials used `SIGKILL`, not power loss, and
do not pass the unchanged three-round gate or qualify the private format.

| VM104 trial, both profiles | Log SHA-256 |
| --- | --- |
| Exact next cutoff, shipped hole-only price | `d79a0a3d14f874f4fd9080fd12ddfc270042050cfcd11e770984f98e4108b837` |
| Twelve discards after paged selection | `129e128e5edf0e7c7426e957ec0ab62f170a1db5a1f3047fdf9c002fabca2382` |
| Intra-member split selector and repaired retry | `c16c50e1c0b4e57f562e2c41fb8d8350e7ea7ce5f64fdd59a85e9f3476c45275` |
| Refill refused with discard-only credit | `98d69e2e4b3d7ab7d38ea5162c475cf59b7624d2f892e2d0e6172b1ea773fcd6` |
| Refill after two verified selections | `8a24f36a45810d8bbe5d0b3d7334623097bb7b5b99b1ba2d9ab9ec5d61f22d1e` |
| Retired payload range reused for metadata; synced refill | `479ef6ca1b412a6b1506e0c00a08426a6522c4db560b26b0400eff199aaf5aa1` |

### Retire a selected 2+1 volume release

Run `erasure-release.sh INSTALLED_TIDEFSCTL PRIVATE_SCRATCH` as root in a
private mount namespace on the guest. The scratch directory needs room for
three 32 MiB loop members. The test runs Strict and Writeback and checks the
raw Retire frames as well as the operator response. The older writer reported
all 36 objects handed off but appended no Retire frames on any member.
The candidate appended 111 on each member: two for every object and one for
its handoff, including the final release plan. An attached surviving volume
accepted and synced a new write. After `SIGKILL`, a cold read-only owner
recovered the whole surviving volume, the original 4 MiB unwritten file grant
and a scrub-verified retained snapshot without changing any member bytes.
This test does not qualify power loss or the near-full discard/refill gate.

### Cut the guest after acknowledged discard and refill

A separate VM104 run used the same CLI on two 256 MiB virtio-blk members
with QEMU/KVM `cache=none` and Linux `7.0.0-44-generic`. In each profile the
host killed QEMU after every discard in the first round had been synced,
with the ublk descriptor still open. A fresh read-only guest verified every
hole, the guard, the original 4 MiB unwritten FUSE reservation and the
retained snapshot. A writable guest resumed on the same pair and refilled
to 243,531,776 bytes in all three rounds. After the third refill and the
file's `fsync`, the host killed QEMU again. Another fresh read-only guest
read the whole volume and converted file exactly and scrubbed the retained
snapshot. Hashes of both members were unchanged by both read-only boots.

| VM104 whole-guest log | SHA-256 |
| --- | --- |
| Strict | `6fadcc8e643c35b56f7a96f4ed5fb38f4718e9131bef656a20fe5431245bec1d` |
| Writeback | `82c52010693a8056d1be78ea03b5e7fa55ce60269a8ac7698301a206d5a90a09` |

These cuts lose all guest kernel state after acknowledged I/O. They do
not cut power to the host or drives or qualify performance.

### Cut the guest between member selections

Repeat the same workload with an additional cut during the first writable
reopen. The fault injector pauses before the peer's first interim selector
write, after the first member has synced and read back both selectors. The
host kills QEMU, then reads both selector copies on each stopped member:
the first member names the interim inventory; the peer still has both
predecessor selectors, despite having staged its successor descriptor.
No shutdown or export occurs at the cut. The injector is absent from both
read-only boots and the writable recovery boot.

In both Strict and Writeback, the first cold boot verified the guard,
all discarded ranges, the unwritten file reservation and the retained
snapshot without changing either member. Writable recovery completed three
243,531,776-byte refills. After the final cut, a new read-only guest read
back the converted file and full volume exactly, verified the retained
snapshot, and left both members unchanged.

| VM104 split-selection log | Selected generations at cut, first / peer | SHA-256 |
| --- | --- | --- |
| Strict | 43 / 42 | `2908400855d286c410fddd0f50d8d4b39ac3c5c8aa6734f652e80443eac12a3e` |
| Writeback | 40 / 39 | `4c1d0a647134d54def0843ace9e762d31b28687ccc7d5a9a473e4af216bc1da6` |

This verifies one inter-member boundary, not all selector-write or
drive-failure combinations.

## Repeat live resize with retained data

Run serially as root on an authorized Linux QA host, with FUSE, ublk, a
64 MiB disposable loop member, an existing `/run/tidefs`, and Python 3.11
or later. Use an installed CLI with block-volume support:

```sh
for profile in strict writeback; do
  unshare --mount --propagation private python3 -I -u \
    validation/named-ublk-geometry/resize-repeat.py "$CLI" "$SCRATCH" \
    "$profile" --retained
done
```

The runner syncs 40 MiB over ublk and alternately grows and shrinks the
volume across the 256 MiB map boundary 12,000 times through the live
owner. A same-size resize must refuse. At the history threshold, every
resize still advances the resize generation exactly once. Add `--mirror`
to use two separate 64 MiB loop members. The runner checks byte-identical
members for the fresh refusal; on a mirror at the history threshold it
checks the error and resize generation because independent idle maintenance
can change the member hashes.

The runner kills the owner, then uses a fresh read-only FUSE owner and new
ublk device to check the last acknowledged size and whole volume, including
sparse zeroes. `--retained` adds a synced FUSE file and volume snapshot;
the fresh owner reads the file and scrubs the snapshot. Read-only import
must leave each member unchanged. Look for `RESIZE-REPEAT-PASS`.
An early resize failure still runs the cold checks, then exits nonzero.
This does not test physical power loss or qualify performance.

## Recover exported resize history

Run serially as root on an authorized Linux QA host with FUSE, ublk, a
64 MiB disposable loop member, an existing `/run/tidefs`, and Python 3.11
or later. Supply the candidate CLI first and the earlier control CLI second:

```sh
for profile in strict writeback; do
  unshare --mount --propagation private python3 -I -u \
    validation/named-ublk-geometry/offline-resize-repeat.py \
    "$CANDIDATE" "$CONTROL" "$SCRATCH" "$profile" --rounds 1025
done
```

The control owner syncs a 40 MiB ublk image, a FUSE guard file and a retained
volume snapshot, then performs 9,000 mounted resizes and cleanly exports the
Pool. The candidate must refuse a same-size offline resize without changing
the member. It then performs 1,025 alternating offline resizes through
`--devices`. A fresh read-only FUSE owner and new ublk device verify the last
acknowledged size, the whole volume, the FUSE file and a passing snapshot
scrub. Read-only reopen must not change the member. Look for
`OFFLINE-RESIZE-PASS`. An early resize failure still runs the cold checks and
then exits nonzero. This tests offline resize and cold reopen on a complete
raw singleton, not a physical power cut, mirrors or performance.

### Recover an exhausted exported raw mirror

Use two disposable 64 MiB Linux loop members and the same environment.
Here `CONTROL` must predate the [live resize retirement fix](#repeat-live-resize-with-retained-data)
and reproduce history exhaustion. The exported resize uses `CANDIDATE`:

```sh
for profile in strict writeback; do
  unshare --mount --propagation private python3 -I -u \
    validation/named-ublk-geometry/resize-repeat.py "$CONTROL" "$SCRATCH" \
    "$profile" --mirror --retained --exported-cli "$CANDIDATE"
done
```

The control writes the retained data, repeats live resize until `ENOSPC`,
and cleanly exports the Pool. The offline CLI must refuse a same-size
resize and a request that supplies only one member; neither refusal may
change either member. A valid `--devices` resize must then advance the
resize generation once. A fresh read-only owner verifies the selected
size, whole ublk image, FUSE file, and retained snapshot without changing
either member. Look for `EXPORTED-MIRROR-RESIZE-PASS`. Failure of the valid
request still runs the cold checks at the last acknowledged size. This
is not a degraded write, a physical power cut, or a performance test.

## Repeat mounted volume snapshot turnover

Use the same loop, FUSE, ublk, and private mount namespace as above. Pass
one CLI for both arguments so that it owns the whole live run. Run once
with the control and once with the candidate:

```sh
for profile in strict writeback; do
  unshare --mount --propagation private python3 -I -u \
    validation/named-ublk-geometry/offline-resize-repeat.py \
    "$CLI" "$CLI" "$SCRATCH" "$profile" --mounted-snapshots --rounds 2048
done
```

Keep one volume snapshot and reuse one temporary snapshot name for 2,048
create/destroy cycles. Duplicate creates of the retained name must be
refused. After clean export, a fresh read-only owner verifies the exact
ublk volume, the synced FUSE file, and an inventory containing only the
retained volume snapshot, which must pass scrub. Read-only import and
export must not change the member. Look for `MOUNTED-SNAPSHOT-PASS`.
Add `--mirror` to use two disposable 64 MiB Linux loop members. In
this mode the runner checks that neither member changes during read-only
import and export. If turnover stops early, the runner still checks cold
state: after a refused destroy the temporary snapshot must still be listed.
This covers mounted turnover and cold reopen, not physical power loss or
an OpenZFS comparison.

## Repeat mounted volume rollback on a mirror

Use two disposable 16 MiB Linux loop members, mounted FUSE, real ublk,
and the private mount namespace from the other tests. Run each profile on
both the unfixed and fixed CLI. The first CLI argument owns the entire run;
pass the same CLI for both arguments.

```sh
for profile in strict writeback; do
  unshare --mount --propagation private python3 -I -B -u \
    validation/named-ublk-geometry/offline-resize-repeat.py \
    "$CLI" "$CLI" "$SCRATCH" "$profile" --mounted-rollback --rounds 8192
done
```

The two snapshots differ by one synced 4 KiB block. The test refuses a
rollback while the volume is exported, then alternates the live volume
between snapshots. Before the fix, both profiles refused restore 4,116
with `ENOSPC` on VM104. After export, a fresh read-only owner must return
the entire last selected ublk image, the synced FUSE guard, and both
original snapshot identities. Both snapshots must scrub clean and neither
member may change. Require `MOUNTED-ROLLBACK-PASS` after all 8,192 restores.
This tests cold reopen after clean export, not power loss or throughput.

## Repeat mounted volume clone creation and deletion

Use the same isolated FUSE and ublk setup with two disposable 16 MiB loop
members. Run each profile on the control and candidate, passing the same
CLI twice so it owns the whole run:

```sh
for profile in strict writeback; do
  unshare --mount --propagation private python3 -I -B -u \
    validation/named-ublk-geometry/offline-resize-repeat.py \
    "$CLI" "$CLI" "$SCRATCH" "$profile" --mounted-clones --rounds 8192
done
```

The runner reuses one clone name and keeps its source snapshot. It checks
initial clone bytes through ublk, writes and syncs a change to the first
clone, and checks that this leaves its source unchanged. Duplicate
creation and deletion during an active export must be refused. A fresh
read-only owner checks the last selected catalog, exact source and any
surviving clone image, the synced FUSE guard, and the original snapshot
identity and scrub. Neither member may change during read-only reopen.
The unfixed CLI refused cycle 926 on VM104 (Strict during deletion,
Writeback during creation). For the fixed CLI, require `MOUNTED-CLONE-PASS`
after the full run. This does not test physical power loss or throughput.

## Repeat mounted volume rename on a mirror

Use the isolated FUSE and ublk setup with two disposable 16 MiB loop
members. Pass the same CLI in both positions so it owns the whole run:

```sh
for profile in strict writeback; do
  unshare --mount --propagation private python3 -I -B -u \
    validation/named-ublk-geometry/offline-resize-repeat.py \
    "$CLI" "$CLI" "$SCRATCH" "$profile" --mounted-rename --mirror --rounds 8192
done
```

The fixture alternates top-level and nested names while retaining the
same snapshot. Renaming an active export or moving to a missing parent
must fail. After a successful run or the first refused rename, a new
read-only owner verifies the last selected name, all volume bytes, the
synced FUSE file, and the original snapshot identity and scrub. Neither
member may change during read-only reopen. Omit `--mirror` to run the
same check on a raw singleton.

## Repeat mounted volume creation and removal on a mirror

Use two disposable 16 MiB loop members and pass the same CLI in both
positions so it owns the whole run:

```sh
for profile in strict writeback; do
  unshare --mount --propagation private python3 -I -B -u \
    validation/named-ublk-geometry/offline-resize-repeat.py \
    "$CLI" "$CLI" "$SCRATCH" "$profile" --mounted-volumes --mirror --rounds 8192
done
```

The fixture recreates one ordinary volume name. It syncs a write to the
first temporary volume and confirms that deletion is refused while the
export is busy. A fresh read-only owner checks the catalog, the full
sibling volume, its retained snapshot identity and scrub, and the synced
FUSE file. Neither member may change during read-only reopen. Require
`MOUNTED-VOLUME-PASS` after all 8,192 cycles. This is a clean cold reopen
check, not a physical power-loss or throughput test.

## Recover exported volume snapshot turnover

Run with a mounted control without the named snapshot history fix and the
candidate for the exported commands and cold read-only check. The control
must first exhaust the singleton's append history and refuse creation of
`vol@rotate` with `ENOSPC`. The runner then cleanly exports the Pool, rejects
an offline duplicate of `vol@retained` without modifying the member, and
reuses `vol@rotate` through the public CLI with explicit member devices.

```sh
for profile in strict writeback; do
  unshare --mount --propagation private python3 -I -u \
    validation/named-ublk-geometry/offline-resize-repeat.py \
    "$CANDIDATE" "$CONTROL" "$SCRATCH" "$profile" \
    --exported-snapshots --precondition 2304 --rounds 384
done
```

Look for `EXPORTED-SNAPSHOT-PASS`. The fresh read-only attachment reads
all 256 MiB of the volume, checks the synced FUSE file, and lists and
scrubs the only retained volume snapshot. The member must be byte-identical
across read-only import and export. This does not test mirrored pools,
interrupted device writes, or performance.

## Destroy an exported volume snapshot after history exhaustion

Use the same mounted control as above. The runner creates a second snapshot
with its own 4 KiB overwrite, restores the live block, and exhausts history
before clean export. Give the candidate the explicit member path to destroy
only that second snapshot. An unknown snapshot name must fail without
changing the member.

```sh
for profile in strict writeback; do
  unshare --mount --propagation private python3 -I -u \
    validation/named-ublk-geometry/offline-resize-repeat.py \
    "$CANDIDATE" "$CONTROL" "$SCRATCH" "$profile" \
    --exported-snapshot-destroy --precondition 2304
done
```

Require `EXPORTED-DESTROY-SNAPSHOT-PASS`. The command must report logical
deletion and nonzero reclaim candidates. The fresh read-only owner verifies
all 256 MiB of the live volume, the FUSE file, and the surviving snapshot's
inventory and scrub. The member must stay unchanged through read-only
reopen. The runner checks the predecessor after a refused deletion, then
fails. Logical deletion is not secure erasure or a promise of immediate
physical reuse. This test is specific to one raw member.

## Create a named volume on an exhausted exported singleton

The mounted control exhausts the same 64 MiB member and cleanly exports it.
The candidate rejects bad geometry, existing names, and missing or non-filesystem
parents without writing the member. It then uses `volume create --devices`
to publish a 3 MiB + 4 KiB sparse volume alongside the existing volume and
snapshot.

```sh
for profile in strict writeback; do
  unshare --mount --propagation private python3 -I -u \
    validation/named-ublk-geometry/offline-resize-repeat.py \
    "$CANDIDATE" "$CONTROL" "$SCRATCH" "$profile" \
    --exported-volume-create --precondition 2304
done
```

Require `EXPORTED-VOLUME-CREATE-PASS`. The fresh read-only owner checks the
exact size and every zero byte of the new ublk device, reads all 256 MiB of
its sibling, checks the FUSE guard, and scrubs the retained snapshot. Before
and after read-only reopen the member must be byte-identical. This tests
creation on one exported raw member, not subsequent writes at the limit,
mirrors, or physical power loss.

## Create a named filesystem on an exhausted exported singleton

On the QA guest, as root, use a fresh scratch directory and run each
command in a private mount namespace. Use the same mounted control as for
[volume creation](#create-a-named-volume-on-an-exhausted-exported-singleton),
and an offline control built before the filesystem change. Keep the
source loop detached. The verifier makes disposable copies and checks
that the source stays unchanged.

```sh
cc -O2 -Wall -Wextra -o "$SCRATCH/cut-at-symbol" \
  validation/offline-rollback-cut/cut-at-symbol.c
for profile in strict writeback; do
  mkdir "$SCRATCH/$profile" "$SCRATCH/$profile-verify"
  output=$(unshare --mount --propagation private python3 -I -u \
    validation/named-ublk-geometry/offline-resize-repeat.py \
    "$CANDIDATE" "$MOUNTED_CONTROL" "$SCRATCH/$profile" "$profile" \
    --prepare-exported-history --precondition 2304)
  printf '%s\n' "$output"
  MEMBER=$(printf '%s\n' "$output" | sed -n 's/^EXPORTED-HISTORY-READY //p')
  test -n "$MEMBER" && test -f "$MEMBER" || exit 1
  unshare --mount --propagation private python3 -I -B -u \
    validation/named-ublk-geometry/exported-filesystem-create.py \
    "$CANDIDATE" "$OFFLINE_CONTROL" "$SCRATCH/cut-at-symbol" \
    "$MEMBER" "$SCRATCH/$profile-verify" --profile "$profile"
done
```

Require `EXPORTED-FILESYSTEM-CREATE-PASS`. The offline control refuses
with `ENOSPC`. The candidate refuses a wrong key, duplicate name, missing
parent and non-filesystem parent without changing the member. It then
creates an empty named filesystem. Mount it through FUSE, sync a file
and its directory, and reopen read-only to check the file. The same
owner verifies the original FUSE guard, all 256 MiB of the sibling
ublk volume, and all 640 retained snapshot payloads. Read-only import
and export leave the member unchanged.

For the process-cut cases, omit `--profile` and pass the pinned member
with SHA-256 `449172d6ca9d7de41ae5002d1c862c1fcb77e4b60f92388e20656b4bb10fd5be`.
The x86-64 tracer needs the named symbols in the candidate. A cut after
retirement but before publication leaves the name absent; use ordinary
writable import and export to recover active labels before retrying. A
cut after publication but before export leaves the filesystem mountable
and a duplicate create does not write the member. These are process cuts,
not power cuts or performance results.

## Create a volume clone on an exhausted exported singleton

Follow the [named filesystem setup](#create-a-named-filesystem-on-an-exhausted-exported-singleton)
to produce an exhausted member for each profile. Run
`exported-clone-create.py` in place of `exported-filesystem-create.py`,
with the same arguments and a CLI from before the clone fix for the
offline control. Require `EXPORTED-CLONE-CREATE-PASS`.

The control refuses with `ENOSPC`. The candidate refuses a missing
snapshot and a duplicate clone without writing the member. Read all
256 MiB of the clone and source through real ublk devices. Overwrite and
sync the first clone page, then check on a fresh read-only import that
only the clone changed. The original FUSE guard and all 640 retained
snapshot payloads must still verify. Read-only import and export must
leave the member unchanged.

With the pinned member and no `--profile`, the verifier also checks
process cuts on either side of selection, then follows standard writable
import and export before retrying. It changes one byte on a disposable
copy to prove that a damaged snapshot still refuses without selecting a
clone or writing member bytes. The member used as input stays detached
and unchanged. This test does not qualify whole-device power loss,
mirrors at exhaustion, or throughput.

## Rename a volume on an exhausted exported singleton

Follow the [named filesystem setup](#create-a-named-filesystem-on-an-exhausted-exported-singleton)
to produce an exhausted member for each profile. Run
`exported-volume-rename.py` with the same arguments and a CLI from before
the rename fix for the offline control. Require `EXPORTED-VOLUME-RENAME-PASS`.
The control must return `ENOSPC` without changing the catalog or member.

The candidate refuses a missing source, occupied destination, missing
parent, and non-filesystem parent without changing the member. It then
renames the volume. A fresh read-only import checks the original guard
file through FUSE, all 256 MiB through ublk, and the unchanged volume and
snapshot IDs under the new paths. All 640 snapshot payloads must scrub.
Import and export in read-only mode must not write the member.

Omit `--profile` and pass the pinned member to exercise two process cuts.
Before publication, the original name and snapshot must remain visible.
After publication, only the new paths may be visible. At both cuts,
writable recovery must agree with read-only recovery, and retry must
respect the established result. The pinned run also creates a clone
from the renamed snapshot and reads the whole clone through ublk.
These are process cuts, not tests of power loss or throughput.

## Destroy a volume on an exhausted exported singleton

On the QA guest, as root, use the [named filesystem setup](#create-a-named-filesystem-on-an-exhausted-exported-singleton)
with `--prepare-exported-volume-destroy` instead of
`--prepare-exported-history`. This also seeds an independent 8 MiB leaf
volume with one synced, nonzero 4 KiB block. Keep each exported source
detached. With a symbol-bearing candidate and a CLI from before the fix,
run the verifier for each source and profile in a fresh scratch directory:

```sh
unshare --mount --propagation private python3 -I -B -u \
  validation/named-ublk-geometry/exported-volume-destroy.py \
  "$CANDIDATE" "$OFFLINE_CONTROL" "$SCRATCH/cut-at-symbol" \
  "$MEMBER" "$VERIFY_SCRATCH" --profile "$profile" --cuts
```

Require `EXPORTED-VOLUME-DESTROY-PASS`. The control must return `ENOSPC`
without writing. The candidate must refuse a missing volume and a volume
with a snapshot, even with `--force`, without writing. After a successful
destroy, the deletion removes only the leaf and the reclaim handoff
finishes. A cut after retirement but before selection keeps the entire
leaf readable through ublk. A cut after selection but before handoff
leaves one reclaim plan with four objects on read-only import. Writable
import drains that plan. Both cuts check the unrelated 256 MiB volume
through ublk, the retained snapshot's 640 payloads, and the FUSE guard
file. Read-only import and export must not write the member. These are
process cuts on a loop member, not power-loss or throughput tests.

## Set a volume read-only on an exhausted exported singleton

Follow the [named filesystem setup](#create-a-named-filesystem-on-an-exhausted-exported-singleton)
to produce an exhausted member for each profile. Keep the sources detached.
With a symbol-bearing candidate and a CLI from before the property fix, run
this verifier in a fresh scratch directory for each source and profile:

```sh
unshare --mount --propagation private python3 -I -B -u \
  validation/named-ublk-geometry/exported-volume-property.py \
  "$CANDIDATE" "$OFFLINE_CONTROL" "$SCRATCH/cut-at-symbol" \
  "$MEMBER" "$VERIFY_SCRATCH" --profile "$profile" --cuts
```

Require `EXPORTED-VOLUME-PROPERTY-PASS`. The control returns `ENOSPC`
without writing. The candidate selects `access.readonly=on`, and after
writable Pool import the kernel exposes a read-only ublk device and refuses
a write. No-op edits, a missing target, a forbidden placement edit, and
read-only Pool imports leave the member unchanged. A process cut before
property selection preserves the previous policy; a cut after selection
preserves the new one. Both cases verify the entire block volume, the FUSE
guard, and the retained snapshot. This does not test physical power loss.

## Delete a volume clone on an exhausted exported singleton

Follow the [named filesystem setup](#create-a-named-filesystem-on-an-exhausted-exported-singleton)
for each profile, replacing `--prepare-exported-history` with
`--prepare-exported-clone-delete` and passing the mounted control as both
CLI arguments to the generator. The control must predate mounted snapshot
history retirement. The generator creates a 256 MiB clone, writes and syncs
a private 4 KiB block through ublk, then fills the history with snapshot
turnover. Keep the prepared member detached. Run the existing deletion
verifier with the new candidate and an offline control from before the fix:

```sh
unshare --mount --propagation private python3 -I -B -u \
  validation/named-ublk-geometry/exported-volume-destroy.py \
  "$CANDIDATE" "$OFFLINE_CONTROL" "$SCRATCH/cut-at-symbol" \
  "$MEMBER" "$VERIFY_SCRATCH" --profile "$profile" --clone --cuts
```

Require `EXPORTED-CLONE-DELETE-PASS`. The offline control returns `ENOSPC`
without writing. A cut after retirement but before selection keeps the
entire clone, including its private block, readable through ublk. A cut
after selection but before handoff leaves the clone absent and records
one plan with four objects on read-only import. Writable import drains
that plan. On both sides of selection, check the source volume through
ublk, scrub the retained source snapshot, and read the FUSE guard. These
process cuts on a loop member don't test physical power loss or throughput.
