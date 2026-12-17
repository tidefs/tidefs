# Repeated copies on a full mounted Pool

On an authorized Linux QA guest, provide an installed `tidefsctl` and a private
scratch directory outside the checkout with room for two 288 MiB source trees
and one 256 MiB disposable member. Run in a private mount namespace with
`/dev/fuse`, GNU `cp`, Python 3, `setfacl`, `findmnt` and `fusermount3` available:

```sh
for profile in strict writeback; do
  unshare --mount --propagation private python3 -I \
    validation/fuse-full-copy-reuse/run.py "$CLI" "$SCRATCH" "$profile" || exit
done
```

Every `cp -rf` pass must hit real `ENOSPC`. There is no remount, explicit
sync, or maintenance request between passes. The two sources contain different bytes. Each replacement pass must
reproduce at least each first-pass file length,
including any partially copied prefix, while preserving file metadata, the
inherited ACLs, and an unrelated guard. The runner checks the new bytes, syncs
the files and directories, kills only the owner it started, and verifies the
same image on a fresh writable mount. It then changes and syncs one existing
same-size xattr on the guard. After export and a read-only reopen, the new xattr
must persist and all other checked data and metadata must remain exact. The
runner removes its disposable image and source files and retains the logs.

The success marker is `FUSE-FULL-COPY-REUSE-RECOVERY-PASS`. This is a companion
for the copy workload in pinned `generic/077`, not a pass of that upstream row.
The default checks a singleton raw file-backed member through FUSE. Add
`--loop-member --passes 6` to run six alternating fills on a disposable Linux
loop device instead. That option also requires permission to configure loop
devices, plus `losetup` and `udevadm`. Neither run checks whole-guest power
loss or performance.

## Pinned `generic/077` with a mixed file tree

Use `pinned/run.sh` to exercise the upstream two-copy script on a 256 MiB
TideFS loop member. The upstream script and expected output are unchanged.
The wrapper uses the TideFS FUSE carrier, supplies a deterministic tree in
place of `/lib/modules`, and switches to different bytes with the same names,
sizes, and modes for the second copy. This companion is not a result for an
unmodified host source tree or the six-pass test above.

Use a disposable x86-64 Linux guest with root, `/dev/fuse`, the `/run/tidefs`
directory, GNU `cp` and `timeout`, Python 3.11+, `strace`, the `acl` tools,
`fusermount3`, ext4 and loop utilities. Keep at least 2 GiB free in an existing
root-owned `0700` scratch directory. Supply an optimized `tidefsctl` and a
built xfstests `v2023.05.14` checkout at
`33144e0693b5d70c81e5cf142d02e5e6dd7bd5ce` (the
[whole-suite model pin](../../proofs/xfstests/README.md#whole-suite-inventory)).
The wrapper uses a private mount namespace; it does not add a host account or
write to the host's `/lib/modules`. Run the profiles sequentially:

```sh
for profile in strict writeback; do
  validation/fuse-full-copy-reuse/pinned/run.sh \
    "$profile" "$CLI" "$SCRATCH" "$XFSTESTS" "$XFSTESTS/ltp/fsstress"
done
```

A successful run verifies all 434 destination opens in order, preserves the
reference first-fill length on every path, and accepts at least that many
bytes on every path in the second copy. It compares each copy's acknowledged
write prefix and exact EOF to that copy's source. Files and directories must
retain their inode, mode, owner/group, link counts and xattrs, including ACLs.
After 232 `fsync`s, the wrapper kills only its foreground owner and reopens
read-only on a newly attached loop. The cold roster must match the live
roster, including nanosecond mtime and ctime.

Exit `17` means refill left shorter files, despite exact recovery. Exit `18`
means at least one first-copy file fell below its reference length. Other
nonzero exits report a setup, upstream, or verification failure. Keep the
traces and rosters in the printed run directory. Neither copy has an
intervening remount or maintenance request. The process cut does not test
whole-guest or media power loss.

## Isolate the first replacement

To isolate the first replacement, run the same command with `--first-write`
instead of `--passes`. After the first fill, the runner opens one full 4 MiB
file, truncates it and immediately issues one aligned 128 KiB direct write on
the same descriptor. `ENOSPC` or a short write fails the gate. There is no
sleep, sync, second truncate or maintenance action before the write. A
successful run checks the exact new prefix, the metadata and the untouched
files through the same recovery procedure. Its separate success marker,
`FUSE-FIRST-TRUNCATE-WRITE-RECOVERY-PASS`, is not a full-copy result.

Add `--truncate-donor` to `--first-write` to truncate a different full file
before the target. The runner checks that the donor remains empty with its
metadata unchanged through both imports, and still checks the exact target
prefix and untouched files. This is a separate first-activation regression.

## Refuse growth without a truncate

Run this companion with `--loop-member --no-release` instead of `--passes`,
for both Strict and Writeback. The first copy must hit `ENOSPC`. The runner
syncs that fill, then extends a pre-existing probe in aligned 4 KiB direct
writes until the Pool refuses growth and reports no ordinary blocks
available. It repeats the same append at the same EOF with two different
payloads. Neither file truncation nor removal replenishes space during this
check. Both attempts must return `ENOSPC` without changing the tree.

The runner compares exact EOFs, file data, inode, mode, owner/group, link
counts, xattrs (including ACLs), mtime and ctime before and after the
refusals and on fresh writable and read-only mounts after owner `SIGKILL`.
Compare the initial fill against a same-profile `--no-release` reference
when qualifying a replacement build. The marker is
`FUSE-NO-RELEASE-REFUSAL-RECOVERY-PASS`. This control does not show that a
successful truncate makes space reusable or that all physical bytes are
used: recovery space is still reserved.

## Compare first-fill capacity across builds

The runner saves `first-fill.json` under the fixture path it prints. To
compare another build, pass `--first-fill-reference /path/to/first-fill.json`
using the same profile, member type, mixed mode, and source traversal order.
The candidate must accept at least as many bytes in each corresponding file.
More bytes in one file cannot compensate for a shorter file elsewhere.

The runner checks this comparison before the refill. A matching first fill
is not a refill or recovery pass. A reference can come from an earlier run
that filled the Pool but then failed a later check.

## Concurrent named block writes during refill

On the authorized Linux guest, with loop, FUSE and ublk available, use an
installed `tidefsctl` built with the block-volume adapter. Run the fixture as
root in a private mount namespace. Use an isolated TideFS control socket
namespace (a private mount on `/run/tidefs`) so the test cannot contact a
regular owner. In addition to the tools above it needs `blockdev` and `umount`.
From the repository root, set `CLI` to the installed executable and `SCRATCH`
to the private scratch directory:

```sh
export CLI SCRATCH
for profile in strict writeback; do
  unshare --mount --propagation private sh -ec '
    mount -t tmpfs -o size=32m,nosuid,nodev tmpfs /run/tidefs
    exec python3 -I validation/fuse-full-copy-reuse/run.py \
      "$CLI" "$SCRATCH" "$1" --loop-member --passes 6 --mixed
  ' -- "$profile" || exit
done
```

The fixture first seeds two 4 KiB regions on an 8 MiB named volume through a
standalone ublk attachment. After filling FUSE from the uncapped source, it
attaches the same volume through the live FUSE owner. A worker overwrites one
region using a single `O_DIRECT` descriptor and calls `fsync` after each write.
Each of the five `cp -rf` refills must overlap an acknowledged block write and
flush. The first fill must reach 257,687,552 bytes. Each refill must preserve
at least every first-fill file length, not just the aggregate byte count.

The runner verifies the exact files, metadata, guard, and entire block volume,
then kills the owner it started. It checks them again after a fresh writable
import with a new ublk disk sequence. A separate read-only FUSE import must
leave the raw loop member's hash unchanged. `FUSE-BLOCK-COLD-EXACT` marks exact
recovery even if capacity or named write admission failed.
`FUSE-BLOCK-REFILL-RECOVERY-PASS` requires both recovery and the refill gate.
A block barrier failure after an accepted write is not treated as a clean
admission refusal. The workload is not a power-loss test or a performance
comparison.

## Named overwrite after a full FUSE copy

In the same private namespace, replace `--passes 6 --mixed` with
`--named-after-fill`. The uncapped first copy must still hit `ENOSPC` and
sync every accepted file. To reject a smaller fill on a candidate build,
pass a `--first-fill-reference` captured in this mode for the same profile.

With FUSE idle, one direct ublk descriptor must complete 192 aligned
4 KiB overwrites with an `fsync` after each. The fixture kills the FUSE
owner before detach or export, then checks the exact files, ACLs, guard,
and entire volume using a fresh mount and ublk attachment. The independent
read-only FUSE mount must leave the member unchanged.

`NAMED-POST-FILL-COLD-EXACT` also prints after a clean write-admission
refusal with exact recovery. Only `NAMED-POST-FILL-RECOVERY-PASS` means all
192 writes and flushes completed and the cold checks passed. A failed
flush after an accepted write is not a clean refusal. This gate does not
check concurrent refill, physical power loss or performance.

## Checkpoint prefix barrier failure

On the authorized Linux guest, use a fresh, disposable 32 MiB loop member.
The test initializes the member and writes data to it. Do not pass an
existing Pool. Build the release test executable with
`cargo test --release --locked -p tidefs-local-object-store --lib --no-run`.
Set `TEST` to the executable printed by Cargo, `LOOP` to the disposable
loop member, and `SCRATCH` to a private fixture directory:

```sh
cc -Wall -Wextra -Werror -fPIC -shared \
  validation/fuse-full-copy-reuse/fail-prefix-barrier.c -ldl \
  -o "$SCRATCH/fail-prefix-barrier.so"
TIDEFS_TEST_CHECKPOINT_COPY_TRANSFER_ERROR=prefix \
TIDEFS_TEST_CHECKPOINT_BARRIER_ARM="$SCRATCH/arm" \
TIDEFS_TEST_RELOCATION_CEILING_MEMBER="$LOOP" \
LD_PRELOAD="$SCRATCH/fail-prefix-barrier.so" \
  "$TEST" store::block_device_open_tests::raw_checkpoint_moves_a_record_below_the_next_preset_budget \
    --exact --nocapture
```

The run must print `CHECKPOINT PREFIX FDATASYNC EIO` once and pass. The
failing barrier must leave the selectors and append frontier unchanged,
fence the old writer, and permit a fresh owner to recover and complete the
checkpoint. This injects a syscall error; it does not cut power.

## Corrupt relocation source

Use a fresh, disposable 32 MiB loop member and the release test executable
from the preceding section. The test changes and restores one retained
record's payload byte. Do not point it at an existing Pool.

```sh
TIDEFS_TEST_DAMAGED_CHECKPOINT_SOURCE_MEMBER="$LOOP" \
  "$TEST" store::block_device_open_tests::raw_checkpoint_fences_a_corrupt_relocation_source \
    --exact --nocapture
```

The writer must stop without changing the selectors, append frontier or
copy destination. Cold reads must report the checksum error. After the
test restores the byte, a fresh owner must relocate and recover it exactly.

## Partial relocation staging write

Use a fresh, disposable 32 MiB loop member and the release test executable:

```sh
TIDEFS_TEST_CHECKPOINT_COPY_TRANSFER_ERROR=stage-partial \
TIDEFS_TEST_RELOCATION_CEILING_MEMBER="$LOOP" \
  "$TEST" store::block_device_open_tests::raw_checkpoint_moves_a_record_below_the_next_preset_budget \
    --exact --nocapture
```

The Linux test hook submits only the frame header in the first copy write.
The test verifies that the write changed staging, not the selectors or
selected location. The same owner must retry without appending another
record or reopening. Relocation, range reuse, and cold reads must succeed.
This tests partial staging, not loss of device power.

## Partial inventory or descriptor staging write

Use a fresh, disposable 64 MiB Linux loop member for each of the two test
modes. Build the interceptor and use the release test executable from the
preceding section:

```sh
cc -Wall -Wextra -Werror -fPIC -shared \
  validation/fuse-full-copy-reuse/short-inventory-stage.c -ldl -o "$WORK/short-stage.so"
TIDEFS_TEST_SHORT_INVENTORY_STAGE=inventory \
TIDEFS_TEST_SHORT_INVENTORY_ARM="$WORK/arm" \
TIDEFS_TEST_CHECKPOINT_PREDECESSOR_MEMBER="$LOOP" \
LD_PRELOAD="$WORK/short-stage.so" \
  "$TEST" store::block_device_open_tests::raw_checkpoint_retries_short_inventory_staging \
    --exact --nocapture
```

Repeat with `TIDEFS_TEST_SHORT_INVENTORY_STAGE=descriptor` and a fresh member.
Each mode must report exactly one short transfer. The injected `pwrite64`
writes 64 bytes out of the selected request to unselected workspace. Both
predecessor selectors and the append frontier must stay unchanged, and a
read-only open must still recover the guards. The same writer must then retry,
select the new window, and reuse it. This is a short-transfer test, not a
power cut. It does not qualify the sustained mounted refill gate.


## Refill after unlink

Run this smaller gate on a disposable Linux QA guest with root, `/dev/fuse`,
loop utilities, and at least 256 MiB available in `$SCRATCH`. Use a private
mount namespace so the test cannot reuse a running owner's control socket:

```sh
for profile in strict writeback; do
  unshare --mount --propagation private sh -ec '
    mount -t tmpfs -o size=8m tmpfs /run/tidefs
    exec python3 validation/fuse-full-copy-reuse/unlink-refill.py "$@"
  ' sh "$CLI" "$SCRATCH" --profile "$profile"
done
```

Each arm fills an ordinary 256 MiB raw singleton with nonzero data, syncs
and unlinks the file, and waits up to 120 seconds for at least 99% of
initial available bytes. A second fill must sync at least as many bytes
as the first. The runner kills the owner and imports read-only at a new
mountpoint. It checks that the deleted file stays absent and verifies the
entire refill and an independent guard before exporting.

VM 104, `tidefs/tidefs@2aaa30cca8` (bytes):

| Profile | Initial available | Available at 10 sec | First fsynced | Refill fsynced | Cold |
| --- | ---: | ---: | ---: | ---: | --- |
| Strict | 259,342,336 | 259,354,624 | 257,425,408 | 257,556,480 | exact |
| Writeback | 259,342,336 | 259,334,144 | 257,425,408 | 257,556,480 | exact |

CLI SHA-256: `76d43e3608ef30d9351dd714d23d07fbdc1a2674d2d3ad97547d2794b1819a6e`. The [Rocq model](../../proofs/local-root/RawOnlineWindow.v)
checks the reserve and when additional credit can be spent. It does not
prove the Rust implementation or carrier I/O. This is a process-loss test,
not physical power loss, mixed-tree replacement, or an OpenZFS comparison.

## Refill after a synced zero truncate

Use the same loop-backed FUSE test with `--truncate` (requires `setfacl`).
It fills one linked inode, sets a POSIX ACL before writing, syncs the
file, then truncates it to zero and syncs it again. Without waiting for
idle or making an admin request, it refills that inode to ENOSPC. The
refill must reach the first synced length. After killing the owner, a
fresh read-only mount checks the entire refill, inode identity, mode,
UID/GID, link count, ACL and an unrelated guard file.

Run both Strict and Writeback. Repeat with `--truncate --retain` to hold
the first 4 MiB in a snapshot. That arm allows the retained payload plus
1 MiB of overhead and checks every snapshot byte after reopen. Add
`--cut-after-truncate` to that arm to verify zero EOF and the ACL on a
fresh read-only mount before reopening writable for refill. These are
owner-process loss checks, not power-loss or mixed-tree copy tests.

VM 104, runtime `8ad412fcb4`: three fresh runs per profile and arm, all
18 passed. First fill was 257,425,408 bytes throughout. Plain refilled
257,425,408 bytes; retained and cut refilled 252,968,960–253,100,032 bytes.
Measured truncate `fsync` was 448–519 ms, including bounded reclaim;
this is not an OpenZFS comparison. Both unlink regressions refilled
257,556,480 bytes. Standalone and FUSE-owned ublk refilled 253,231,104
bytes after a synced discard and owner loss, with exact cold reads.

| Evidence | SHA-256 |
| --- | --- |
| Optimized CLI, source tree `3ad0c71ebed9c23f5db28bcf7580c5cab9b78be0` | `dc988be4539594875bd011b640b3f329173c746f624201f9ed67324bb5047f66` |
| Mounted truncate transcript | `ce35bef919e4df94adf2c8d6d165962270c4cfe298b43c1a893f4c71cd78f74c` |
| Unlink and block discard transcript | `c1a051739e40fe627cc07ee2528913fd56dbfe24fc725cf4de6a9472617cc4e8` |
| Rocq compile and kernel check of RawOnlineWindow, RawCheckpointWindow and RawRelocationStaging | `aaa54ad993b2260c64d1ba73bfa31cc9d1197c9da417b3667a2d3af499d8899c` |

Later upstream changes were documentation only. Rocq checks the model's
space, selection and staging properties, not the Rust worker or member I/O.

### Sync a file reservation under named block pressure

Use a disposable Linux QA guest with loop devices, FUSE, ublk, and private
scratch space. Pass the SHA-256 of the installed `tidefsctl`. Use a new
scratch directory for each profile; do not run this alongside another ublk
workload.

```sh
for profile in strict writeback; do
  TIDEFS_TEST_ISOLATED_UBLK=1 unshare --mount --propagation private \
    python3 -I -B -u validation/fuse-full-copy-reuse/reserved-sync.py \
    "$CLI" "$CLI_SHA256" "$SCRATCH/reserved-$profile" "$profile" || exit
done
```

The fixture syncs a 4 KiB reservation, then syncs 921 named direct block
writes without a refused request. It requires the FUSE write and subsequent
`fsync` to succeed. Without closing the file, it kills the owner; cold
read-only FUSE must recover the exact converted bytes, guard and xattr
without writing the member. Direct ublk reads must return the entire
acknowledged volume. This checks process-loss recovery, not device power
loss. Use `--case large` for the 12 MiB reservation after 122 named
flushes. The `page-fill`, `one-fill` and `large-fill` cases sync a
competing file until it cannot grow; `page-mixed-fill`, `one-mixed-fill`
and `large-mixed-fill` add the named block writes first. Each fill case
requires useful growth, successful sync of every admitted fill prefix,
and exact cold recovery of the fill and reservation. With
`--cut-before-sync`, the expected state is a byte-exact selected prefix
followed by zeros, not necessarily the entire accepted write.

On VM 104, the uninstrumented `307bc97bf9` CLI
(`5c6ab951f1d9666de1f1ec121067a11cc84566ec168694dc39c6586f3dc306f8`)
passed both profiles, the neighboring 920-sync case, and the 512 KiB
conversion with headroom. That build refused the 12 MiB sync without
changing the selected file. Integrated log SHA-256:
`431c3565f34769394fdf991c82e536f68af51c96caa5b712111e25eb1c6759c8`.
In a separate build, an observer stopped the carrier after the successful
carry and before the selecting append. Both profiles recovered zeros and
the complete named image after `SIGKILL`. Cut log SHA-256:
`d2991d010944e9fcdc655acb1d1a7fdeeb96389cc23efc62914a01e2413375aa`.
The regression runner also passed both profiles with the observer unarmed
(log SHA-256 `74d43d30014bf62f450a2ab736d06aeb2020fb66342b39fb5008c98f71769b83`).

The subsequent singleton conversion-window change passed all 18 cases of
the extended runner on VM 104, including both pre-sync cuts of the mixed
12 MiB case. The uninstrumented functional build used source base
`69f87f2117` plus the conversion-window change. This is not a performance
measurement or a proof that every append geometry can convert.

| Evidence | SHA-256 |
| --- | --- |
| CLI | `e1fdbd5014414915b47316b9fbabc79b41c600dbfa565bf24f0de79dc0566c4c` |
| Extended carrier results | `966bfff2bb5c817382fa88a43a301ae9dbd0e7f713cfa8a02429a40216c833e4` |
| Strict 12 MiB mixed fill, after sync | `43243a9a2e0e5ad516b28669ab5e0028ccdc472883127621ae402912fd2c2cb1` |
| Writeback 12 MiB mixed fill, after sync | `c1480d26e78af3091809ae3652edf7107f3aa39689248d4e5ec3a37e0b4f69ef` |
| Strict 12 MiB mixed fill, before sync | `cf7966f28eefb3cdc859b83a18a3de79add2f61d4e417c76dd7c892d31949923` |
| Writeback 12 MiB mixed fill, before sync | `b5e3c205fc537735611d04db53acbc8f5fcf915e8644a7091da7360f2fa16b9d` |
