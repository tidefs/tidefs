# TideFS product backlog

The [README product contract](../README.md#product-contract) defines the product. This file orders the remaining work, not the features TideFS supports today. The [review register](REVIEW_TODO_REGISTER.md) tracks longer-lived architectural debt. Neither is a substitute for testing the installed product.

## Delivery order

1. **Use and recover a local filesystem.** From an installed `tidefsctl`, create, mount, load a real directory tree, list and read it, fsync, snapshot, export, and reopen. Repeat with two members and loss of power during a mutation. Compare representative extract, read and timed xfstests workloads under the same durability contract. Prove valid writes don't fail with space left, and that snapshots and open files see the right bytes.
2. **Use and recover a local block volume.** Create and attach a named volume, make and mount ext4, exercise durable I/O, then detach and reopen with exact contents. Prove bounded-space reuse under an unchanged open attachment, exact durable recovery after cuts, continued access to snapshots, and no authority return while Linux still has an opener. Compare throughput, p95 and applicable timed xfstests with OpenZFS on the same host and equivalent durability. An untimed pass or one unusually noisy run does not qualify.
3. **Run live packs through the same pool owner.** Configure immutable local and S3-compatible backing, move/coalesce/retire packs with bounded observable jobs, and physically reuse space without reopening the mount, block attachment, handles or snapshots. Check the actual reuse and separate cold recovery. The namespace and block frontends share the pool transaction/replay/placement authority; a copy or catalog change alone is not reclaim. Move authority to the native carriers only after the userspace gates pass.
4. **Operate the clustered modes.** Start and reopen from installed services, mount and export with two or more nodes as specified, verify bounded authenticated reads, and exercise voter and route loss, holder death, retry, fencing and safe handoff. Demonstrate that losing authority stops old writes before a successor can commit. Keep local modes independent of cluster services. Test node and cluster pack jobs, including cancellation or retry across handoff.
5. **Qualify the installed release.** Exercise setup, truthful health/status, scrub, device replacement, bounded full-pool behavior, backup/restore and documented recovery on the supported deployment paths. Publish only carrier behavior that passed its actual acceptance checks.

Work in connected operator flows. Land scoped, tested commits on `master` by normal non-forced fast-forward; after concurrent work lands, reconcile and retest the affected paths. A task may carry a short checklist here when it helps coordination. Don't recreate a ticket or PR gate around each commit. GitHub numbers below are migration provenance, not a workflow dependency, and their administrative closure does not mean the underlying work shipped.

**Taken — session six, local filesystem destroy admission:** a destroy of a
detached leaf filesystem must either select exactly its removal or refuse
before consuming a mounted sibling's admitted write credit. Check both raw
rosters, the ordinary live CLI, and exact cold reopen. Volume reclaim,
recursive destruction, and mounted write admission are separate work.

## Operator acceptance

The table tracks evidence and remaining work for the four README modes. A
result applies to the installed revision and carrier named in its evidence,
not to a newer build or another carrier. No row qualifies a release yet.

| Operator journey | Installed evidence | What still blocks acceptance |
| --- | --- | --- |
| Local mounted filesystem | Create and mount, exact sparse reopen and offline snapshot rollback across owner cuts, one-member corruption repair on a mirror, and [batched mirror publication recovery](#raw-mirror-checkpoint-preparation) after VM cuts, with honest mounted rename errors. | Close the matched FUSE performance gaps: `generic/001` was 13.14× ext4 RAID1 (limit 1.25×), and the fixed source-tree slice was 29.02× OpenZFS by elapsed medians. The six-pass near-full FUSE test still fails on pass two in strict and writeback mode. Repeat reuse and recovery on the accepted build. |
| Local block volume | Named Linux ublk exercises busy-unexport refusal, resize, snapshot restore, flush and cold reopen. The [standalone reuse test](../validation/power-cut/README.md#standalone-named-ublk-live-space-reuse-and-cold-recovery) completed 4,096 synced overwrites on one open device and recovered the live data and snapshot after VM loss on the combined `e2726bf7e` build. | The [matched named ublk run](#local-block-volume-and-shared-transaction-owner) reopened exactly but reached 38.3% of OpenZFS throughput and 2.28× its p95 latency. Retest after reducing durable write cost. |
| Clustered mounted filesystem | A real FUSE holder read exact committed data after leader loss; the small reclaimable voter caught up on its original media. Separate VM cuts checked rename, overwrite, and reopen. | Bound capacity refusal, replay, and fencing across the supported roster; repeat on the combined build. The mounted rename improvement is not matched OpenZFS acceptance. |
| Clustered block volume | A real Linux ublk holder verified lost-reply recovery and minority refusal. An independent installed run on `0ddaf677` read back all 1,024 blocks before an all-voter VM cut and after recovery over software RoCE. | Repeat sustained I/O and leader/route-loss tests on the combined build. The passing run does not explain every earlier healthy `EIO`. The existing loopback/zvol comparison misses performance on both measures and does not qualify physical failure domains. |

Across all rows, record installation, administration, data and error behavior,
recovery cuts, and the applicable [performance results](TEST_SIGNAL_POLICY.md#performance-acceptance)
for the final shipped revision. Name the cut: owner termination, VM loss, and
physical power loss are distinct. A refusal test does not qualify support for
the refused operation. The detailed runs below identify the tested revisions.

**Receive and reopen a filesystem.** Both full and incremental changed-record
receives publish through the root selected by the Pool. On a regular-file
member, ordinary reopen returned the transferred live file, excluded the
unlinked file and could roll back to the original snapshot bytes. A process
exit just before incremental publication kept the old contents; retry of the
same stream and exit just after publication yielded the new contents with
the snapshot intact. The storage-node VFSSEND2 frame handler reopened its
acknowledged payload. These checks do not qualify a network outage, loss of a
member, hardware power loss, or migration of an older raw-slot receive.

A three-chunk file can now receive a one-chunk edit. The receiver reads the two
omitted chunks from the authenticated, retained destination snapshot. If the
sender omits the changed chunk too, the receiver refuses the stream and keeps
the old root and bytes, even if an unselected copy of that chunk already has a
valid Pool receipt. Retrying with the complete delta succeeds after reopen.

A received snapshot deletion distinguishes a corrupt manifest for the snapshot
being removed from corruption in a surviving root. In the first case it can
commit the removal and report deferred reclaim without nominating objects from
the unreadable manifest. In the second it refuses the deletion. The local
changed-record and snapshot-mutation checks do not qualify mounted stream
restore, remote transport, or power-loss recovery.

**Taken — session four, local snapshot stream restore:** verify whether the
installed `snapshot receive` restores a real mounted filesystem. The
changed-record reopen tests above do not call the live-owner CLI. Check
full receive on a separate local Pool with a sparse file, before and after
fresh reopen. Fix the owning receive boundary or make unsupported input and
configurations explicit; do not fall back to writing behind a mounted owner.
This does not change documented offline snapshot rollback or remote transport.

Installed `21f0e501` on Linux `7.0.0-44-generic` produced a 264,301-byte
VFSSEND1 stream from a sparse file on a real FUSE mount. The installed
`receive` command rejected it before contacting the live owner of the
separate mounted target: the CLI has no live-owner receive request to
send. It did not fall back to direct device access. The destination
member's hash did not change; the target was still empty and passed live
scrub after export and read-only reopen. This verifies safe refusal, not
mounted backup/restore. Carrier log SHA-256:
`a908ce6c619d16200ab2d940d3253d09702d41251a28a2d8400f4dbede8083a9`.

**Offline restore passes; stream receive remains unavailable.** The installed
`9d092518232bab08444ca4af58911ed5675af16e` QA package on Linux
`7.0.0-44-generic` recovered all 24 sparse files and their retained snapshot
after killing the FUSE owner. After clean export, `snapshot rollback --devices`
restored the earlier snapshot. Two fresh mounts matched the original bytes;
the first also checked inode numbers, hole boundaries, and the absence of a
file added after the snapshot. This is not a cut during rollback.

**Offline filesystem rollback: exact recovery across owner cuts.** On the
installed default package from `tidefs/tidefs@e4876c4c6` (Linux
`7.0.0-44-generic`), cutting `snapshot rollback --devices` at entry to the
canonical metadata publisher preserved the old live image. Cutting after
filesystem close, at entry to Pool export and before the success reply,
recovered the restored image. An uncut command acknowledged and recovered
the same restored image. Fresh read-only FUSE opens checked live and retained
snapshot bytes, inode identity, holes and directory entries in all three
cases. The [installed replay](../validation/offline-rollback-cut/README.md)
checks the actual process boundary; it is not a VM or physical power cut or
a test of stream receive. Log SHA-256:
`f427f9477d2572335b56c470a4ce73a30f0a3277f23b3c52f1eab6e947c37855`.

The same package's `tidefs-storage-node` client reached its server over TCP
and reported health. Receive on that connection refused before sending the
root-authentication key, and the target did not appear. This checks refusal
without an authenticated confidential session, not a successful receive over
provisioned transport. It is separate from the mounted `tidefsctl` refusal above.

| Installed artifact or run | SHA-256 |
| --- | --- |
| `tidefsctl` | `f69d45e60c5ab0b2fdf946c926951c35702e1236a86a477571a974a1a71344fd` |
| `tidefs-storage-node` | `1a483407cfcf4cedbcb52c53e61a93413b7d940b0b8c0ece84e9651909a41809` |
| FUSE recovery and offline rollback log | `1d93dbb1a604d9c55d2e2371a7cc8756f813c0b5fd01437d47b34c737652585d` |
| TCP client refusal log | `fa3fe2996b3779318956762c2a46e36a69e9ac043587540dd32b71227003836b` |

#Installed `290339e25` (default Nix CLI, Linux `6.8.0-147-generic`) also
verified regular and mixed file/directory `RENAME_EXCHANGE` on a loop member.
The names changed bindings; the two held regular descriptors kept their
original bytes. After directory fsync, owner `SIGKILL` and a read-only mount,
all inode numbers, types, payloads and the child entry matched. A second
mount after clean export matched again. The installed probe log SHA-256 is
`915136ba41f435e654fcffdaf54406f2c14baf3fdfc2d4940fec0b3821d098d1`.
This was owner loss, not an interrupted sync or physical power cut. The
exchange test repair did not change production code.

## Explicit mounted writeback after owner loss

The installed `290339e25` package on Linux `6.8.0-147-generic` mounted
one loop block member with `--coherency writeback --writeback-cache`.
Mapped and buffered writes crossed page boundaries and left other bytes
untouched. After `msync`, file `fdatasync`, and directory `fsync`, the live
file matched all 28,743 bytes. Killing the owner with the file still open
left the disconnected descriptor reporting `ENOTCONN` on close. A separate
recovery invocation on the same member read the exact file; clean export
and a second read-only mount returned the same bytes and inode. This checks
acknowledged writes after process loss, not near-full writeback or power loss.
Recovery log SHA-256:
`e5587a495d68f0cc01a4dd7e91c81eeeb843f1097986c91b827ac7f252275094`.

**Sparse seek after FUSE owner loss.** On Linux `7.0.0-44-generic`,
24 live files with 128 KiB chunks reported the expected `SEEK_DATA` and
`SEEK_HOLE` offsets before and after filling a hole, after owner `SIGKILL`,
and after clean export and read-only reopen. Failed seeks at EOF returned
`ENXIO` without changing the descriptor offset. Live and snapshot byte
checks passed, including on the debug build at `f8732bcbd` with immutable
extent-map retention. This does not qualify FIEMAP or hardware power loss.

**Optional S3 mirror and local pack installation.** On isolated Linux
ublk (`7.0.0-44-generic`), a signed loopback endpoint held the second full
verification GET after both local pack files existed. In three runs, each
of three 12 KiB direct reads returned exact member bytes without opening
either pack or making a range GET. The same open device used a verified
pack after the full reply arrived. Clean detach and fresh member reopen
returned the exact bytes. One earlier attempt returned `EIO` during the
hold; its cause is unknown and the final runs did not reproduce it. The
separate stalled-range control passed all three final runs. The test
shows that full remote readback delays local pack use; it does not qualify
foreground latency or guarantee progress during an outage.

A follow-up alternated six matched pairs with and without holding the
second full GET. All 12 runs passed exact direct reads and fresh reopen;
the stalled-range control also passed. The earlier `EIO` did not recur
in either arm, so this does not establish its cause or rule out an
intermittent failure. No runtime behavior changed.

The infallible scheduler adapter now charges the difference between
cumulative progress counters instead of charging the entire checkpoint on
each tick. The first tick starts from the job's current checkpoint, so
resumed jobs do not spend their old progress again. The scheduler tests
cover exact cleanup and resume charges; the filesystem test checks two
successive defrag ticks against cumulative stats. On Linux
`7.0.0-44-generic`, a data-policy debug build ran background cycles on a
writable FUSE mount and recovered all 24 sparse files and their retained
snapshot bytes after owner loss. This checks accounting and recovery,
not mounted scheduling throughput or rebake execution.

A background service cycle now stops when it exhausts a bounded item or
byte allowance. An exhausted counter cannot become an unlimited grant to
another service, and a failed tick keeps its grant charged for that cycle.
Same-priority services take turns across cycles. The scheduler tests cover
both exhausted limits and the transfer of unused credit. On Linux
`7.0.0-44-generic`, the canonical ublk pack worker passed six same-device
refresh and retirement cycles and recovered exact bytes after export.
This verifies cycle accounting and the existing pack path, not throughput
or a hard wall-clock limit.

Automatic erasure-coded pool creation now checks the local mount build before
touching member files. The default CLI regression rejects `--zero` with all
three full-file digests unchanged; explicit `--no-mount` still prepares an
exported pool. On `30f660e5` with the object-store `distributed-repair` feature,
ordinary FUSE wrote, synced and read an exact 8 MiB payload plus 531 bytes on
three healthy `2+1` members. Fresh read-only mounts refused after each of the
three single-member omissions because strict receipt validation requires every
EC target. Degraded read and rebuild are not delivered by the preflight fix.

`8f94a8e42` makes offline `pool integrity-check` accept a clean authenticated
filesystem with no file content. The installed control reported a clean
verified manifest and zero content objects after export, but returned failure.
The regression in `c50a7e55b` passed through a real FUSE mount and export, then
verified the explicit member read-only. A wrong authentication key still
refuses, and both inspections leave the entire member byte-identical. An
uninitialized member with no published filesystem root is still refused.

At `d1bc40f6d`, the installed default Nix `tidefsctl` (SHA-256
`c42b5b77e01339e3e1d688708441d81465aa29e706e256c32b7ce6a1803a5f2a`)
passed the local explicit-member FUSE/ublk VM workload after the rebase.
Both retained media digests verified. The M2 rotation, producer and frame
correspondence checks also passed on that source revision with pinned
Verus, Rocq and Kôika. This is VM and model evidence, not physical drive,
FPGA or cumulative release acceptance.

The default Nix package at `0f937126e` could not compile the standalone
FUSE daemon: its second copy of `live_owner` could not resolve the library's
mount-init timeout. Using the shared module fixed the build. The candidate
`bfa85dc2f` installed into a fresh Nix profile; its `tidefsctl` (SHA-256
`24610cce3e366f45955ab40218b54e297ed3fe970da6ba12096b5fe166c19c09`)
passed the local explicit-member FUSE/ublk VM cuts and corruption refusal.
Three installed `cluster voter --control-only` processes recovered a majority
from their existing journals after SIGKILL. A lone former leader could not
confirm a majority, and an explicit recreate left its image unchanged.
The focused daemon build also passed after rebasing. This did not test a
clustered volume attachment or run the cumulative suite on the rebased package.

At `c2309d67b`, the pinned flake built `tidefsUblkRuntime` and the output
installed into a fresh Nix profile. The installed binary initially could
not start in the [power-cut guest](../validation/power-cut/README.md): the
staging step copied the host loader instead of the one named by the binary.
With that fixed, the same unmodified binary recovered the FUSE replacement
and ublk blocks after both VM cuts, including the torn takeover, and refused
a corrupted frame. An ordinary Cargo binary passed through the same staging
path. This is the local explicit-member recovery run, not the named-volume,
clustered, physical-power or full release gate.

The default Nix package from `271e0301` installed into a clean profile on
Linux `7.0.0-44-generic`. CLI SHA-256:
`84fa8a9d4f1a9d70b9d7ba8c03c753b1066f896f0edde251141f16fc33b967f5`.
The local KVM workload recovered the acknowledged FUSE replacement and ublk
blocks after the first guest cut and again after interrupted root publication.
It refused a corrupted frame. Separately, a named 64 MiB ublk volume on a
768 MiB loop member survived ext4 file and directory fsync, detach and export,
and fresh attach. Read-only `e2fsck` was clean and both files matched.
The named-volume case was an orderly reopen, not a cut. These checks cover
this installed revision, not the current combined release or performance.

The default Nix package at `244d8df69` built and installed in a fresh
profile. Its unmodified `tidefsctl` (SHA-256
`9ccb383835e7ab55ce0cafbfbbcb98879287260e6ccc5ccdf963cbd1c5fb098f`)
passed both [Linux 7.0.0-44 VM crash suites](../validation/power-cut/README.md).
Ordinary named FUSE recovered the two acknowledged files after a cut between
the replacement payload and its receipt. A later write, directory sync, scrub,
export and read-only reopen also passed. Explicit-member FUSE and ublk recovered
the acknowledged data after both cuts and refused a corrupted frame.

The same installed CLI attached a named 64 MiB volume on a 768 MiB loop member.
A wrong, unlabeled device was refused without changing its bytes. Ext4 file and
directory fsync, unmount and graceful detach completed. A fresh owner passed
read-only `e2fsck` and both files matched exactly. This named-volume test used
an orderly reopen, not a crash; neither test measured release performance or
physical power loss.

<a id="installed-raw-recovery"></a>
In a fresh profile on Linux `7.0.0-44-generic`, the default Nix package from
`5b35d902` matched the store binaries. Installed `tidefsctl` SHA-256:
`5a14903a9051427a6698f23b4c9a7a8701f55c7f891e197ab279f8ef0422c322`.
The ordinary FUSE guest cut recovered both previously acknowledged files and
passed a new file fsync, directory sync, scrub, export, and exact read-only
reopen. The explicit-member guest cuts recovered the acknowledged FUSE rename
and ublk flush and refused a corrupted frame. A separate named ublk ext4
run cleanly detached and exported, then passed read-only `e2fsck` and exact
readback on a fresh attachment.

The mounted raw checkpoint test also refused corruption and recovered the
12 MiB and acknowledged tail without the old descriptor. A paced run wrote
192 MiB on one 64 MiB member, observed the selected checkpoint move backward,
and matched live and held snapshot bytes after an owner `SIGKILL`. These are
process and VM cuts, not physical power loss or sustained reuse at load.

The [README Product Contract](../README.md#product-contract) defines the product.
Start with the complete local FUSE journey, then local block and the clustered
modes. Run each journey with a release build on the exact shipped revision.
Record revision, carrier and devices, measured outcome, and reference timings.
Mark an unrun or skipped check as unverified. A proof establishes its model;
it does not establish kernel, media, carrier, or performance behavior.

| Journey | Real carrier | What passes |
| --- | --- | --- |
| Install and take ownership | Packaged tools on a clean Linux host; `tidefsctl` and real member devices | Discover and admit intended media, refuse conflicting ownership and wrong devices, report actual state, export and reimport without losing access. |
| Local filesystem | Ordinary `tidefsctl` FUSE mount | Create a Pool and root/named filesystem; exercise file, directory, mmap and namespace operations with documented barriers. Crash, reopen and compare data and metadata. Verify snapshot read/restore, accounting, reclaim, scrub, busy export and clean shutdown. Run timed xfstests and source-tree extraction/readback against the references in the Product Contract. |
| Local block | Named volume exported to Linux ublk | Exercise concurrent volumes, open/busy detach, flush/FUA, resize and discard. Restart and verify acknowledged sectors, stale and current incarnations, snapshot/restore, and bounded space on sustained overwrites. Compare durable throughput and tail latency with OpenZFS. |
| Clustered filesystem and block | Real owners and clients on independent Linux guests; qualify each carrier separately | Establish membership, transfer authority with fencing, refuse stale writers, lose a device/peer or quorum and regain service with exact acknowledged data and truthful status. Verify sustained workload and required transport on the relevant mode. |
| Package and release | Exact GitHub `master` revision built and installed outside the development tree | Repeat required journeys and refusals with shipped artifacts. A fast-forward, isolated test, or passing mock alone is not release acceptance. |

The exact default package from `e8fc6187991841b59d020c6224a3ac0321587ce2`
(CLI SHA-256 `687fb76e70f9c2519f0f8f487d95f1d722728eb1dfcb60d465c92a70a0bdee00`)
passed four local [installed Linux gates](../validation/power-cut/README.md)
on `7.0.0-44-generic`. Ordinary FUSE and mixed FUSE/ublk recovered the
acknowledged bytes after cuts during the next checkpoint, accepted a new
sync, exported, and reopened byte-exact. Mixed busy export refused and both
carriers reopened after clean export. On 64+96 MiB members, FUSE synced
143 MiB, refused the next write with `ENOSPC`, passed live integrity, exported,
and reopened all 143 MiB exactly. These runs do not establish sustained
physical reuse, power-loss behavior on physical drives, or OpenZFS parity.

On that same installed revision, six alternating durable overwrite arms
used fresh 64 MiB block volumes on the same 1 GiB loop member, one direct
4 KiB write and `fsync` at a time (160 per arm). TideFS measured
123.15/127.83/99.38 ops/s at 11.16/11.45/15.64 ms p95. OpenZFS
2.2.2 userspace with the 2.4.1 kernel module (`volblocksize=4K`,
`sync=standard`, compression off) measured 351.15/340.29/208.68 ops/s at
3.89/3.97/9.04 ms p95. The medians were 123.15 vs. 340.29 ops/s and
11.45 vs. 3.97 ms p95. TideFS wrote 7,208 sectors and issued 480 backing
flushes per arm, versus 3,360–3,408 sectors and 162 flushes for OpenZFS.
All six arms verified 32 updated pages and an independent guard after
reopen. The short matched workload fails the performance gate; it does not
replace timed xfstests or sustained reuse. Log SHA-256:
`a1ded5e6a7651596ebedc29822199b6d049d2183bb58849edc53fd4031a7b670`.

A standalone ublk owner now serves additional named volumes without FUSE.
The prior installed `7a034cb7a` refused the second volume. The exact
installed `c961f58540209180b9d8a63deb602658459f3771` (CLI SHA-256
`50684b9e9680bd358d5e565f31e999dc34f0f64f169483ec9b1522f82b9f5ab3`)
served both on Linux `7.0.0-44-generic`. Status mapped each volume to its
device path. A duplicate attach and normal Pool export with the sibling
still attached refused; both disks kept their incarnations and synced
new writes. After the owner was killed, the original disk recovered in
place, the sibling reopened under a new disk sequence, and a direct write
on the old sibling's descriptor failed (`ENOSPC` on this kernel). Both
volumes returned exact synced pages and guards before and after a clean
stop and cold reopen. Only the original has same-disk recovery.

An injected sibling final member `fsync` error reached both foreground
commands; the Pool stayed `ACTIVE`. Both volumes reopened byte-for-byte
in a fresh guest and then stopped cleanly. The same package passed mixed
FUSE/ublk busy export and reopen, and standalone busy status under held
I/O. The [checked custody model](../proofs/host-device/PoolUblkRecovery.v)
separates the original from its siblings; the [installed gates](../validation/power-cut/README.md#standalone-named-ublk-siblings)
cover Linux behavior, not a physical power cut. Recovery and close-error
log SHA-256 respectively:
`3221b1c7ed1781c05372c7046b9d6d2863d745d169f58d034741725ea5a20cad`,
`539620e7b63652e06691474033e3c392667978dc24ecccbf58fd7b9e14f7902b`.

**Interrupted standalone ublk startup.** The installed `c961f5854`
refused a named retry if the owner died after claiming the Pool but before
allocating a slot. The exact installed `8bb65e59ba4fb5b7f15a81ce1d6f9a1755d21347`
(CLI SHA-256 `1f2b2733bf8dc8ca4e635dbf9b49e6b4b6b04f19386c705bd574e3dc58df56d0`)
recovered on Linux `7.0.0-44-generic` from owner death both before slot
allocation and after `START_DEV` but before publication. In both cuts FUSE
import refused while the dead owner retained Pool custody. The named retry
returned exact previously synced bytes and exported cleanly. After the
second cut the replacement had a new disk sequence. The same package passed
already-serving standalone sibling recovery, cold reopen, and mixed
FUSE/ublk busy export and reopen.

The [custody model](../proofs/host-device/PoolUblkRecovery.v) separates pending
allocation from published disk identity. Pending retirement needs the recorded
boot-local token; published recovery still checks the exact disk incarnation.
The [installed gate](../validation/power-cut/README.md#interrupted-standalone-ublk-startup)
kills the foreground process, not the kernel. Startup gate log SHA-256:
`fa71ff69a4dfcb6b709a230536c9e1a1d5f4a02d96282d2dbbe886ebd387d5f1`.

Standalone named ublk can reopen after export fails with the original
Linux slot already gone. The installed `adaef719b` returned `EIO` when
the first Pool export label write failed, then tried to recover the vanished
disk. The exact default Nix install from `eab7a14d4d42358c5cf48bbbf500442a5143bda1`
(CLI SHA-256 `05b2f89e322b910b76a9637ce4da5d0c09595c8f19a015f7c4da97009c021bf0`)
returned `EIO` for the same failure on Linux `7.3.8`, reattached by name
without a reboot under a new disk sequence, read the last synced page and
its unchanged guard, and exported cleanly. The same run still recovered a
live orphan through the original descriptor. Linux `7.0.0-44-generic`
passed busy export, named recovery and ordinary FUSE receipt-cut recovery.

The [retirement gate](../validation/power-cut/README.md#named-ublk-refuse-io-on-a-fenced-pool-owner)
log SHA-256 is `e0be3fde78206b0f8331e3f9f719578b1975c320eebb0cee5c7eb08f14775294`.
The checked model separates an exact existing disk, a retired slot and an
ambiguous observation. Only a kernel control `ENODEV` in the same boot
admits fresh allocation under the stale carrier claim; an occupied slot
still requires exact-disk recovery. This test injects a label-write error
before the update, not a cut through label publication or physical power
loss.

Ordinary named ublk retains its volatile-cache, no-native-FUA profile.
The installed `277cc9708` experiment advertised FUA but did not reduce
backing flushes. An aligned `O_DIRECT | O_DSYNC` syscall write still took
four. Two interleaved pairs of 48 asynchronous direct synchronous writes
used 144 backing flushes per arm, with or without the advertisement. The
candidate replaced the 48 kernel flush requests with FUA completions; it
still owed the same Pool durability barriers. Both pairs reopened exactly
and neither showed a latency gain. This is not a parity result, and the
advertisement did not land.

`5ff497515` makes both queue-worker dispatch paths honor FUA on a received
write-zeroes request. They wait for the backend barrier after zeroing and
return its error rather than acknowledge; a plain zero request is unchanged.
The [model](../proofs/host-device/WriteZeroesFua.v) states that ordering. The
exact installed `bb58635135ad0e4e1dde0440b7d9075605995b82` (CLI SHA-256
`be657065607c50bfe58200df445c2ca6a71591b9528f6ac65b7bb3ff386e2526`) kept
native FUA disabled and passed the Linux `7.0.0-44-generic` post-flush cut,
exact zeroed range and guard check, injected sync-error check and repeated
mixed owner loss. The queue-worker tests directly exercised FUA zeroes
and refused a failed barrier. The Linux tests used `BLKZEROOUT` with an
explicit flush; they did not inject a native FUA write-zeroes descriptor.
Cut log SHA-256:
`d6d932934108b31e2b2c6f5414e6060d41200bededc1aefacbe725ba16d0d73e`.

On `tidefs/tidefs@e82ba8d3`, the default install served two named 64 MiB
volumes through one mounted FUSE owner on a disposable Linux loop member.
A duplicate attachment and numeric detach with an open descriptor both
refused. Two `BLKDISCARD` calls over the same middle 8 KiB zeroed only the
requested range. The second volume retained its original disk incarnation
and open descriptor, and acknowledged a further synced write while the first
volume closed and reattached under a new disk incarnation. Normal Pool export
joined both clients and the mount owner. A fresh mount attached the volumes
in reverse order and verified all 128 MiB before a second clean export.
This covers mounted-owner concurrency, not simultaneous standalone owners
or a power cut. The [buffered truncate witness](../validation/fuse-truncate-recovery/README.md)
still returned `EIO` on the in-range write with the FUSE owner alive on the
same package. Log SHA-256: block `59a5fa1dc63b0942fd9abc16071cb8ac77c3e1fee037bef255c37af24dc620c8`, truncate `4cafd356e0989806ba3fbdeece2617623e8b20e98f56a73ee9647093efcc82a7`.

The same installed package passed the named ublk synchronous-write barrier
on Linux `7.0.0-44-generic`. The queue reported write-back caching and no
native FUA. Each of two aligned `O_DIRECT | O_DSYNC` writes completed two
Linux block flushes before returning. One overwrote an existing page; the
other filled a hole. The host killed QEMU after both writes returned, before
any explicit sync, close, or export. A fresh boot verified all 64 MiB,
including the untouched guard pages and remaining holes, and exported
cleanly. This checks the synchronous-write equivalent, not native FUA or
physical power loss. Log SHA-256:
`5adcc5828134325986406f826efdbab67d5ff362fad7ae2492ae12f87eb3eaed`.

On `tidefs/tidefs@598287a8`, an exact default installation on Linux
`7.0.0-44-generic` passed the local explicit-member and mixed FUSE/ublk
whole-VM cuts, with both mixed sync orders; ordinary FUSE recovered the
predecessor after a cut before its root receipt. Pending operations failed
with `ECONNABORTED` on FUSE and `EIO` on ublk after owner loss, without losing
acknowledged bytes. A damaged frame returned `EIO`. The same CLI passed
ext4 file and directory sync and exact reopen on ordinary named ublk. A
separate primary FUSE mount refused normal export with an open descriptor
(`EBUSY`), stayed writable, then exported and reopened with the exact next
write. CLI SHA-256:
`dbbe090caa62fc6aaad452918e21b940936f2ea3b60a680125ae42b99ba99be5`.
These are local guest and host-kernel results, not physical-drive power loss,
cluster qualification, or performance acceptance.

**Ordinary singleton resize under pressure.** The installed baseline
`570505e77` returned `ENOSPC` on a shrink but wrote 48 sectors to the one
16 MiB raw member first. `2f4088469` builds only the final boundary map in
memory and uses the existing Pool append plan to admit it with both roots
before writing. The plan leaves the ordinary commit reserve and sibling
claims untouched. No on-media format changed.

The exact default package at `b0b2b2640e917178f8562e6a540ac9e18efb8173`
(CLI SHA-256 `3a93716f2d17aabed660a7f0d45ff648d66d460965bd25767f56ead2467c95ab`)
passed `--mixed-resize-pressure` on Linux `7.0.0-44-generic`. After 640
synced ublk and 80 synced FUSE overwrites, the volume detached while the
FUSE owner stayed mounted. The same shrink returned `ENOSPC` without writing
any member sectors. Export was clean, and a fresh guest read the original
8 MiB disk geometry, all acknowledged bytes and holes, and the FUSE file
exactly. The same package passed `--ordinary-ublk-map` (including a guest cut
after radix growth, then shrink, regrowth and snapshot rollback) and
`--mixed-export`. Resize gate log SHA-256:
`0765c17e8b0eab69a97b0a013460e541211c5276b46848a700e759e731832651`.
[VolumeResizePublication](../proofs/local-root/VolumeResizePublication.v)
checks the abstract refusal, dependency selection, and boundary reads. This
does not cover online resize, clustered resize, or sustained allocation reuse.

The [ordinary named-volume geometry check](../validation/named-ublk-geometry/README.md)
passed on installed `0c780270` with Linux `7.0.0-44-generic`. With the block
device open, the live owner refused resize; the same disk incarnation still
exposed the same 64 MiB capacity and all three synced markers. After clean
detach, the next incarnation exposed precisely 1,052,672 bytes and end of
device. After regrowth, a third incarnation exposed precisely 4,194,304
bytes, with the retained marker and a zeroed removed tail. All three
exports closed cleanly. The checked `VolumeResize` and `VolumeRange` models
cover logical growth and hole reads, not kernel device lifecycle. Online
resize, discard, crash recovery of resize, and performance remain separate.

### Locking and concurrency follow-ups

The [source audit](design/locking-audit.md) and
[recommendation](design/locking-audit-recommendation.md) are complete. The
following work is open; this entry does not claim implementation from the
owners of mounted read progress, local durability or clustered block.

Idle reclaim planning no longer withdraws an attached child's parked
read. Actual reclaim handoff and checkpoint still withdraw the plan before
mutation. On the [local FUSE fixture](../validation/local-read-progress/README.md),
the fixed build completed the writer-first cold read in five of five
alternating trials. The serial comparison also passed those five trials;
the stall was intermittent. A focused regression reproduced the old
withdrawal during planning and verified that handoff still withdraws it.
The reverse stall order and same-inode replacement checks passed. This
fix does not extend the eligible read range or the FUSE session boundary.

1. **Independent cold selection landed for the first carrier.** On an
   admitted direct handle on a `noatime` child of a single-raw-member Pool,
   the request selects its range and verifies its receipts without waiting
   for a typed file writer's member barrier on the primary or a sibling
   dataset. The Pool retains up to two views on distinct attached datasets.
   Two detached reads can pin the same raw generation concurrently.
   Same-session dispatch and transformed or redundant members are still open.
2. **Dataset/range execution and progress.** Admit independent staged writes
   without the Pool owner held through member I/O. Preserve overlapping
   conflicts, ordered durability and exact reopen. Reserve service for small
   foreground work, stop, completion and reclaim under load; compare the real
   FUSE and named-ublk carriers separately.
3. **Cluster authority and parallelism.** Keep current custody until exact
   downstream fencing and durable retry/return are established. Narrow local
   conflicts within that authority and isolate control/recall from data waits.
   Treat cross-client POSIX advisory locking, uncertain publication and
   residual holder custody as separate acceptance cases, not a new range
   RPC on every write.

**Complete new-file preparation:** An ordinary FUSE close can encode an
admitted, complete multi-chunk new file smaller than 512 KiB without holding
the owner. Before placement it rechecks the exact buffer, base,
version and codec policy. Linux FUSE [held-encoder checks](../validation/local-write-preparation/README.md)
using the same instrumentation showed root fsync blocked on `f857bfa10` and
completed during the child close on the changed build. Both files matched
after export and reopen. Focused tests cover a superseding overlapping write
and truncation; Rocq checked `DetachedWritePreparation` and `PreparedMetadata`.
Placement and durability publication are still serialized. Larger worker
batches, overwrites of committed data and other ineligible shapes keep the
existing path. This is not a throughput or power-loss result.

**Standalone ublk status during a held member barrier.** `bb3215d23`
uses the same retryable `owner_busy` refusal as FUSE and keeps poisoned
locks fatal. In the Linux `7.0.0-44-generic` guest, installed `fdebfb889`
waited beyond two seconds in both text and JSON queries after a member
sync was held. The exact installed `a9dd6f9a57a9437c4a947475b8b3b5cd42e42656`
(CLI SHA-256 `e77387a5a2c9a547c7c53cad97766101630677b4a0abf27465aed72f3b3a8ce5`)
returned both refusals before release, with no capacity, topology or
fallback status. After the same flush completed, retry returned live
capacity and member topology. Written and guard bytes matched after
export and reattach. The mixed busy-export and exact cold-reopen gate
also passed. The [live status model](../proofs/local-root/LivePoolStatus.v)
distinguishes held and poisoned locks; those statements do not prove
Linux scheduling latency. Status gate log SHA-256:
`c5d14d01e4230cca78dd4c130abb3c43dabdb585c3345776c589d348d3c9ed2c`.

**Mounted status during ordinary debug-build writes:** capacity reads no
longer rescan the object index under the owner on every write. Investigation
of a Linux FUSE extraction found the mounted writer spending time in these
debug scans while `pool status` returned `owner_busy`. The read now uses the
existing exact index totals; the regression checks replayed values on the
primary and replica with both indexes held. A truly held owner still refuses
with `owner_busy`; no cached topology or client retry was added.

**Mounted status during a held owner:** on ordinary FUSE, `pool status`
returns a retryable `owner_busy` refusal when it cannot acquire the live
owner. It does not report cached counters or use offline labels. The
[held member test](../validation/local-read-progress/README.md) verified
text and JSON refused before release (both waited on `3ed91bcbe`), then
reported current topology, physical capacity, and FUSE counters on retry.
The nonzero-offset child read still completed during the held writer.
Neither status change alters stop or export completion.

**Bounded live FUSE catalog listing admission:** `dataset list` returns a
retryable `owner_busy` refusal when the mounted engine or Pool owner is held.
The [Linux FUSE regression](../validation/local-read-progress/README.md)
held the writer's actual member barrier. Text and JSON both refused without
rows; on `6cf012b09` both waited. Retry returned both mounted datasets and
current capacity. The cold child read still completed during the hold; both
files matched after reopen. Catalog mutation and offline listing are unchanged.

**Independent ready new-file closes:** one preparation credit is reserved
for the primary mount and one for attached mounts. An excess eligible close
waits without the Pool owner and rechecks its image after admission. In the
[two-encoder FUSE check](../validation/local-write-preparation/README.md),
the baseline `e098bb1f2` held the owner while encoding the second file. On the
changed build, current Pool status remained available, a third attached
close waited, and the primary file closed and synced before the paused child
was released. All tested files matched after reopen. This admits ready work
to the existing serialized publisher; it does not change placement order,
executor ownership, overwrite durability, or the root format.

**Independent sibling reads:** a typed file write, flush, or sync on an
attached dataset keeps another dataset's admitted read view. The
[sibling-writer FUSE case](../validation/local-read-progress/README.md)
returned exact bytes at offset 1 MiB while the writer's actual member
barrier was held; the baseline `d009ae8e0` waited. The reverse order also
overlapped. A rewrite in the reader's own dataset withdrew its view and
the old handle returned only replacement bytes. Global mutation and reclaim
withdrawal, raw leases, and member eligibility are unchanged.

**Explicit file sync:** the existing FUSE adapter uses detached preparation
through its pre-sync flush, before the final durability barrier. The
[mounted regression](../validation/local-write-preparation/README.md) held
the child encoder during both `fsync` and `fdatasync`. The root synced before
the child was released, neither child sync replied early, and both files
matched after reopen. No engine change was needed.

**Capacity observation preserves cold-read admission:** ordinary FUSE
`statvfs` and live `pool status` refresh accounting without withdrawing an
admitted read. The [Linux FUSE regression](../validation/local-read-progress/README.md)
returned exact bytes at offset 1 MiB during a later unrelated member barrier
after either capacity query; `b1df7eb0c` waited after both. Quota and capacity
reporting, busy refusal, and withdrawal on actual mutations are unchanged.

**Ordered preparation credit for mounted new-file closes:** admitted closes
take tickets within their lane and wait without the Pool owner. The
[Linux FUSE queue test](../validation/local-write-preparation/README.md)
paused an older waiter. A newer close passed on `7a80f02a5`; with tickets it
waited, while the primary synced independently. All files matched after
reopen. The two-image bound and existing Pool publisher are unchanged. A
queued close still needs the head of its own lane to make progress.

**Bounded ready-close progress across attached FUSE mounts:** two attached
new-file encoders can prepare concurrently, with one slot reserved for the
primary. In the [Linux FUSE regression](../validation/local-write-preparation/README.md),
the ready sibling synced while the first encoder was held; on `f3416e69d`
it waited. On the changed build, a third close waited without the Pool lock
and newer waiters did not overtake an older ticket. Reopen verified exact
bytes. Mounted ublk still has two separate slots and Pool publication remains
serialized.

**Bounded read views for two attached mounts:** the [Linux FUSE regression](../validation/local-read-progress/README.md)
returned exact bytes from two attached datasets, sequentially, while the
primary writer's member barrier was held. On `52e4b4c07` the second reader
waited. A rewrite withdrew only its own view: the original handle waited
and returned replacement bytes, and the other child still overlapped. There
is at most one view per dataset. Reclaim and other unscoped mutations
still withdraw both views.

**Bounded second cold FUSE file view per dataset:** up to two distinct
inodes on one attached dataset and three per Pool can retain open read views.
In the [Linux FUSE regression](../validation/local-read-progress/README.md),
both files and a sibling returned exact ranges during the held member
barrier; on `69358edb6` the second file waited. A rewrite withdrew both
views on the affected dataset, not the sibling's. Exact contents survived
reopen. An earlier candidate run also saw the first child wait, including
in a one-file control. That wait did not recur on the same binary or on
the final rebase; its cause remains open. The raw pin limit is unchanged.

**Concurrent detached raw reads:** in the [two-gate Linux FUSE regression](../validation/local-read-progress/README.md),
the second child returned its exact 1 MiB range while the first child's
payload read and the primary writer's member sync were both paused.
The baseline `59dcfc92b` waited. Owner-selected reads remain exclusive.
The raw generation cannot advance until the last detached pin leaves.
No append, on-disk format, or clustered authority change.

**Sparse new-file preparation:** the bounded detached path also accepts one
buffered extent ending at EOF after a leading hole. In the [Linux FUSE cut](../validation/local-write-preparation/README.md),
the root synced while the sparse child's encoder was held; on `fed25c4bb`
it waited. Both files reopened with exact bytes, and `SEEK_HOLE` and
`SEEK_DATA` confirmed the leading hole. The two credits, placement and
ordered publication are unchanged.

**Detached preparation for two sparse new-file extents:** the bounded FUSE
path accepts a whole-chunk prefix and a separate extent ending at EOF on
an empty predecessor. In the [Linux FUSE regression](../validation/local-write-preparation/README.md),
the root synced while the child encoded; on `d618e0b0e` it waited. Extents
sharing a chunk still took the guarded path. Reopen verified exact bytes
and the hole. Preparation credits and Pool publication order are unchanged.

**Detached assembly of a shared sparse new-file chunk:** the two-extent
path assembles both slices and the intervening zeros in one chunk outside
the Pool owner. In the [Linux FUSE regression](../validation/local-write-preparation/README.md),
the root synced while the child's shared chunk encoder was held; on
`bd6156b98` it waited. The unshared partial-prefix case stayed guarded.
Exact bytes survived reopen. Credits and Pool publication are unchanged.

**Bounded fragmented sparse new-file preparation:** FUSE prepares up to
four extents on an empty predecessor outside the Pool owner. The
[Linux FUSE regression](../validation/local-write-preparation/README.md)
held the encoder on a shared chunk. Root sync completed before release;
on `01bdace49` it waited. Five extents stayed guarded. Exact bytes and the
full-chunk hole survived reopen. Credits and publication order are unchanged.

**Detached complete FUSE overwrite encoding:** a bounded, same-size
overwrite supplied by one buffered extent can encode outside the Pool
owner. In the [Linux FUSE regression](../validation/local-write-preparation/README.md),
the root synced before the held child encoder was released; on `22b8da6f3`
it waited. Partial and zero-chunk overwrites stayed guarded. Reopen verified
exact bytes and that an allocated zero chunk still reported as data.
Placement, retirement, and durability order are unchanged.

**Detached aligned FUSE chunk overwrite encoding:** a bounded overwrite
of one complete aligned chunk can encode outside the Pool owner. In the
[Linux FUSE regression](../validation/local-write-preparation/README.md),
the root synced before the held child encoder was released; on `8cf2bba87`
it waited. Unaligned and zero-chunk overwrites stayed guarded. The updated
range, untouched prefix and suffix, and allocated zero chunk survived reopen.
Placement, retirement, and durability order are unchanged.

**Range-bounded FUSE overwrite preparation:** the detached one-chunk path
charges the dirty range rather than the file size. In the [Linux FUSE regression](../validation/local-write-preparation/README.md),
the root synced while the encoder for a 128 KiB overwrite at offset 512 KiB
in a 768 KiB file was held; on `58d756e90` it waited. The full 768 KiB overwrite
still waited. Reopen verified exact contents. Predecessor authentication,
placement and retirement stay under the Pool owner.

**Detached sparse aligned FUSE overwrites:** a same-size overwrite can
prepare up to four disjoint aligned extents outside the Pool owner within
the existing dirty-byte limit. In the [Linux FUSE regression](../validation/local-write-preparation/README.md),
the root synced while the encoder for the second extent was held; on
`b99b931e1` it waited. Partial and zero chunks still used guarded encoding.
The exact replacement bytes, untouched bytes, and intervening hole survived
reopen. Placement and durable publication are unchanged.

**Detached aligned zero-chunk FUSE overwrites:** bounded aligned zero
overwrites can encode outside the Pool owner. In the [Linux FUSE regression](../validation/local-write-preparation/README.md),
the root synced before the held child encoder was released; on `5b608147f`
it waited. Exact contents survived reopen: allocated zeros still reported as
data, and zeros written over a hole left it unallocated. Partial chunks
remain guarded. Placement, retirement, and sync order are unchanged.

**Detached short EOF-chunk FUSE overwrite:** same-size overwrites that
supply every byte of the final short chunk can encode outside the Pool
owner. In the [Linux FUSE regression](../validation/local-write-preparation/README.md),
the root synced while the child's 64 KiB tail encoder paused; on `a851cc9db`
it waited. An overwrite leaving old bytes in the last chunk still waited.
Exact bytes and file length survived reopen. Durability order is unchanged.

**Detached aligned FUSE append encoding:** a bounded `O_APPEND` write from
a chunk-aligned EOF can encode outside the Pool owner. In the [Linux FUSE regression](../validation/local-write-preparation/README.md),
the root synced before the held child encoder was released; on `ca82442f5`
it waited. An append sharing the old final chunk still waited. The exact
prefix and appended bytes survived reopen. EOF selection and publication
order are unchanged.

**Detached aligned sparse FUSE extension:** a bounded aligned extent beyond
a chunk-aligned EOF can encode outside the Pool owner without charging for
the intervening hole. In the [Linux FUSE regression](../validation/local-write-preparation/README.md),
the root synced while the encoder for a 64 KiB write at 2 MiB was paused;
on `d87767953` it waited. The short-predecessor control still waited. Exact
bytes and the hole survived reopen. Placement and publication are unchanged.

**Detached disjoint sparse FUSE extension:** up to four bounded, aligned
extents beyond a chunk-aligned EOF can encode outside the Pool owner. In the
[Linux FUSE regression](../validation/local-write-preparation/README.md),
the root synced while the encoder for the second extent was paused; on
`ffbea035d` it waited. Partial interior chunks and short predecessor tails
still waited. Both gaps stayed sparse after reopen. Publication is unchanged.

**Detached mixed FUSE overwrite and extension:** a bounded batch can encode
complete replacement chunks and a sparse extension outside the Pool owner
when the predecessor EOF is aligned. In the [Linux FUSE regression](../validation/local-write-preparation/README.md),
the root synced during the held extension encoder; on `eb85fc420` it
waited. Partial replacement still waited. Reopen verified the exact old and
new bytes and the hole. Publication is unchanged.

**Detached FUSE growth replacing a short predecessor tail:** a bounded
growth batch can encode outside the Pool owner when it supplies the entire
expanded tail chunk. In the [Linux FUSE regression](../validation/local-write-preparation/README.md),
the root synced while the tail encoder was paused; on `ea436b519` it waited.
Partial-tail growth and unaligned append still waited. Exact contents and
the intervening hole survived reopen. Publication is unchanged.

**Detached unaligned sparse FUSE suffix:** a bounded write starting inside
a wholly new chunk can encode outside the Pool owner. In the [Linux FUSE regression](../validation/local-write-preparation/README.md),
the root synced while the encoder for the 64 KiB suffix was paused; on
`159edb6b8` it waited. The zero-filled prefix counts toward the limit, and
the over-limit and partial-predecessor controls still waited. Exact contents
and the sparse gap survived reopen. Publication is unchanged.

**Detached shared new FUSE chunks:** up to four dirty extents can prepare
partially written new chunks outside the Pool owner. Each touched chunk
counts once, including zero fill. In the [Linux FUSE regression](../validation/local-write-preparation/README.md),
the root synced while the shared-chunk encoder was paused; on `a8cf0536a`
it waited. Partial predecessor and over-limit cases still waited. Reopen
verified the exact writes, intervening zeros, and leading hole.

**POSIX append preserves unrelated read views:** mounted `O_APPEND` selects
EOF and stages the write under one owner guard, without withdrawing another
dataset's view. In the [Linux FUSE regression](../validation/local-read-progress/README.md),
the child returned its exact cold range while either a primary or a sibling
append writer held member sync. Both cases waited on `9f59c4dfd`. The old
prefix and the appended bytes matched after reopen. Raw append allocation and
replay are unchanged.

**Bounded mounted ublk payload preparation:** one dirty volume leaf can
pack and hash up to 64 KiB outside the shared owner. In the [Linux 7.0 mixed-carrier test](../validation/mounted-volume-preparation/README.md),
FUSE `fsync` completed while the ublk hash was held; on `b95c4b0da` it
waited. The block `fsync` did not return early, and both carriers reopened
with exact bytes. Live capacity, predecessor validation and publication
stay under the owner. Larger requests and standalone or clustered exports
keep the guarded path.

**Independent preparation for two mounted block volumes:** two named ublk
attachments on one FUSE-owned Pool can each prepare one small dirty leaf.
With both hashes paused in the [mixed-carrier test](../validation/mounted-volume-preparation/README.md),
FUSE `fsync` completed; on `6739ae0b7` it waited. The later-ready volume
published while the earlier hash was still paused. Both volumes and the
FUSE file reopened byte-for-byte. The single Pool publisher, standalone
attachments and intents are unchanged.

**Mounted ublk preparation under saturation:** a third eligible flush
waits in FIFO order without holding the Pool lock. In the [Linux FUSE/ublk
regression](../validation/mounted-volume-preparation/README.md), FUSE synced
while the two active hashes and the queued flush were pending. On
`6cc0276b4` the third hash held the Pool lock and FUSE waited. After one
credit was released, the queued volume synced while the first hash was
still paused. All bytes matched after reopen. Ineligible flushes keep
the guarded path; no standalone, intent or on-disk change.

**Cold FUSE reads during a mounted ublk member barrier:** the small,
append-only singleton volume publication keeps admitted views of attached
filesystems. In the [Linux FUSE/ublk regression](../validation/mounted-volume-preparation/README.md),
the child returned its exact 1 MiB range at offset 1 MiB while ublk was
held at member sync. It waited on `3c5829cc8` and still waited on the larger,
guarded flush. The file and volume reopened byte-for-byte. The general
fallback and failures still withdraw views; placement, receipt selection,
and standalone ublk are unchanged.

**Cold FUSE reads during scoped mounted hole punch:** the
[Linux FUSE regression](../validation/local-read-progress/README.md) returned
the exact 1 MiB child range at offset 1 MiB during the sibling hole punch's
member barrier; on `50afd4eee` it waited. The punched file's old handle still
waited and returned zeros while the untouched sibling read completed. Reopen
verified exact bytes and the hole. Other fallocate modes are unchanged.

**Clean directory sync preserves cold FUSE reads:** after syncing the
reader's clean directory, the [Linux FUSE regression](../validation/local-read-progress/README.md)
returned exact bytes at offset 1 MiB during an unrelated member sync.
The baseline `5d5984314` waited. Dirty directory sync still withdraws
views before its commit, and a same-file rewrite still returns only the
replacement bytes. The namespace and file bytes matched after reopen.

**Clean attached FUSE file sync preserves read views:** after either `fsync`
or `fdatasync`, the [Linux FUSE regression](../validation/local-read-progress/README.md)
returned the exact 1 MiB child range at offset 1 MiB while an unrelated
writer's member barrier was held. On `df8e815b1` both cases waited. The
same-file rewrite still withdrew its view and returned replacement bytes;
its untouched sibling read completed. Reopen verified exact contents.

**Mounted ublk payload read without the Pool owner:** a clean read within
one authenticated span selects its mapping under the owner, then reads the
pinned singleton member without it. In the [Linux FUSE/ublk regression](../validation/mounted-volume-preparation/README.md),
FUSE `fsync` finished while the member payload read was held; on `18e0aa7c4`
it waited. A dirty read still held the owner and returned its pending
overwrite and the adjacent committed bytes. The file and volume reopened
byte-for-byte. Standalone and clustered exports are unchanged.

**Shared raw read pins for mounted ublk and FUSE:** a clean read of one
volume allocation uses one of the two existing shared pins. In the
[Linux FUSE/ublk regression](../validation/mounted-volume-preparation/README.md),
the cold child returned its exact 1 MiB range at offset 1 MiB while both
the block payload read and a separate FUSE member sync were held. The
baseline `5989beef8` waited. Both files and the volume reopened exactly.
Exclusive readers and the raw reuse fence are unchanged.

**Bounded two-leaf preparation on mounted ublk:** a 64 KiB write across
the 1 MiB leaf boundary can prepare outside the Pool owner. In the
[Linux FUSE/ublk regression](../validation/mounted-volume-preparation/README.md),
FUSE synced while the payload hash was held. On `4e2af157c` it waited; it
still waits with one more 4 KiB dirty block. Both carriers reopened with
exact bytes, including the volume's surrounding holes. The two credits,
live capacity and predecessor checks, and single publisher are unchanged.

**Bounded four-leaf preparation on mounted ublk:** up to four dirty leaves
can pack outside the Pool owner within the existing 64 KiB edit budget. In
the [Linux FUSE/ublk regression](../validation/mounted-volume-preparation/README.md),
FUSE synced during the held block hash; on `1ede178aa` it waited. The block
flush did not reply early. Five leaves at the same byte count and two leaves
over the byte limit still waited. Both carriers reopened with exact bytes.

**Mounted ublk dirty-map copy runs outside the Pool owner:** a write checks
its mapping and reserves capacity before releasing the owner. In the
[Linux FUSE/ublk regression](../validation/mounted-volume-preparation/README.md),
FUSE synced while a block write was held before the copy. On `4367c5893`
it waited. The write did not reply early; its exact bytes were readable
before block `fsync` and after reopen. A capacity refusal still leaves
earlier dirty bytes and sibling claims intact. Flush and replay are unchanged.

**Mounted ublk write planning in an already-dirty leaf:** writes up to 64 KiB
in one dirty leaf plan against the export's private map before taking the
Pool lock. In the [Linux FUSE/ublk regression](../validation/mounted-volume-preparation/README.md),
FUSE synced during the held leaf scan; on `1c50726a9` it waited. The write
did not reply early, and a fresh-leaf write still waited. Exact bytes were
verified before block flush and after reopen. Live fences and capacity
admission remain under the lock; a refused write preserves earlier edits
and sibling grants.

**Mounted ublk write planning across two dirty leaves:** a write of up to
64 KiB can plan both leaf edits before taking the Pool lock when both
private maps already exist. In the [Linux FUSE/ublk regression](../validation/mounted-volume-preparation/README.md),
FUSE synced during the held scan; on `9d5eeb948` it waited.
The write did not reply early. Exact bytes were verified
before flush and after reopen. One live admission covers both leaves;
capacity refusal preserves the old edits and sibling reservations.

**Mounted ublk write planning across a dirty and a fresh leaf:** a write of
up to 64 KiB can plan its dirty portion before taking the Pool lock. In the
[Linux FUSE/ublk regression](../validation/mounted-volume-preparation/README.md),
FUSE synced during the held dirty-leaf scan; on `78b3dc20e` and with both
leaves fresh it waited. The fresh map still verifies and both leaves reserve
capacity together before staging. Refusal preserves the earlier edit and
sibling reservations. Exact bytes were verified before flush and after
reopen. Discard and write-zeroes eligibility is unchanged.

**Mounted ublk discard and write-zeroes planning:** requests of up to
64 KiB scan the export's private map before taking the Pool lock when all
touched leaves are already dirty. In the [Linux FUSE/ublk regression](../validation/mounted-volume-preparation/README.md),
FUSE synced during the held scan for both `BLKDISCARD` and `BLKZEROOUT`;
on `aca18f8c3` and with a fresh leaf it waited. The requests did not reply
early. Exact cleared ranges and adjacent data were verified before flush
and after reopen. Live fences and capacity admission remain guarded.

**Taken — mixed-leaf mounted ublk discard and write-zeroes (snajpagent):**
move the already-dirty leaf scan before Pool entry when a bounded zero or
discard also touches a fresh leaf. Keep fresh-map authentication and the
combined reservation under the lock.

**Mounted ublk reads disjoint from pending edits:** in the
[Linux FUSE/ublk regression](../validation/mounted-volume-preparation/README.md),
FUSE synced during a held member read that stopped immediately before a
pending edit in the same allocation. On `3c5d08e11` it waited. The file
and volume reopened byte-for-byte.

**Mounted ublk read with one staged leading block:** a read of up to 64 KiB
can combine a leading pending write or zero with an unedited remainder
from one verified allocation in the same leaf. In the [Linux FUSE/ublk regression](../validation/mounted-volume-preparation/README.md),
FUSE synced while that allocation's read was held; on `8c350192f` it waited.
Cross-leaf dirty reads still waited. Direct reads and reopen verified exact
bytes.

**Mounted ublk read with one interior or trailing edit:** a read of up to
64 KiB within one authenticated allocation can apply one staged overwrite
or zero after payload I/O. In the [Linux FUSE/ublk regression](../validation/mounted-volume-preparation/README.md),
FUSE synced while the read was held; on `2533e7ba3` it waited. Dirty
cross-leaf reads still waited. Exact bytes were verified before flush and
after reopen.

**Mounted ublk read with two staged blocks:** a read of up to 64 KiB within
one authenticated allocation can apply two pending edits after payload I/O.
In the [Linux FUSE/ublk regression](../validation/mounted-volume-preparation/README.md),
FUSE synced during the held read of a range with a pending overwrite and
zero; on `40516bf6f` it waited. Three edits and dirty cross-leaf reads still
waited. Exact bytes were verified before flush and after reopen.

**Mounted ublk reads across two adjacent allocations:** an unedited read of
up to 64 KiB in one leaf verifies both allocations under one raw pin. In the
[Linux FUSE/ublk regression](../validation/mounted-volume-preparation/README.md),
FUSE synced while the second member read was held. On `9916df4e3` it waited.
Both carriers reopened byte-for-byte.

**Mounted ublk read across one sparse block:** an unedited read in one leaf
can release the Pool owner while it reads two verified allocations separated
by one hole block. In the [Linux FUSE/ublk regression](../validation/mounted-volume-preparation/README.md),
FUSE synced while the second member read was held; on `34f2c5f44` it waited.
Wider gaps and dirty overlaps still waited. Both carriers reopened exactly.

**Mounted ublk read across adjacent leaves:** an unedited read of up to
64 KiB can read one verified allocation on each side of a leaf boundary
without holding the Pool owner during payload I/O. In the [Linux FUSE/ublk regression](../validation/mounted-volume-preparation/README.md),
FUSE synced while the second member read was held; on `ebeadc588` it waited.
Dirty overlaps still waited. Direct reads and reopen verified exact bytes.
Receipt checks and pin lifetime are unchanged.

**Mounted ublk read across one sparse block at a leaf boundary:** two
verified allocations in adjacent leaves can now be read outside the Pool
owner with one zero block between them. The [Linux FUSE/ublk regression](../validation/mounted-volume-preparation/README.md)
let FUSE sync during the second payload read; on `22098bf5e` it waited.
Two-hole and dirty-overlap controls still waited. Direct reads and reopen
verified exact bytes. Receipt checks and the shared raw pin are unchanged.

**Cold FUSE reads during a clean mounted ublk flush:** retain read views
when the singleton raw member has no Store work beyond the barrier. In the
[Linux FUSE/ublk regression](../validation/mounted-volume-preparation/README.md),
the child read its exact nonzero-offset range while the barrier was held;
on `0eed6c4b5` it waited. An injected member `EIO` reached the block caller,
a fresh flush succeeded, and both carriers reopened with exact bytes.
Pending authority work and ineligible dirty flushes still withdraw views.

**Small mounted ublk writes detect zero blocks before Pool entry:** in the
[Linux FUSE/ublk regression](../validation/mounted-volume-preparation/README.md),
FUSE synced while a 64 KiB write was held at its zero scan. The baseline
`d0b4094c3` and the 68 KiB control waited. A committed block cleared to
zero, adjacent holes and new data all read back exactly before block `fsync`
and after reopen. Mapping checks and capacity admission still hold the Pool
lock.

### Local filesystem: repeat the source-tree gate

**Taken — session three, wide directory and multi-GiB mounted scale:** use
ordinary Linux FUSE on a fresh raw loop member. Measure 200,000 entries in
one directory plus at least 2 GiB of exact file data against same-host
OpenZFS with explicit sync. Exercise parallel unrelated lookups/listings
and recover acknowledged names and data after owner loss. Own the local
filesystem's directory representation, listing cursor and its lock scope;
leave archive extraction, mounted mutation admission, body allocation and
Pool-root publication with their current owners. Beating OpenZFS on the
same guarantees is the target, not a result.

The Linux loop baseline (`efdeb117e`) wrote and synced 2 GiB and then
acknowledged 122,880 consecutive entries. At 124,928 entries `fsyncdir`
returned `EIO`: a 4,247,588-byte directory object exceeded the 4,194,080-byte
payload limit with 5,874,130,944 bytes still reported available. OpenZFS 2.4.1
with `sync=standard` completed 200,000 entries and verified the files and data
after clean import. This was not a matched power cut.

The mounted RAM directory now uses sorted inline rows up to a 1 KiB encoded
body, then byte-bounded leaves under a counted, copy-on-write tree. It returns
to inline at 512 bytes so repeated boundary edits do not switch formats.
Numeric directory cookies still encode rank in the observed view; seeking
no longer walks past the earlier entries. In one same-guest run with 2 GiB,
122,880 wide entries and 8,192 side entries, exact wide listing took 144 ms
versus the former 366 ms (OpenZFS: 128 ms). Side lookup p95 during the scan
was 156 µs versus 509 µs (OpenZFS: 85 µs). Create plus directory sync still
took 55.6 s versus 59.0 s (OpenZFS: 3.8 s). TideFS reopened after the FUSE
owner was killed and verified every acknowledged name and byte. These are
single-run comparisons, not a performance acceptance result.

The disk representation now follows the counted namespace tree. Small
rows stay inline; large directories publish a root and immutable pages of
at most 4 KiB. An edited path stages new pages and keeps exact references
already present in the authenticated predecessor. The existing manifest
protects all selected pages, including pages still held by snapshots. The
ordinary foreground drain no longer scans that graph when its candidate
batch is empty; it still persists the queue and checks protection before
any deletion. There is no format-version bump or reader for the replaced
development encoding.

On Linux FUSE, 200,000 wide names, 8,192 unrelated names and all 2 GiB
matched on a fresh read-only mount after immediate writer `SIGKILL`.
Without the empty-drain short circuit, the paged build took 683 s for
namespace create plus explicit sync: a CPU profile placed the repeated
reading and hashing of retained file bodies under synchronous reclaim.
With the short circuit, namespace create plus sync took 122 s, exact wide
listing 227 ms, unrelated lookup p95 during that run 156 µs, and exact
2 GiB readback 14.3 s. Same-guest OpenZFS 2.4.1 took 6.1 s, 183 ms,
71 µs, and 4.7 s respectively. OpenZFS used a clean export/import, not a
matched durability cut. The single runs are not a performance pass.
Snapshot transfer/rollback exercises a changed paged directory and refuses
a stream missing a selected page. Rocq checks the abstract page selection,
ranks, predecessor preservation, and empty drain; it does not verify Rust
or Pool I/O.

Plain FUSE `READDIR` captures a validated handle, counted view and the
requested parent, then walks the page and replies outside the engine lock
and FUSE ingress loop. The Linux cookie is the only continuation cursor.
The worker retains at most one running and one queued page per mount;
additional requests run inline. `READDIRPLUS` still resolves attributes
and accounts for the kernel's delivered lookup references on ingress.

On the Linux raw-loop carrier, an interposer held the first plain
`READDIR` reply at `/dev/fuse`. An unrelated stat and mkdir on the same
mount completed before release; the old build blocked stat. A subsequent
cross-directory rename was followed by an exact 512-name listing using
48-byte `getdents64` calls, including both dot inodes, numeric cookies,
EOF and seek. Before the fix a nested `..` named the directory itself.
The held-reply test forced plain `READDIR` at negotiation; it is not a
`READDIRPLUS` performance or namespace mutation concurrency result.

**Taken — session three, mounted manifest construction:** remove the
per-inode content map and duplicate clean inode encoding inside filesystem
transaction staging. Keep the same canonical manifest bytes, predecessor
and receipt checks, and refusal to select incomplete metadata. No changes
to the prepared-successor interface, Runtime/Pool publication, or the disk
format. Compare mounted `fsyncdir` and exact owner-cut recovery on the
same 150,000 + 8,192 name and 1 GiB loop workload.

The manifest is still rebuilt as a whole at commit. `READDIRPLUS` needs
an ordering boundary before it can leave ingress. Unrelated directory
edits still need separate admission, and cross-directory rename must
lock both durable directories in one order and revalidate the move.
The full source-tree and equivalent-durability throughput and latency
gates remain open.

The unpublished raw intent candidate `10a7d9d1` recovered all 71,601 names
and the exact fsynced sentinel on a two-member, 2 GiB-per-member loop mirror.
It passed after FUSE owner `SIGKILL` and a second time after clean export and
read-only reopen. Creates took about 18 minutes, and the final directory
fsync took 33.17 s. Builds overlapped the test; this is recovery evidence,
not a matched timing or a physical power cut.

The unpublished `8b6b7de2` combines intent retirement and publication with
online raw checkpoint cleaning and bounded checksum workers. Its installed
FUSE CLI refused a corrupt selected checkpoint; after publishing a new one,
it reopened with the superseded descriptor damaged and recovered all 12
acknowledged MiB plus the fsynced tail. This is not a test of writable
recovery after a Pool-root replacement that lacks a receipt.

Committed filesystem metadata now uses one Pool placement-receipt selection
instead of two (`9295cfa`, `4ff21df`). On Linux 7.0.0-44, matched read-only
reopens of the same single-member image took 3.99–4.02 s before the change
and 3.79–3.82 s after it. The exact landed CLI reopened in 3.82 s after a
writer `SIGKILL` following explicit file and directory fsync. It verified
17,314 paths, modes, link targets and 88,510,127 file bytes, rejected a wrong
authentication key before mounting, and left the member unchanged. The Pool
regression also rejects receiptless bytes and keeps the existing replica
fallback. This measures a Linux source-tree subset, not a full-tree result,
a power cut, or OpenZFS parity.

Mounted idle reclaim now checks authenticated objects in slices and releases
the Pool owner between them. The completed protection set is scoped to the
filesystem and invalidated by a new Pool generation. No deletion uses an
incomplete set. Focused tests cover restart after root change, preservation
across two dataset handles and handoff refusal. An installed FUSE owner-cut
check passed. The manifest read itself and synchronous reclaim at commit,
pressure and export are not bounded by this change. The larger mounted latency
comparison remains in progress; this is not a measured parity result.

**Taken — session eight:** batch the placement work caused by ordinary
buffered FUSE close. Use the existing Pool immutable-object and transaction
boundaries so a burst of small closes does not require one device barrier per
file. Keep dirty data visible and ordered, surface writeback failures, and
preserve file/directory fsync and exact owner-cut recovery. This is the healthy
filesystem write path, not shared admission, full-member export, named-volume
flush, or physical reuse.

**Do not ship the singleton virtual-ring shortcut.** The Linux default
candidate `9bd0335d` used the same placement eligibility, selected target,
receipt, and member barrier as `01022d62`. In three alternating runs each
on Linux 6.8/ext4, fresh sparse 12 GiB members and the same warm 8,192-file
Linux 7.0 input, median extraction was 31.93 s on the baseline, 38.17 s on
the candidate and 0.97 s on OpenZFS 2.2.2 (`sync=standard`). Including
file and directory fsync, the runs took 80.16/31.89/39.59 s, 135.80/45.68/38.07 s,
and 1.85/4.49/1.38 s respectively. The overlap and large variation do not
establish a performance benefit or isolate a regression. The first and warm
exact byte medians were 8.44/9.07 s, 8.19/6.93 s and 3.72/1.38 s.

Every TideFS run checked 8,597 paths, 31,239,519 file bytes and one symlink
target twice after immediate owner kill following acknowledged fsyncs, and
once after clean export/reopen. OpenZFS checked the same input after clean
export/import rather than an owner failure. The candidate also passed both
mounted member refusal checks. The Rocq model checks that every position on
a nonempty singleton ring gives the same decision after eligibility; it does
not prove media behavior. No runtime change landed, and this does not qualify
the whole archive or physical power-loss recovery. Comparison log SHA-256:
`7fd56067680a2a6d8bbe8674730cbc0a9fecc24a61e684ca4fe18b96f52e7e02`.

**The OpenZFS reference does not flush on these ordinary closes.** Two
traced repeats used `sync=standard` on OpenZFS 2.2.2, the same Linux
6.8/ext4 guest, one fresh sparse 12 GiB member per run, and the same warm
8,192-file archive input. Each trace captured all 8,192 `zfs_close` calls
from `tar`. Extraction issued no `zil_commit`, backing-inode ext4 sync,
or guest-disk flush in either run. The explicit phase entered `zfs_fsync`
and `zil_commit` 8,597 times each and saw three backing-inode syncs and
three standalone guest disk flush issues per run. Both traces lost zero
records. Total times through explicit sync were 1.58 and 1.47 s. Each run
checked 8,597 paths, 31,239,519 bytes and one symlink target twice after
clean export/import, not after a crash. Log SHA-256:
`ed8bdc2db228908a7e6af117268e7c5835ad6ef6e720e06a12c8d336e9c71b25`.

This explains why the application-level comparison is not a matched
per-close durability benchmark: the OpenZFS reference defers the backing
flush beyond ordinary close on this workload; TideFS currently surfaces
its materialization and member-barrier errors on that close. The result
is not permission to move those errors to a later `fsync`. Preserve the
existing close and recovery checks while pursuing the performance target.

**Current default-package source diagnostic (session eight).** On installed
`57296bf2` and OpenZFS 2.2.2, three alternating pairs used the same warm
4,096-file Linux 7.0 input, stock `tar`, a fresh sparse 12 GiB member per arm
on the same ext4 backing filesystem, and explicit file and directory `fsync`.
Every arm verified 4,322 paths, the 18,318,872 file bytes and one symlink
target on both passes. TideFS killed the owner immediately after acknowledged
syncs (exit 137) and mounted fresh. OpenZFS used clean export/import with
`sync=standard`; the close and recovery boundaries are not equivalent.

Times through explicit sync were 99.27/16.46/16.24 s on TideFS and
0.990/0.764/0.685 s on OpenZFS. Median extraction was 13.56/0.466 s and
median byte verification was 3.03/1.59 s first, 3.30/0.555 s warm. Host
load varied; the first TideFS arm saw 25.8% guest CPU steal versus 2.6%
and 3.3% in the others. This is not a full-tree pass or proof of a speedup.
Log SHA-256: `8b7f80edba9eec170aad3fd3fce371b0c24c860c7962b93949f6ca9971d625ee`.

A separate lossless trace on the same installed package observed the
normal path after the Store's token check 25,191 times, but did not enter
the 1 ms admission sleep. Owner `fdatasync` calls overlapped 6.12 s of the
8.08 s spent in FUSE `FLUSH` inside `tar` closes. The traced run also
recovered the slice exactly twice. Leave admission policy unchanged.
Trace summary SHA-256:
`7c5a46b40436d0515fa3d8f0b60f942286b164630297556fd35a601e336ccee2`.

**A raw block member still flushes on serial closes.** Using the same
installed `0eed6c4b` on the same guest and the same 8,192-file archive
window, we alternated fresh ext4 file members with a dedicated virtual
block member. The extra 12 GiB virtual disk bypassed guest ext4 but stayed
on the same host ZFS pool with flushes enabled. Both block runs recorded
8,326 guest flush issues and successful completions during extraction,
and 34 of each during explicit sync, with no trace loss. The flush
requests occupied 6.45 and 7.16 s of the 28.24 and 35.92 s extracts. The
explicit phase took 8.33 and 75.34 s despite those same 34 guest flushes.
The device reported them complete in 0.019 and 0.027 s in aggregate; most
of the explicit phase was outside the measured flush requests.

The file controls took 463.88 and 80.39 s to extract, with 8,326 ext4
backing-inode syncs each. The first file run and both block runs checked
8,597 paths, 31,239,519 bytes and one symlink twice after acknowledged
file and directory fsyncs and immediate owner kill, and again after
clean reopen. The second file run reached the owner cut and verified
first-pass names and stats, but the campaign time limit interrupted
byte verification. The timings are too variable to attribute a speedup
or change the reference storage. The block trace establishes that
bypassing ext4 did not remove the close-path flushes. It is not a
power-loss test. Trace summary SHA-256:
`e876db52a62082771abe310d1822ffa35b59af665c9e98a7d1d7298226033683`.

**File `fsync` retires only the selected inode's page-cache mirrors.** Two
inode-scoped operations now use the dirty-page index under the existing
cache mutex. They leave active or failed writeback and governor refusal
unchanged. Lower storage barriers and mount-wide reconciliation are unchanged.

Separate traces of the exact parent and candidate, with no lost records,
observed all 1,088 file-sync callbacks in both builds. Whole-cache
rebuilds inside those calls fell from 2,176 to zero. On the parent,
those rebuilds occupied 5.03 of 9.59 s inside the measured file-sync
callbacks. Each trace observed one committed-root publication.

Six untraced default FUSE runs (parent `9ebfe93b`, candidate `2bc4eadf`,
order A/B B/A A/B) used the same Linux 6.8 guest and fresh 12 GiB
file-backed raw members. Each extracted 1,088 unique 4 KiB files, then
synced all files and both directories. Immediately after the last `fsync`,
the harness killed the mount owner. Both fresh-mount passes and a later
clean reopen matched all 1,090 paths, file modes and lengths, 4,456,448
file bytes and one symlink target. Both real mounted member fault tests
still surfaced `EIO` on the affected `close` and recovered prior
acknowledgements.

Parent file-sync times were 24.67, 96.39 and 98.76 s; candidate times were
20.86, 26.97 and 27.89 s. Medians were 204.76 and 72.31 s from extraction
through sync, but extraction alone varied from 45.33 to 121.72 s across
the six runs and warm exact readback varied from 2.07 to 42.18 s. This
does not isolate a wall-clock gain, explain the long stalls, or establish
Linux source-tree or OpenZFS acceptance.

The installed default from signed `d66b1e04` repeated the small trace with
1,088 file-sync callbacks, no whole-cache rebuilds, one root publication,
and no lost records. Both mounted member fault tests returned `EIO` on the
affected `close` and recovered the earlier acknowledgements on two passes.

The same build extracted the first 4,096 regular files of Linux 7.0 in
187.68 s, then synced all 4,096 files in 82.94 s and 226 directories
(including the mount root) in 5.33 s. After the immediate owner kill, a
fresh mount matched all 4,322 paths, modes and lengths, 18,318,872 file
bytes, and one symlink target on both passes. Names and stats took
35.92 and 6.71 s; exact byte passes took 95.46 and 39.80 s. A third pass
matched after clean export and reopen. This single run is not a matched
OpenZFS comparison or a full-archive pass. Installed CLI SHA-256:
`90bbc145588f7a088cfcab65c686deec4cbf8dbf579ef357ca20aa246b85a8ad`.
Archive SHA-256: `ef6de4ac123f5bdad259e442fa367d063348fae1bd6fd04620cc82f3d44cad30`.
Run log SHA-256: `ddba1814fe59891fe6ae3cb5d6f72085721933476712c84796b8aa2a2997d640`.

**Reproduce the exact source-tree owner cut from Git.** The checker’s
`sync-cut` mode checks the live FUSE mount, executable and held member
before syncing. A mismatched member or a failed sync leaves the owner
running; a successful cut is reported only after file and directory
syncs and the PIDFD signal. The mounted check on installed `d66b1e04`
refused the wrong member and a missing directory, and verified all 1,090
paths, 4,456,448 file bytes, and the symlink target twice after owner
loss. This is checker validation, not a TideFS runtime change, a timed
comparison, or power-loss evidence.

**The same 4,096-file prefix still misses OpenZFS on a replacement guest.**
Installed signed `91ca5cc3` and OpenZFS 2.2.2 ran in alternating order,
three times each, on Linux `6.8.0-147-generic`. Each arm used a fresh
sparse 12 GiB member file on the same ext4 filesystem and the same warmed
archive and explicit file/directory `fsync`s. OpenZFS used `sync=standard`,
compression off and atime off, with device flushes and checksums enabled.
TideFS used the default local FUSE mount. All six arms checked 4,322 names,
modes and sizes, 18,318,872 file bytes and the symlink target twice.

| Phase, seconds | TideFS runs (median) | OpenZFS runs (median) |
| --- | ---: | ---: |
| Extract and explicitly sync | 22.157 / 18.044 / 18.513 (18.513) | 0.727 / 0.664 / 0.728 (0.727) |
| Fresh mount | 1.721 / 1.497 / 1.512 (1.512) | 0.125 / 0.134 / 0.164 (0.134) |
| First exact pass | 5.077 / 3.871 / 4.713 (4.713) | 2.577 / 2.211 / 2.707 (2.577) |
| Warm exact pass | 5.402 / 3.798 / 4.647 (4.647) | 1.244 / 1.248 / 1.274 (1.248) |

TideFS recovered after immediate owner `SIGKILL` following the last
successful directory `fsync`; OpenZFS reopened after clean export. These
reopen times do not compare equivalent failures, and ordinary closes still
have different durability costs. This is diagnostic, not power-loss
validation, a causal speedup, or grounds to retry the full archive.

In a separate zero-loss trace of the same installed TideFS binary, the
4,096-file explicit sync loop spent 1.164 s in client `openat`, 1.775 s in
`fsync`, and 0.547 s in `close` out of 3.784 s. The guest scheduler saw the
client blocked for 3.011 s and runnable but off-CPU for 0.074 s. Traced
owner `fdatasync` and `fsync` occupied 0.061 thread-seconds during the loop;
they do not explain its wall time. This does not attribute the remainder
between FUSE dispatch, handler work, and return scheduling.

CLI SHA-256: `9a8eff55cfa284454290beaa7d3ccc1a82d7b32ef43be22f8643e62c9da85502`.
Run log SHA-256: `f2628f728625c572e02cab6fdd63a5b55b761e1770dfe0bc1a16c09ce5d0cc23`.
Trace summary SHA-256: `bac7762cec746d2398351a7163648548b410bfe4a8e26d4e9b79fb05cfb1ad91`.

**The gap persists with `fsync` before every close.** In six alternating
runs on the first 128 archive files, both filesystems used the same
writer, file `fsync` before each close, and deepest-first directory `fsync`.
The installed `91ca5cc3` and OpenZFS 2.2.2 took a median 41.333 s and
8.050 s, respectively, through those calls. TideFS ranged from 13.657 s
to 70.250 s and OpenZFS from 4.882 s to 10.362 s on the shared host. All
runs verified 135 paths and 631,857 bytes twice. TideFS lost its owner
immediately after the final directory sync; OpenZFS reopened after clean
export. This fixture has no symlink and is not the stock-tar workload.
The 4,096-file version of this diagnostic reached the 600 s limit in the
first TideFS arm before any final directory sync, cut, or OpenZFS arm.

A separate zero-loss trace on installed `b3920778` observed 2,253 backing
`fdatasync` calls through owner exit, including exactly 17 inside 127 of
128 file sync callbacks and 18 inside the remaining one. Each of 135
filesystem root publications used the separate canonical dependency and
checkpoint stages. This traces syscalls, not physical flushes. The slice
again recovered exactly on both passes after the owner kill.
Bracket log SHA-256:
`e1f79e548609eae39e6746bd6a826c1e269340f50c7109df1b331251c084905d`.
Newer trace summary SHA-256:
`6623cded40356385c114ee1e618976726c80bbca90a371ed31c3ab1ec4f8b7be`.

**Count both backing sync syscalls.** The earlier trace counted `fdatasync`
only. On the exact installed `1c70cded`, tracing the identified raw member
file descriptor captured 2,247 `fdatasync` and 933 `fsync` calls for the
same 128-file workload. Of the 128 file syncs, 127 issued 24 member sync
calls each and one issued 27. An independent trace with additional Store
probes reproduced those counts. The 933 full member syncs had no intervening
observed write to that member after its previous sync. The calls occur at
several stages, including before and after lower Store commit work. That
observation alone does not establish an interchangeable barrier: commit,
selector, reclaim, and accounting work still have to complete. These counts
are syscalls, not physical flushes. Both traced runs verified the exact
slice twice after owner kill and fresh mount. Trace summary SHA-256:
`3027b22fa2f9d2381259a80563980201010962e557cd45c2957b1c1ae5802a09`.

**Reuse the synchronous raw anchor append when accounting has no work.**
The bound append-only Store member keeps its initial barrier, anchor append
and selector order. The trailing member `fsync` can reuse the anchor's own
successful `fdatasync` only with the same frontier, settled selectors, no
replicas or sidecars, and no intervening accounting work. Buffered appends,
accounting errors still take the full barrier. The next entry describes
the separate single-record accounting case.

On installed builds from the same parent with the 128-file Linux source
slice, member `fsync` fell from 933 to 798; 2,247 `fdatasync` calls and the
write counts and byte totals were unchanged. Both traces and all six untraced
runs recovered exact names, attributes and bytes twice after owner kill.
Untraced pre-cut times were 19.99/12.75/19.86 s before and
37.06/29.61/5.48 s after. On the 1,024-file slice, times were 173.18/77.53 s
before and 160.64/57.92 s after, with both passes exact for all 1,064 entries,
6,195,882 bytes and the symlink. Neither size establishes a repeatable
wall-time gain; host load varied. This does not meet the OpenZFS target or
qualify the whole archive.

A mounted injection at the exact raw anchor's `fdatasync` still returned
`EIO` from file `fsync`. After immediate owner kill, the previously acknowledged
file was exact on both passes. This tests owner loss, not physical power loss.
[RawCommitAnchorSync.v](../proofs/local-root/RawCommitAnchorSync.v) checks
that reuse requires the exact sealed frontier with no later accounting work
and that append failure never qualifies; it assumes the member sync contract.
Trace summary SHA-256 before/after:
`ecedf98f4a233f99d440defda301b812103b5a0d2be5859e972ac67eefe1a4f9` /
`b77cbee650afb968649e108d63122d367bc494cc89eaf662013a2bd9fc0c185e`.

**Reuse one synchronous raw accounting append.**
After the raw commit anchor, one successful accounting record can cover the
trailing member `fsync`. Reuse requires the exact next append sequence on the
same bound member, with synchronous appends, settled selectors, and no
Store replicas or sidecars. A manifest append, accounting failure, or other
unsettled work keeps the original barrier. The accounting writer, retry
behavior, and next in-memory commit group are unchanged.

On the 128-file Linux source slice, member `fsync` calls fell from 798 to
671. The 2,247 `fdatasync` calls and all member write counts and bytes were
unchanged. Both traced runs and all six untraced runs recovered the exact
135 paths and 631,857 bytes on both passes after immediate owner kill.
Untraced times through file and directory fsync were 3.68/3.38/3.64 s
before and 3.63/3.55/4.25 s after. This is a reduction in barriers, not a
repeatable wall-time gain or OpenZFS parity.

The mounted fault forced `EIO` at the exact accounting record's `fdatasync`
and at the retained fallback. File `fsync` still returned `EIO`; both
fresh read passes recovered the previously acknowledged file after the
owner was killed. The integrated build repeated the fault and recovered
all 1,064 paths, 6,195,882 bytes and the symlink from the 1,024-file slice
after the acknowledged file and directory fsyncs. These are owner-loss
checks, not a power cut or whole-archive result.
[RawCommitAnchorSync.v](../proofs/local-root/RawCommitAnchorSync.v) checks
reuse under the exact sealed-prefix premise, not the Rust or member I/O.
Trace summary SHA-256 before/after:
`bfcbbfc81f90f1a009a796c1649e0d1ca61e7256e8f080cb0f8e042c6666a679` /
`7c5044efb6a4f686125a4ec8c020c9d4566045987ae4f339e5e8e779d0d67a06`.

**Do not use the bounded shared prepare for this mounted path yet.** An
unshipped draft called the existing raw-singleton shared prepare on all
135 filesystem root publications in the same 128-file diagnostic. Every
call fell back to serial publication; the trace still counted 2,247 member
`fdatasync` calls, including 17 per file sync except for one with 18. The
operator-visible recovery result was unchanged: both passes matched the
archive after the immediate owner kill. No timing improvement is claimed.

The raw member already had a pending reclaim queue update at 134 of the
135 eligibility checks. A separate trace found a raw queue update inside
filesystem persistence on 134 publications, and another in the space
accounting step of 127 file syncs. The remaining call failed the check for
an empty commit group. Do not remove either guard to put a canonical
receipt ahead of unresolved authority. An earlier small-queue indexing
experiment also regressed a mounted space-reuse test; this draft did not
change that layout. Stage trace summary SHA-256:
`8e49e45b016ba91684f8376b91af2100fff6a5daf1244297f93a96744f597d54`.

On installed `91ca5cc3`, a separate traced 4,096-file recovery run spent
0.020 s in inode-to-path lookup and 0.025 s resolving paths during a
4.633 s warm exact byte pass. Both passes again matched all paths, bytes,
and the symlink target after the owner kill. Avoiding that lookup alone
would not materially close the measured gap. Trace summary SHA-256:
`a1e8ea6cc74b8c929ecfbee503078f85bd3a078109db7315562878db4ae6e13b`.

**Keep adaptive Linux directory listing.** In an unshipped draft that
always uses `READDIRPLUS`, the warm stat pass went from 2,251 standalone
lookups to none. Each names pass used 579 plus requests instead of 227
plus and 280 plain requests. The six untraced arms on the 4,096-file
archive prefix recovered all 4,322 paths, 18,318,872 file bytes and the
symlink target twice after an immediate owner kill. Median first names
plus stat was 2.155 s on installed `a2944d57` versus 1.335 s in the draft;
the warm pass was 3.603 s versus 1.409 s. The first names-only scan of a
580-entry directory took a median 5.038 ms versus 23.183 ms. Host noise
was large and the draft did not improve extraction and sync. Do not
change the default or treat this as OpenZFS parity. Six-arm log SHA-256:
`926883a2a14966a1ffd65b0d0bb38d81eb4f6a4502ba725adbe8acd8fb95e5c8`.

**Preserve lookup lifetime for delivered directory-plus entries.** The
adapter now records references only for child rows in a delivered reply,
not dots, rows beyond the buffer, or an unsuccessful reply. `rmdir`
invalidates stale attributes. The held `O_PATH` directory on installed
`a2944d57` returned `ESTALE` after attribute-cache expiry; the installed
repair returned the same inode with zero links immediately after `rmdir`.
The 37 focused adapter tests passed, including mounted child-attribute
`EIO` and canceled/truncated replies. `DirectoryPage.v` checked the
emitted-prefix and refusal rules without axioms. The installed repair
also recovered the 4,096-file prefix twice after file and directory
`fsync` and an immediate owner kill. Adaptive listing and persistent
inode lifetime are unchanged. This is a correctness fix, not a
performance or full-source acceptance result.

**Keep both mounted close failure checks.** The
[fixture](../validation/mounted-close-member-write-failure/README.md) runs
on fresh file-backed raw members using the installed default FUSE mount.
A rejected member write must reach `close` as `EIO` without losing the live
bytes or failing the next independent close. A failed member barrier after
an actual append must reach `close` as `EIO` and require a reopen; file and
directory `fsync` on already-open descriptors must not acknowledge it. The
owner is killed, and two fresh-mount passes check the earlier acknowledged
bytes; the barrier test does not assume the unacknowledged target survives.
Both cases passed on the installed `bba7e001` package. This covers one failure
at a time, not grouped error attribution or physical power loss.

**A matched 32,768-file source window still misses OpenZFS.** The installed
`6d24f6b9` default mount and two bracketing OpenZFS runs used fresh sparse
12 GiB file members on the same host filesystem. All checked 34,582 paths,
239,782,833 file bytes, and eight symlink targets. TideFS matched twice after
an immediate owner kill following acknowledged file and directory `fsync`,
and again after clean export and reopen. OpenZFS used clean export/import,
not an abrupt cut. Both close-failure cases also passed on this exact build.

| Phase (seconds) | OpenZFS before | TideFS | OpenZFS after |
| --- | ---: | ---: | ---: |
| Extract and explicitly sync files and directories | 6.03 | 151.14 | 6.30 |
| First list + stat | 8.46 | 16.26 | 9.45 |
| First byte pass | 12.56 | 25.06 | 14.32 |
| Second list + stat | 6.89 | 12.21 | 6.80 |
| Second byte pass | 5.17 | 26.18 | 5.29 |

Serial extraction alone took 127.75 s on TideFS. Even removing the entire
post-extract sync phase would not close the gap. This is one matched
bracket, not a before/after speedup, whole-archive result, or physical
power-loss test. Keep the 600-second full-unpack gate. Log SHA-256:
`5044129998e2ed7b20aeab47ee65d6673ca631dcaa51a967d32392789e5322df`.

**Ready close groups exist on the ordinary mount.** An 840-file, 4 KiB
close-wave fixture separates previously accepted writes from their closes.
In all eight 32-client waves the ordinary daemon received 32 consecutive
`FLUSH` callbacks. A transport-only probe collected these into two ready
groups per wave (1+31 or 2+30), with a 32-request cap, no gather timer and
no crossing an intervening operation. Each one-client wave remained a
singleton. The probe still ran individual closes with the same placement
and reply path. Both exact passes after explicit file/directory fsync and
owner kill matched all 844 paths and 3,440,640 file bytes. This establishes
batch opportunity, not reduced barriers, preserved grouped error ownership,
or a speedup for serial extraction. The next step is to seal and verify
placements for eligible closes at the existing Pool boundary, then keep
per-close completion and commit ordering. Ready-group log SHA-256:
`bfa4a17a598b069abf28a1e41f485e1213540020e3399a68b125335176b204e9`.

**One verified placement seal can serve multiple ready closes.** The
unpublished `154f3bd4` prototype used the same mounted binary for a
control/candidate/candidate/control run on four fresh 256 MiB sparse ext4
members. Both arms drained ready `FLUSH` requests without a gather timer;
the candidate sealed eligible immutable content through the existing Pool
barrier before running the original individual close callbacks. Each close
verified its own exact data and retired its own overlay. The median time
from the first close start to the last reply in 32-client waves was
123.28 and 130.29 ms in the controls, versus 31.76 and 36.66 ms with the
shared seal. The controls varied more at other widths; do not generalize
a throughput multiplier.

A separate traced pair counted successful `fsync`/`fdatasync` calls by the
owner on its backing-member descriptor during those close intervals. All
eight 32-client waves went from 32 calls to two; the 64-client waves went
from 64 to three, four, or five. One-client waves stayed at one. All six
trials verified all 844 paths and 3,440,640 file bytes twice after explicit
file/directory fsync and immediate owner kill and a third time after clean
export/reopen. This tests healthy media, not power loss, serial extraction,
or production error handling. The prototype stops the trial on a group
seal error. Do not enable it until the close that owns a refusal receives
it without turning another independent close into a failure or accepting
uncertain persistence. Timing and member-sync summary SHA-256:
`29582f8fcb43af5f970777bf42cc7ca66dd8bb1c539db832c52c7891d9e17888` and
`f2261680efc3892c8451bd7a69cfa599a9b5f3e77284f74cbcf0d4b8eadcb5a6`.

**Reuse the verified whole-file cache through EOF.** On the default local
buffered mount, a warm page-sized read can stop at the cached file's exact
EOF. The whole inode's data generation must still match: extending a sparse
file can invalidate its old EOF without touching the read's byte range.
The cache budget, timestamp policy, kernel flags and cold verification are
unchanged. [CachedWholeFileRead](../proofs/local-root/CachedWholeFileRead.v)
checks the response and stale-generation refusal.

Two alternating installed pairs compared `7581af54` with candidate
`c9cd29e9`. On pass two over 32 reopened 173-byte files, backing-member
`pread64` calls fell from 197 to five in both pairs, with 32 FUSE reads
in each arm. The first pass still issued 192 member reads. Sparse growth,
truncate/regrow, `O_TRUNC`, and rename replacement with an open old handle
all returned exact bytes. On the 8,192-file archive window, second byte
passes were 5.62–5.80 s on the parent and 5.61–5.63 s on the candidate.
All four runs verified the window twice after file/directory fsync and an
immediate owner kill, and again after clean export and reopen. The candidate
also passed the mounted close-write failure regression. This removes extra
reads on cache hits, not the serial close bottleneck or the OpenZFS gap.

**Serial extraction waits on the Pool close barrier.** In an instrumented
repeat of the early 8,192-file Linux archive slice, extraction took 41.187 s.
Its 8,192 `FLUSH` callbacks occupied 26.091 s, including 18.212 s in the Pool
prepublication durability barrier. The same Pool calls spent 1.197 s on
append, 0.301 s closing the append tail, and 0.681 s loading and verifying
readback. The measured file predecessor reads took 0.101 s. These phases
are within the callback time, not additional to it. File and directory
fsync completed at 48.676 s from extraction start. Both exact post-kill
passes and a third clean-reopen pass matched all 8,597 paths, file bytes,
and the symlink. This is diagnostic timing, not a speedup or an OpenZFS
comparison. Reducing predecessor reads or gathering only concurrent closes
cannot remove the serial wait. Serial close phase-log SHA-256: `32d5d97712087379ebed8a4a1f514ed8d888e70dc1b0afd87da24ea8c127c4ca`.

**One serial close still reaches the guest disk.** The installed default
`0eed6c4b` on Linux 6.8/ext4 extracted the first 8,192 Linux 7.0 files onto a
fresh sparse 12 GiB member. Kernel tracing of the backing inode saw 8,282
`fdatasync` and 44 `fsync` calls during extraction, and 22 and 12 during
the entire explicit sync phase. Every traced member call had a standalone
flush issue to the guest disk within its interval. The whole-disk trace
included 8,336 flush issues during extraction and 35 during explicit
sync, including unrelated disk work. No trace events were lost. This is
observed guest I/O, not confirmation of physical-media completion.

The extraction spent 19.26 of 38.32 s inside those backing-inode calls.
Four separate small-file probes each traced one Pool prepublication
barrier at dirty close and no member sync on a repeat clean `fsync`.
The archive took 46.59 s through file and directory fsyncs with kernel
tracing, and 51.37 s in a separate untraced control. Both runs verified
all 8,597 paths and 31,239,519 bytes twice after an immediate owner kill
following the final directory fsync and again after clean export/reopen.
These are diagnostics, not a speedup or a matched OpenZFS result. Moving
or removing only final explicit barriers cannot remove the per-close cost;
retain append and barrier failure reporting on the same close.

Kernel trace SHA-256:
`7a68d260b2c7e1807399cdebd55832b65645c6390dc234ffd0f88bc7692dcf78`.
Installed CLI SHA-256:
`4a2a56b4f3ce5e80aebf57e9f9c8f9a0da1a2317063876339b9d2e56ef3fcf17`.

**Do not speculate on the last write to hide the serial close barrier.**
Three instrumented Linux FUSE runs extracted the same 512 small files on
fresh single-member images. Each run found 511 close intervals with one
logged member sync. The median time from the final WRITE reply to entry
into FLUSH was 3.5–4.0 ms; the median sync was 7.7–8.2 ms. The gap was at
least as long as that close's sync in 123–128 of the 511 intervals.
Even assuming an immediate start and no new contention, summing the
smaller of the gap and sync for each pair accounted for only 9.2–10.4%
of extraction time. This is diagnostic arithmetic, not a measured
speedup. All runs preserved exact names, modes and bytes after explicit
file and directory fsync, owner loss, and clean reopen. Keep close-time
error reporting and the existing barrier; do not add a per-write worker
or a second payload copy on this evidence. No runtime change.

**Retire Pool payload claims with verified write buffers.** Grouped writeback
kept reservations after retiring its overlays, withholding usable capacity
from the next write. The same finalization step now releases each verified
buffer and its claim. The regression reproduces the leak before the fix,
keeps exact claims and readable overlays on `ENOSPC`, then verifies the retry,
claim release before root selection, and exact bytes after sync and reopen.
The [model](../proofs/local-root/BoundedContentSeal.v) checks that refusal leaves
all claims intact and successful retirement releases only those versions.
The installed 4,096-file crash check verified both exact read passes and clean
reopen. This fixes credit ownership, not the serial close barrier.

**Not pursued — a range-synchronous write per close.** On the same Linux
6.8/ext4 guest, 1,024 small sequential appends per run took 1.37, 1.21,
1.24 and 1.11 s in `pwrite` + `fdatasync`, `RWF_DSYNC`, `RWF_DSYNC`,
`pwrite` + `fdatasync` order on fresh sparse files. Preallocated files took
1.18, 1.21, 1.39 and 1.38 s in the same order. All eight reopens matched
7,319,040 bytes. This storage-only comparison has no selector, receipt or
power-cut coverage; the advantage did not repeat. Do not replace the
existing Pool barrier with a range write on this evidence.

**Where the small-file placement batch spends time.** On a QA-only build
from `d688dc0d`, every 67th eligible one-member data batch timed placement,
append, the existing member barrier, and strict readback separately. All 488
sampled completed batches had one new leaf and one new immutable parent. The
member barrier took 0.719 of 0.884 sampled seconds (81%), with a 1.265 ms
median and 3.162 ms p95. Record preparation took 0.066 s; loading and decoding
the written span and comparing the exact payload and receipt took 0.043 s
combined. These figures cover only the sampled batch, not the whole unpack,
and the member barrier includes any selector work and I/O wait on that path.

The 32,768-file run took 202.79 s through file and directory fsyncs. The
name, metadata, byte and symlink oracle matched on both passes after the
immediate owner kill and again after clean export and reopen. The timing
probe does not change the default product. Reducing checks or wait time
for the next close would not fix serial extraction: one tar process cannot
submit its next close while the current close waits. Keep the existing
failure boundary.

**Callback costs change with archive size.** A second QA-only measurement
on the installed default FUSE path started from `5a7ce387`. It timed request
dispatch without changing the filesystem. On a 4,096-file slice, FLUSH took
9.77 of the 15.68 s extract and WRITE took 1.83 s. On the 32,768-file slice,
dispatch occupied 144.99 of the 165.15 s extract. FLUSH took 58.12 s across
32,770 callbacks (1.64 ms median). WRITE took 68.48 s across 71,234 callbacks
(0.125 ms median); 15 calls each above 100 ms accounted for 58.58 s. A single
UNLINK took 9.21 s during extraction; one FSYNCDIR took 8.95 s during the
9.60 s directory sync phase. These costs do not overlap within dispatch.

Both slices matched the full slice oracle twice after immediate owner kill
and again after clean export and reopen. These QA timings are not a build
comparison. A faster ordinary write will not remove the slow tail, and
eliminating it would not remove per-close placement barriers. Retain the
600-second full-unpack gate.

**Foreground stalls divided between root preparation and reclaim.** On an
installed QA build based on `1938c761`, the same 15 slow WRITE callbacks spent
28.89 s in foreground reclaim and 28.48 s preparing and publishing their
roots, including 18.10 s inside the Pool metadata batch. The 9.13 s UNLINK
spent 5.17 s reclaiming and 3.83 s preparing and publishing its root. The
9.02 s FSYNCDIR spent 5.31 s reclaiming and 3.62 s on its root. Nested times
are not additive. This measurement is independent of the earlier callback
trace and does not change policy or move work off the fsync path.

A second QA build based on `5dbc782f` measured the 17 foreground metadata
batches on the same 32,768-file slice. They staged 347,904 new metadata
objects and their placement receipts, with 174,534,737 logical payload bytes.
Record staging took 15.12 of 22.22 s; placement planning took 2.29 s and the
member barrier took 0.57 s. Startup and export are not included. The 4,096-
and 32,768-file oracles matched twice after immediate owner kill and again
after clean export and reopen on both QA builds. These are measurements,
not product speedups.

**Mounted filesystem commits retain unchanged extent maps.** A new root
can carry the preceding authenticated reference only when the dataset,
inode, birth transaction and full serialized map match. Changes stage a
new immutable object and follow the existing Pool sync and receipt readback
before root selection. Reopen validates the reference and contents; retained
snapshot roots continue to protect their objects from reclaim. The
[model](../proofs/local-root/ImmutableExtentMapRetention.v) checks reference
identity and reachability in the abstract, not the Rust or media path.

**Release blocker — filesystem root format.** `bb557734` adds a version
8 filesystem root and retains v6/v7 compatibility, contrary to the [README
rule for pre-release on-disk changes](../README.md#on-disk-changes-before-the-first-release).
Keep extent-map reuse, but cut over all active writers and readers to one
layout at the existing version. Include recovery, snapshots, changed-record
receive and any other root consumers. Reject stale layouts rather than
adding a migration for disposable development data. The observations below
are historical evidence, not upgrade instructions.

The filesystem root keeps one authenticated layout at the existing format
version. Manifest paging and immutable extent-map reuse remain; readers do
not reopen media from the superseded development layouts. Earlier `v6`,
`v7`, and `v8` development evidence below refers to those older binaries,
not compatibility in the current reader. Create fresh media for this cutover.

The locked package from the patch-equivalent `tidefs/tidefs@55b680cb`
candidate passed installed Linux FUSE recovery: 24 exact sparse files,
snapshot rollback after owner loss, clean reopens, and no byte change when
read-only import refused either old `v6` or old `v8` media. The same package
passed overlapping member refusal, adjacent controls, both interrupted
mirror rebuilds, mixed FUSE/ublk guest cuts, and named ublk volume-map reopen
and restore. These are VM cuts on one physical host. The separately modeled
selection assumes authenticated root identity and validated dependencies;
it does not prove the implementation or storage durability.

- Installed CLI SHA-256: `fd3f7dfcea0848e587e9d7a91f5467a9a26cc6064f5103ab0180912facfe3d57`.
- Local recovery log SHA-256: `750d6622f34fad97ee7221b3dce92737b7d3feaa621ff0eb76825f35c3a35ed6`.
- Mixed carrier sequence SHA-256: `f88d63495a2475a50da396902c50f5e4408c543436228772a3d6c00eef60e5a4`.

**Installed checks on the landed root format.** The default Nix package from
`tidefs/tidefs@960d26d4` recovered all 24 sparse files and restored their
snapshot. Both superseded layouts were refused without changing either
image. Overlap admission, interrupted rebuild, mixed FUSE/ublk guest cuts,
and the named ublk volume-map resize and restore passed on that package.

On Linux `7.0.0-44-generic`, independent voter VMs recovered the committed
FUSE rename after the leader was cut. When the leader was cut before its
TLS reply reached FUSE, retry and handback also passed. All three reopened
members showed exactly one committed rename in each run. Separately, the
clustered ublk holder read all 1,024 expected blocks after all three voter
VMs restarted. These cuts do not qualify physical power loss, sustained
performance, or later changes on `master`.

- Installed CLI SHA-256: `b2dbe7948d137c804bfd5adec45dc5ce2fc7d812b38b8ba63019fe704cb8e31e`.
- Installed local recovery SHA-256: `750d6622f34fad97ee7221b3dce92737b7d3feaa621ff0eb76825f35c3a35ed6`.
- Mixed guest cut SHA-256: `b99a92eb95c49637ba45616d2ac6f30ca647b2f18ca33d9421a536bedae292ca`.
- Cluster gate SHA-256: `c1223b8bd83824edb95dda3fea5f42cbabe4bb78a6fa5b9f1845fd8865d9e17c`.

The older changed-record receive tests are not end-to-end replication
qualification: implicit holes within EOF need a real sparse receive check,
and canonical reopen still needs separate coverage.

The installed `24efed1d` baseline and `b26694d9` candidate ran in baseline,
candidate, candidate, baseline order on equal fresh 12 GiB sparse ext4
members with the same warm 32,768-file tar. Extract through all file and
directory fsyncs took 264.51, 234.90, 154.70 and 270.44 s. After immediate
owner kill, fresh mount took 33.24, 15.08, 13.24 and 30.34 s. Both exact
read passes and a third after clean export/reopen checked all 34,582 paths,
239,782,833 file bytes and eight symlink targets in every arm. Extraction
wall time varied substantially; the repeat supports a remount improvement,
not an exact throughput multiplier. This is not the full archive, a power
cut, or a new OpenZFS bracket. The full-unpack gate remains at 600 s; per-close
barriers and foreground reclaim remain separate work.

The signed historical `bb557734` package took 173.13 s through all fsyncs
and 13.49 s to remount after the immediate kill on the same 32,768-file
slice. Both exact post-kill reads matched (25.98 and 26.31 s). Clean reopen
also matched, but its third read took 165.50 s. That outlier has no confirmed
cause. This run predates the in-place format correction and does not qualify
current format compatibility or a full-archive run.

**The gap persists outside the archive prefix.** Installed `26cb010b` and
OpenZFS used fresh 12 GiB sparse members on the same ext4 guest, warmed inputs,
cache flushes enabled, and explicit fsync of every file and directory. Each
8,192-file slice ran OpenZFS, TideFS, OpenZFS. Ordinals count regular files from
zero; each slice preserves archive order and adds required ancestor directories.

| First file ordinal | File bytes | Symlinks | TideFS extract + fsync | OpenZFS before / after | TideFS exact read 1 / 2 |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 0 | 31,239,519 | 1 | 32.96 s | 1.48 / 1.34 s | 5.77 / 5.47 s |
| 42,373 | 116,718,487 | 0 | 35.79 s | 1.77 / 1.80 s | 6.54 / 6.61 s |
| 84,747 | 70,011,529 | 57 | 32.51 s | 1.60 / 1.58 s | 5.97 / 5.90 s |

Every path, mode, byte and symlink target matched. TideFS verified twice after
immediate owner kill and again after clean export/reopen. OpenZFS verified
after clean export/import; those times are not crash recovery comparisons.
These fresh-member slices sample byte and namespace shape, not accumulated
metadata and reclaim cost. Do not extrapolate them past the 600-second
full-archive guard.

A repeat on the default installed package from `master` revision `45868339`
used the same input tarballs and fresh-member OpenZFS/TideFS/OpenZFS order:

| First file ordinal | TideFS extract + fsync | OpenZFS before / after | TideFS exact read 1 / 2 |
| ---: | ---: | ---: | ---: |
| 0 | 30.15 s | 1.33 / 1.34 s | 6.11 / 5.36 s |
| 42,373 | 37.36 s | 1.77 / 1.72 s | 6.84 / 6.50 s |
| 84,747 | 35.84 s | 1.59 / 1.60 s | 6.11 / 6.47 s |

All names, stat values checked by the oracle, regular-file bytes, and exact
symlink targets matched. The test killed the TideFS owner immediately after
fsyncing all files and directories. Remount took 3.06 / 3.82 / 3.32 s. The two
verification passes and a third after clean export/reopen all matched. OpenZFS
used clean export/import, not an owner crash. TideFS took 21.05 to 22.59 times
as long through fsync. The repeat shows no consistent improvement across
windows and does not qualify a full run. Summary SHA-256:
`ce3955b69f4384917f5bb8dc0caaa52fec35d293332d17c5acc6b92d4cbc794f`.

The mixed slice tested that accumulated cost on one fresh member. It kept
regular-file ordinal ranges `[0,8192)`, `[30720,55296)` and `[76555,92939)`
in original order: 49,152 files, 52,686 paths, 74 symlinks, and 1,076,241,224
file bytes. The same installed `26cb010b` took 485.18 s to extract and
532.20 s through all fsyncs, versus 20.93 and 31.04 s through all fsyncs in
the two surrounding OpenZFS runs. TideFS remounted in 26.46 s after the
immediate owner kill. Both complete verification passes matched, with byte
reads of 45.64 and 47.04 s; the clean reopen also matched (78.08 s read).
OpenZFS byte reads were 45.46 / 16.07 s and 29.10 / 11.42 s after clean
export/import. The larger run takes much longer per file than the isolated
8,192-file slices. The sizes and namespace shapes also differ, so that
comparison does not attribute the excess to a single layer. It does rule
out launching a full archive on the small-slice estimates.

**Where the mixed-slice extraction time goes.** An instrumented build of
`26cb010b` took 519.01 s to extract the same 49,152 files and 571.89 s through
all fsyncs. It matched all 52,686 paths, link targets, and file bytes on two
passes after immediate owner kill and a third after clean reopen. This is
phase attribution, not a new uninstrumented performance comparison.

The 24 instrumented commit callbacks during extraction spent 167.68 s in
foreground reclaim, 32.80 s in root selection, and 6.75 s staging extents.
The six commits with callbacks starting in the first minute spent 2.73 s
in reclaim and 3.27 s in selection combined; a late commit spent 16.38 s
in reclaim versus 2.07 s in selection by itself. A separate set of close
(`FLUSH`) callbacks occupied 165.42 s, including 9.12 s in callbacks of at
least 100 ms. That is time in callbacks, not solely physical barrier time.
Timers nested under a callback are not additional time. Check protection,
queue persistence, and retirements separately before changing reclaim.
Batching already-pending closes is separate work and cannot remove a series
of dependent closes from a single client. The full-unpack gate still applies.
Phase summary SHA-256:
`1d6ae6642249a017f5844551120d12c8cf5fc5a908cd253d90b3d91ec049d9c4`.

A second instrumented run separated protection from queue maintenance. Of
153.58 s spent in foreground reclaim during the mixed extraction, 152.24 s
(99.1%) were in committed-root protection. Queue persistence before and
after the drain took 1.18 s combined, and removal from the in-memory queue
took 0.08 s. The late protection calls alone exceeded 12 s. Both exact
post-kill passes and the clean reopen matched the same oracle. This run
separates protection from queue work; it does not yet separate manifest
I/O, strict object reads, or receipt-evidence cache churn within protection.
Keep protection work with session three; optimizing queue encoding or tree
removal would not address the measured delay. Phase summary SHA-256:
`134d5225e573f583954ea24a2861298ba434ffb9c975bb3e345584b47e1c11b3`.

**Mounted reclaim reuses exact checked edges on raw mirrors.** In
`tidefs/tidefs@359732bb`, eligible two-member Pools no longer reread every
unchanged metadata object and content chunk at each rotating handoff.
The protection walk still authenticates the selected and retained roots
and enumerates their entries. A hit requires both members' unchanged
payload and receipt records; changes, absent copies, pending deletions,
and lifecycle transitions do not permit reuse. The fallback-root path and
cold recovery remain strict. The [model](../proofs/local-root/PublishedMetadataProtection.v)
checks the cache rule, not the Rust implementation or media durability.

On Linux `7.0.0-44-generic`, a paired baseline/candidate/candidate/baseline
run on fresh 768 MiB loop members took 6.40 / 4.83 / 4.95 / 6.31 s for
1,920 creates and 600 unlinks with intermediate file barriers. Each arm
then published a final snapshot, killed the mount owner, and verified all
1,320 live files and bytes from the held snapshot after cold read-only
reopen. The rebased candidate also verified recovery on one and two loop
members. This is not the pinned copy chain, full archive, the OpenZFS gate,
or a physical power cut. Session four owns the pinned copy-chain recheck.
Paired log SHA-256: `8284d294681859f3bfe41b84b1349ef2d8ab75ec2cf798476ac2502a6d379d34`.

**Backing-file allocation did not explain the gap.** The same unmodified
`77ef2720` build ran the 16,384-file slice on fresh, equal-size 2 GiB ext4
files. Each member was either sparse or reserved with `fallocate` and
verified by allocated block count before Pool creation. Application and
member durability settings did not change. In sparse, preallocated,
preallocated, sparse order, extract through all fsyncs took 68.37, 66.66,
68.90, and 67.27 s. The advantage reversed; do not require host
preallocation as a performance fix. All four runs recovered the complete
17,314-path oracle after immediate owner kill, including 88,510,127 file
bytes and five symlink targets on both passes and again after clean reopen.

The raw write batch already includes its final zero scan header. A
successful coalesced write of that exact header no longer writes it a second
time. The member still reads the header back, takes the same storage barrier,
and verifies the payload and receipt records. Empty batches and retries
without a successful coalesced write still explicitly write the header.

On the 4,096-file Linux archive slice, extraction used 8,237 member writes
before and 4,139 after, with the same 105,767 reads, 4,133 `fdatasync` and 20
`fsync` calls. Both traced and both untraced runs verified all 4,322 paths
and 18,318,872 bytes twice after an immediate owner kill at the acknowledged
file and directory fsync boundary, and again after clean export and reopen.
The untraced extract-plus-fsync pair took 22.61 s and
15.72 s. The traced extraction took
87.99 s and 88.47 s;
this establishes less write work, not a repeatable extraction speedup or a
reduction in syncs. The 600-second full-unpack cutoff remains.

Mounted filesystem publication reuses the authenticated predecessor index
when checking staged metadata and shares one successor index between
write-ID discovery and superseded-key detection. This removes two temporary
sets per transaction without changing which bytes are authenticated, staged,
made durable, or read back. The proof covers exact entry membership for
unique keys. Tests reject a matching key with a different role or checksum
and still reject missing or damaged staged data.

The 16,384-file installed pair took 121.91 s on the baseline and 116.40 s
on the candidate including explicit file and directory syncs. Both arms
recovered 17,314 paths, 88,510,127 file bytes, and five symlink targets on
both passes after immediate owner kill, and again after clean export and
reopen. This is not a repeatable wall-time gain or an OpenZFS comparison.

The default package from signed `638d9d8` passed the same 16,384-file
gate independently. Extraction and explicit syncs took 114.63 s. A fresh
owner verified both passes after the immediate kill and a third after clean
export and reopen. Eight focused persistence tests passed. Installed CLI
SHA-256 `599f61bdd37128a4a453a01955acb0cfb082ada3ef329f98a40f0fad4af81c35`.
The full unpack remains gated at ten minutes.

**Not shipped — borrowing the complete single-chunk writeback patch.**
Candidate `f4f900d2` encoded an already-accepted offset-zero patch directly
for an empty chunked predecessor. It kept the strict predecessor check,
placement and receipt generation, member barrier, and readback. The model
proved the same bytes and hole decision under those assumptions. Six
focused tests passed, including refusal of a receiptless predecessor.

On the 16,384-file archive slice, extraction through all file and directory
fsyncs took 112.40 s on `1a394485` versus 81.87 s on the candidate, then
77.18 s on the candidate versus 70.40 s on the baseline. All four runs
recovered 17,314 paths, five symlink targets and 88,510,127 file bytes on
both fresh-mount passes after immediate owner kill and a third after clean
export and reopen. The timing advantage did not repeat with the order
reversed. Keep the existing serial close path; this result does not cover
session three's separate work on avoiding old payload reads for fully
covered, previously allocated chunks.

**Deferred — dense small-file content:** do not enable the legacy inline
encoding for normal mounted writes. It removes one chunk and receipt on the
first close of a dense file (11,163 of 16,384 files in the slice), but extending
that file into a later sparse chunk would recopy and rewrite the immutable
prefix that the chunked layout retains. The inline layout also lacks mounted
replicated repair reconciliation. A replacement must retain dense prefixes
without copying and retain strict placement/repair authority. No writer change
shipped.

**Not shipped — borrowing clean manifest spans.** Candidate `8d286ca`
appended clean content directly from the authenticated predecessor instead of
allocating a vector per clean inode. It reused the checked inode checksum and
retained strict dirty-content reads across transaction-ID retries. The layout,
ordered entries, staged verification and barriers did not change. Rocq checked
ordered span selection and refusal of the wrong terminator. All four 16,384-file
runs recovered after the final file and directory fsyncs and immediate owner
kill: two exact passes over 17,314 paths, 88,510,127 file bytes and five symlink
targets, plus a third after clean export and reopen. Extract plus sync was
89.24 s on `4718071` versus 104.27 s on the candidate, then 89.47 s on the
candidate versus 84.89 s on the baseline. This did not earn a production change.
The candidate still scans the complete namespace and rewrites the manifest.

**Refreshed 32,768-file acceptance profile.** The installed default CLI
from master `6889fcc`, which includes `8530f6c` and `424387e`, acknowledged
32,768 file and 1,807 directory fsyncs before immediate owner kill. A fresh
mount checked all 34,582 paths, 239,782,833 file bytes and eight symlink targets
on two passes and again after clean export and reopen. Extract took 522.79 s
with profiling on; explicit syncs took another 38.89 s. This instrumented run
is not a timing pair or a full-archive result. Keep the ten-minute full-unpack
gate. Owner CPU sampling captured 138.77 s without lost samples. Inclusive
costs overlap: Pool batch preparation 17.52%, protected-content calculation
15.23%, foreground queue drain 10.34%, and filesystem publication preparation
9.61%. Installed CLI SHA-256
`be410b5c5d34168d71274af9b6aa0d0afb4498a4ea7c4a62af2181a3a4a56ae9`.

**No-op foreground handoff was not the archive bottleneck.** A logging-only
build on `2452127` selected all 32 requested entries in every one of the 17
foreground handoffs before the owner cut on the 32,768-file slice, even as the
total queue reached 311,000 entries. No empty handoff was observed. Both
exact verification passes after the cut and the pass after clean reopen
succeeded. Do not add a queue family index or an early return for this workload
on that evidence. The rotating handoff still needs strict root protection;
session three owns reducing its cost when there is actual work.

**The signed 32,768-file source bracket still misses OpenZFS.** Three
alternating runs of installed default TideFS `8636f85c` and OpenZFS 2.2.2
used fresh 12 GiB sparse members on the same ext4 backing filesystem and
the same warmed Linux 7.0 archive slice. OpenZFS used `sync=standard`,
checksums and cache flushes on, and no compression or atime updates. Guest
caches were not dropped. Both used stock tar, then fsynced all 32,768 files
and 1,807 directories including the mount root.

| Median phase | TideFS (s) | OpenZFS (s) |
| --- | ---: | ---: |
| Extract | 126.876 | 3.527 |
| File fsyncs | 17.164 | 2.198 |
| Directory fsyncs | 4.018 | 0.075 |
| Extract through explicit sync | 150.075 | 5.821 |
| First list / lstat / byte pass | 7.745 / 6.375 / 29.061 | 5.731 / 2.194 / 10.689 |
| Second list / lstat / byte pass | 6.294 / 5.179 / 26.802 | 4.791 / 1.071 / 4.909 |

Both passes in all six runs matched all 34,582 paths, types, modes, lengths,
239,782,833 file bytes, and eight symlink targets. TideFS killed the owner
immediately after the final directory fsync, observed exit 137, and
verified from a fresh mount. OpenZFS used clean export and import. The
times compare the application fsync boundary, not equivalent per-close
error guarantees or crash recovery. TideFS took 25.8 times as long through
sync. The full-archive gate stays closed. This does not measure a speedup
from the raw accounting barrier change.

Bracket log SHA-256:
`924adfc739926e166ed8cc1c294ef615a28531e8d2306394455b61305cce03fe`.
Installed TideFS CLI SHA-256:
`859d9914bf35370e11a746357b926375db33680129807f41323421c6155553c9`.

**Matched OpenZFS comparison on the 32,768-file slice.** The installed
default TideFS package from master `237594bd` ran between two OpenZFS 2.2.2
runs on the same guest. Each started with a new 12 GiB file-backed member,
the same warmed archive input, and explicit fsync of every file and directory.
OpenZFS used `sync=standard`, cache flushes enabled, 128 KiB records, and no
compression, deduplication, or atime updates. Guest caches were not dropped.

| Carrier | Extract (s) | File fsyncs (s) | Directory fsyncs (s) | Total through sync (s) | First / second byte pass (s) |
| --- | ---: | ---: | ---: | ---: | ---: |
| OpenZFS before TideFS | 3.47 | 2.41 | 0.08 | 5.96 | 11.31 / 5.11 |
| TideFS | 171.76 | 19.07 | 9.61 | 200.44 | 26.17 / 26.74 |
| OpenZFS after TideFS | 3.52 | 2.20 | 0.08 | 5.80 | 10.69 / 5.02 |

All rows verified names, types, modes, sizes, 239,782,833 file bytes, and
eight symlink targets across 34,582 paths on both passes. TideFS took 34.87 s
to remount after its owner was killed immediately after the final directory
fsync. Its third pass after clean export and reopen also matched. OpenZFS
read tests followed clean export and import, not an abrupt cut. This compares
elapsed time through the application fsync boundary; it is not a matched
crash or power-loss test. TideFS took 33.6–34.5 times as long through sync,
so the performance gate fails at this scale. Do not retry the full archive
without credible evidence that it can finish within 600 seconds.

**FUSE directory pages now preserve attribute read errors.** The adapter
resolves the page and its attributes under one engine guard. If any
resolution fails, it returns that error instead of sending a shorter
successful `READDIRPLUS` page or advancing to the next cookie. Plain
`READDIR` still returns names without requiring child attributes. The
[directory page model](../proofs/mount-admission/DirectoryPage.v) checks
exact row order on success and the first error on failure.

On Linux FUSE, a controlled engine returned `EIO` for one child. The old
adapter omitted the row internally while the Linux caller still got a
successful listing. The new adapter returned `EIO` to the listing caller;
a healthy mount returned both names. To repeat the kernel-facing probe,
run the ignored `mounted_readdirplus_refuses_attribute_error` test in
`tidefs-posix-filesystem-adapter-daemon` on a disposable Linux guest with
`/dev/fuse` and mount permission. This injects an attribute error at the
engine boundary, not a physical read fault.

The installed default build of signed `a0bf0008` also passed a fresh
OpenZFS–TideFS–OpenZFS run on the same guest and fresh 12 GiB sparse
members. Both filesystems returned all 8,597 paths and 31,239,519 bytes
from the 8,192-file Linux 7.0 window on both passes. TideFS lost its
mount owner immediately after acknowledged file and directory fsyncs;
OpenZFS used clean export/import. TideFS also passed a clean reopen and
the mounted close regressions for a rejected member append and a rejected
member barrier. This is not a full-archive or physical power-loss test.

| Phase (seconds) | TideFS | OpenZFS before / after |
| --- | ---: | ---: |
| Extract and fsync files and directories | 43.25 | 1.43 / 1.36 |
| List and stat, first pass | 3.78 | 2.00 / 2.78 |
| Read exact bytes, first pass | 6.60 | 2.99 / 3.09 |
| List and stat, second pass | 2.51 | 1.55 / 1.59 |
| Read exact bytes, second pass | 6.05 | 1.06 / 1.09 |

Installed CLI SHA-256:
`3d2e8be56fea20db3f9ba4412b1f3881ad5a9dfc7b21ea01851c985565eeb7fe`.
Comparison log SHA-256:
`4ced9ff4dbfa7aeab42ba54156243028334668cf6af6996f6dc868df09976615`.
The measured write gap remains 30–32× in this window. Fixing directory
error reporting does not close it or qualify a full-archive retry.

**Read-side profile on the 32,768-file source-tree slice.** The installed
`79fc1a5` default build took 208.20 s through all file and directory fsyncs
before its owner was killed. Fresh mount took 35.68 s. Both passes and the
pass after clean reopen checked the same 34,582 paths, eight symlink targets
and 239,782,833 file bytes. Per-stage owner CPU sampling lost no samples.

| After immediate owner cut | Names (s) | lstat (s) | File bytes (s) |
| --- | ---: | ---: | ---: |
| First pass | 8.07 | 6.36 | 28.06 |
| Second pass | 7.67 | 6.15 | 27.60 |

These are profiled verification stages, not a paired OpenZFS result. During
names, the idle reclaim graph walk accounted for 44% and 43% of sampled
owner user CPU, versus 8% and 7% for READDIRPLUS dispatch. During lstat,
FUSE lookup dispatch accounted for 29% and 24%. During file reads, the raw
record reader accounted for 21% and 22% versus 3% and 4% for open dispatch.
These inclusive samples overlap; do not sum them or treat them as elapsed
wait. Do not retry the full archive on this evidence.

**Same-owner reclaim waits after source-tree recovery.** Three traces of the
installed default `3555b917` used the first 16,384 Linux 7.0 files on fresh
single raw members backed by regular files. Each immediately killed the owner
after file and directory `fsync`; both fresh-mount passes checked all 17,314
paths, 88,510,127 file bytes and five symlink targets, then exported cleanly.

The traces joined foreground futex waits to the same Pool owner mutex,
from acquisition to release by the reclaim thread. In the slow sample,
that wait occupied 8.39 of 35.37 s on the first listing. Protection planning
accounted for 5.52 s of that wait, including 5.07 s in entry checks and none
in manifest opens. The second listing waited 9.92 of 32.60 s on the same
mutex, all outside protection planning.

In two separate traces with handoff probes, the warm wait was in filesystem
queue draining rather than a raw inventory checkpoint. One traced 29 complete
drains during verification: each finished all 16 entries. Its warm listing
waited 172 ms of 3.37 s on that mutex, and the warm byte pass waited 413 ms
of 14.18 s. Reclaim ran 54 `fsync` and 92 `fdatasync` calls on the member
in that byte pass; 51 ms and 84 ms, respectively, overlapped those waits.
Do not treat these as empty ticks or move required barriers to a later call.
These are traced observations on a variable host, not a timing comparison
or a case for retrying the full archive.

Scale trace summary SHA-256:
`b1070d3eba996d688f97137e758c7fd90b9bc7a428d73434c4dbed5a2e517cbc`.
Completed-drain trace summary SHA-256:
`e54831bb8631b9c6c0cb702606a2ea5cab1d261087d9fa6cf7ae45f05c02f2ca`.

**Installed mirrored remount diagnostic (session four).** On the same
5,198-path selftests slice and two 1 GiB loop members, the installed default
`tidefs/tidefs@21d0b772` reopened in 6.47 s without tracing and returned the
exact 4,835 files and 25,128,021 bytes. The matched comparison put
median reopen at 5.98 s versus 0.32 s for OpenZFS. With syscall tracing,
the mount thread issued 927,126 member `pread64` calls after CLI import and
before writable FUSE readiness, versus 399,487 for read-only readiness. Each
member's raw selector appeared six times on the writable path and twice on
the read-only path. This corroborates the repeated member-open work below;
it does not assign the wall-time cost of a particular check. Traced
writable readback matched. Traced read-only mounted and passed names and
metadata checks but timed out during byte verification. Do not compare
traced times, relax validation, or count this as a performance pass.

**Loaded filesystem remount (session eight).** On a QA-only build
from `b7b18acc`, the 32,768-file slice reopened in 34.40 s after immediate
owner kill and 35.15 s after clean export. The same names, modes, file
bytes, and symlink targets passed on both fresh-mount passes and on the
clean-reopen pass. The application reached the final fsync in 195.81 s.

| Startup phase | Owner cut (s) | Clean export (s) |
| --- | ---: | ---: |
| Open members for read-only access probe | 9.90 | 10.09 |
| Open members for writable owner, including its preflight | 18.14 | 18.76 |
| Recover selected filesystem state | 5.65 | 5.75 |

Pool composition, the access property lookup and FUSE initialization were
not the bottleneck in this run. Separate physical framing scans, receipt
inventory validation and lifecycle work inside member open. Optimize within
that layer without treating an earlier read-only observation as writable
authority. Keep wrong-key, changed-member, untrusted receipt and pending
removal refusal behavior, and verify both owner-cut and clean remount. This
scope does not change writeback, device lifecycle, raw append geometry, or
which committed or replayable roots recover.

**Not shipped — stream raw receipt candidates during import.** The
candidate removed the per-member buffer without changing the inventory
checks or skipping a scan. Twelve receipt-generation tests passed. Two
alternating pairs on Linux FUSE, with 12 sparse files on a two-member
file-backed mirror, recovered exact live and snapshot bytes and sparse
seek results. Median writable readiness after owner loss was 2.49 s on
the baseline and 2.69 s with streaming. Median clean read-only readiness
was 1.49 s and 2.37 s, respectively. Peak mount-owner RSS stayed around
31 MiB. A separate 128-file debug baseline timed out during load, before
reopen. These diagnostic runs do not establish a performance regression
or a useful memory saving. Leave the candidate unshipped.

**Sealed label checksum verification.** Sealing now returns the same
health and redundancy format flags it already writes to the label header.
The returned label verifies without a serialize-and-decode round trip.
The previously failing checksum test and the corruption refusal both pass.
The on-disk encoding and checksum verification rules are unchanged.

**Raw Store reopen: keep the second scan.** Three Linux FUSE recovery
runs on each of two small file-backed fixtures passed exact live and
snapshot readback and sparse seeks after owner loss and clean reopen.
On the 24-file singleton, median readiness was 1.74 s and the writable
index scan took a median 34 ms. On the 12-file mirror, the corresponding
medians were 2.36 s and 65 ms. The median per-run shares were 2.5% and
2.9%; even the whole writable raw Store open accounted for 4.2% and
5.5%, respectively. These instrumented debug timings attribute cost;
they do not measure a speedup or qualify large-Pool recovery. Keep
both scans and the separate read-only access probe. Revisit reuse if a
representative recovery workload shows material cost and the existing
Pool exclusion covers an unchanged raw projection. No runtime change.

**Installed FUSE readiness on an exported mirror.** On the installed
`4a4910e65` build, the same pair of 128 MiB regular-file raw members held
512 synced 4 KiB files, a hard link, and a symlink. With warmed backing
and Linux `7.0.0-44-generic`, readiness at the mount table took
293.409 / 293.372 / 293.655 ms read-only and 638.075 / 638.100 / 639.802 ms
writable. Each fresh mount verified every name, byte and link, then
exported cleanly. The modes do different work; the comparison is neither
an OpenZFS result nor a measurement of a proposed change.

Separate syscall traces counted reads before the successful FUSE mount
call. Read-only issued 96,027 positioned member reads; writable issued
259,050. We observed one pass over the pair of raw selector locations
on each member for read-only and three for writable. The first writable
pass over both selectors preceded the label writes. The counts measure
userspace calls, not physical I/O or time attributable to one check.

The writable path still opens a non-mutating Pool for `access.readonly`,
then checks receipt authority in both Store preflight and activation.
Do not drop validation to save reads or turn a phase's observations into
writable authority. A candidate that carries a verified projection forward
must bind it to the retained member handles, exact roster/selector and
current import claim, reject a changed projection before mutation, and
preserve the no-write unwind on denial. Recheck owner-loss readiness,
and damaged or replaced members, before comparing the change on the
larger slice. No runtime change landed.

Run log SHA-256:
`34c45cce9bb9c70003bf585e365e762203bb19f05ed15326d394f9b0325fdb75`.
Trace counts and medians SHA-256:
`453e210cfc48f813752677cb8aa386824b46a65ad4fbf62b88edfa79702772a3`.

**Completed — pair raw framing reads at import.** Each Pool-bound PUT may
read its 16-byte footer, 112-byte intervening integrity trailer, and the next
96-byte header in a single 224-byte read within the selected span. The trailer
is not used by the framing scan. On a short or failed pair, retry the exact
footer; do not use the next header unless the footer validates. Every open and
span starts with no prefetched header. Exact receipt and object verification,
the separate admission phases, and the live checkpoint scan are unchanged.
`proofs/local-root/RawFramingReadPair.v` checks the exact slices on stable
opened-member bytes, exact fallback, and the span bound (Rocq 9.3.0).

On Linux `7.0.0-44-generic`, the installed `c06d0443c` / `b968f1024`
comparison used the same exported two-member mirror and the same 512 synced
4 KiB files, 16 directories, hardlink and symlink. Four alternating untraced
pairs per access mode checked all bytes and clean exports. Ready medians were
293.344 → 263.569 ms read-only and 638.685 → 546.940 ms writable (10.2% and
14.4% less; each four-run spread below 1%). Tracing separately to successful
FUSE mount, `pread64` calls fell from 96,027 to 61,494 read-only and 259,050
to 155,451 writable. Bytes returned by those calls rose from 21,781,780 to
25,649,476 and 42,770,002 to 54,373,090 respectively. Per-member selector
reads stayed at two read-only and six writable. The earlier unshipped 16 KiB
window cut warm writable readiness to 468.656 ms but raised those read bytes
from 42,770,002 to 136,382,176, including payload. The paired path does not
read ahead into payload. Neither run measures cold physical I/O or clears
any throughput or xfstests acceptance gate.

The rebased installed source `8c7a35f09` (`tidefsctl` SHA-256
`e5149300f46a4c36473fc4856d7efcb974b54049908b52d2f4216f38df75aa85`)
passed 67 raw replay tests and package `cargo check`. The installed FUSE
path refused the wrong key and a damaged first header or PUT footer on both
members without changing their bytes; after restoration, a writable mount
returned the exact fixture and exported. On that same package, nested Linux
KVM cuts recovered the previous synced FUSE rename and ublk payload across
a second cut during recovery, surfaced live corruption as EIO and refused a
corrupt fresh open. A separate ublk cut after durable staging recovered the
previous range, then committed, exported and cold-read the successor. A
12 MiB ×2 mirror checked that a filesystem snapshot refusal at capacity
wrote neither member, an already-held ublk request still synced, and fresh
boot recovered the exact filesystem, volume and selected snapshot catalog.
Timing summary SHA-256:
`12ca342245f7f01522da38919d1aeebd458810e1b5dd15aa9d9e40b1058e6126`.
Nested-cut log SHA-256:
`5c4e8bc777483842e4fd568d30c9dbb5f4ebd2dbeeead344240d338b908b9c28`.

**Regular-file Store preflight retains the writable member handles.**
Ordinary writable Store open checks receipts through duplicates of the
retained handles and rescans the original handles for activation. A
two-member test observed shared file offsets across both phases. A receipt
conflict refused open without changing the member image. Linux FUSE
recovered exact live and snapshot data on one member and on a mirror after
owner loss and export/reopen. This does not carry handles from earlier
label admission or eliminate either Store scan. Mount access checks, block
devices, rebuild, and export are unchanged.

**One redundant label selection.** Import and administrative label
updates derive copy offsets and roster entries from the same reading of
the redundant labels. Partial backup staging still selects the predecessor;
a complete successor selects its own copies and leaves out retired members.
Linux loop-backed FUSE passed exact adjacent-member readback, export, and
read-only reopen; overlapping ranges still refused without writing. Final
opened-member checks and raw Store scans are unchanged.

**Writable mounted export assembles the current roster once.** The label
export path still selects the current roster, verifies the owning Pool,
and checks the opened labels before writing. Read-only mounted export
still checks the current Pool before releasing its claim. Both modes
refused another Pool's paths without modifying either image or releasing
the claim. Linux loop-backed FUSE passed exact adjacent-member readback,
clean export and read-only reopen. No export latency improvement was
measured.

**Opened label identity for export and destroy.** Export and destroy now
compare each opened member's selected label with the assembled roster
before writing any labels. They use the checked bytes from those handles.
A focused test refused mismatched Pool and member GUIDs without changing
the images. On Linux, overlapping loop ranges still refused without
modifying the backing image. Adjacent ranges supported exact mounted
readback, export, and destroy. This does not pin the original mount
handles through export or remove any scans.

**Mounted import label identity.** Before ordinary FUSE mount admission
can activate labels, it checks that the opened members match the assembled
Pool, topology, and member roster. The import test checks that a Pool or
member GUID mismatch leaves the labels unchanged and releases the ordinary
mount claim. On Linux, a single-member Pool and a two-member mirror both
recovered exact live and snapshot bytes after owner loss and clean reopen.
The filesystem owner still reopens members by path. This change does not
reuse a scan or change mounted export or named ublk custody.

**Repeated physical framing and receipt inventory.** A second 32,768-file
QA-only run from `0b42150e` reached the last fsync in 189.88 s, then reopened
in 35.15 s after owner kill and 34.64 s after clean export. All three
readback passes matched the complete oracle. The read-only probe, writable
preflight and writable open each scanned the physical record stream and
validated the placement receipts. After the cut they spent 3.87, 3.37 and
3.39 s in framing scans and 4.24, 4.10 and 4.16 s in receipt inventory
validation, respectively. Each validation checked 417,523 receipts; roughly
half its time was fetching those receipts.

The ceiling check now streams selected receipts when validation is over one
plain raw slot. Each open still rereads and verifies the raw record, decodes
the receipt, checks its derived key and nonzero generation, rejects repeated
generations, and compares the maximum with the persisted reservation.
Other topologies and callers needing the full placement map keep the
existing inventory. The Rocq model checks unique bound row identity and
generation-set acceptance, not Rust or I/O.

With fresh 12 GiB file-backed members and the same warmed 32,768-file
archive, the installed baseline (`1d9e3af9`), candidate (`8e36d043`),
candidate, baseline runs measured:

| Build | Through final fsync (s) | Owner-cut reopen (s) | Clean reopen (s) |
| --- | ---: | ---: | ---: |
| Baseline | 188.22 | 34.35 | 36.48 |
| Candidate | 190.62 | 30.30 | 30.32 |
| Candidate | 199.06 | 30.88 | 31.34 |
| Baseline | 188.25 | 35.15 | 35.72 |

All four matched the complete oracle twice after immediate owner kill and
again after clean export and reopen. This is a repeatable reduction in
loaded reopen time, not an extraction improvement, a full archive pass,
or a power-loss comparison. A QA build briefly overlapped the second
candidate’s warm byte pass and export, but stopped before its measured
clean reopen; use neither that read nor that export as a timing result.

The exact signed `master` commit `ef5f396f` passed all five focused Pool
checks and the mounted 32,768-file cut check. Extract through real file and
directory fsyncs took 209.58 s; owner-cut and clean reopen took
30.31 and 34.75 s. All three readback passes matched all
34,582 paths, including eight symlink targets and 239,782,833 file bytes.
This verifies the shipped commit on the slice, not the full archive.

**Not shipped — reading raw split tails into the final buffer.** A Linux
`preadv` candidate (`7bb7202`) removed one heap allocation and one payload
copy from each nonempty split-tail read. It preserved the small-window path,
checksum, framing, exact location, receipt observations and EOF handling.
Four raw-store tests passed; the Rocq model checked that verified exact
slices reconstruct the same bytes, not the kernel or storage behavior.

Four installed runs on the 16,384-file slice recovered all 17,314 paths,
88,510,127 file bytes and five symlink targets on both passes after the last
file and directory fsync and immediate owner kill, and again after clean
export and reopen. In baseline/candidate/candidate/baseline order:

| CLI | Extract + fsync (s) | First byte pass (s) | Second byte pass (s) |
| --- | ---: | ---: | ---: |
| `2a49da9` | 77.89 | 15.79 | 16.46 |
| Candidate | 110.71 | 17.14 | 16.70 |
| Candidate | 82.61 | 15.21 | 15.44 |
| `2a49da9` | 82.52 | 13.33 | 13.71 |

The allocation reduction did not improve either mounted byte pass in either
pair. The timing spread does not isolate a syscall cost. Keep the existing
reader and prioritize the larger extract-through-fsync gap. No full-archive
or OpenZFS result follows from these runs.

**Incremental snapshot send now uses the open Pool.** Installed
`4c37c22ac8168f8228eafe6b91cc181d6275d349` refused a base the live FUSE
snapshot list still showed. Both send callers now resolve the exact root
identity against the Pool-selected root and data-retaining snapshots, not
raw recovery slots. The export still validates the chosen root's objects;
no change to mount recovery or detached repair diagnostics.

The [installed Linux fixture](../validation/incremental-send-base/README.md)
passed from the sandboxed default package of
`c531bc4f657eef64cf9e54c9112a3b5752f6d69a` on `7.0.0-44-generic`. Live and
offline VFSSEND1 deltas matched byte for byte; live VFSSEND2 encoded the same
base identity and changed bytes. A malformed key, a one-byte checksum
mismatch, and the exact key after destroying its last retaining snapshot
all refused without producing a stream. The file stayed exact through a
fresh read-only mount. Rocq checked exact admission, missing or ambiguous
refusal, and no fallback when verification fails. This covers the local
root dataset sender, not receiving, network transport, or power loss.

| Artifact | SHA-256 |
| --- | --- |
| Installed `tidefsctl` | `dbfeacce2a8d53afd64399877a868a7959827f246627290c6cd09d9be54cd5b7` |
| Installed carrier log | `9d8afd3c1ee6763a9bfd1abb1fedd96b26ed020a672c952393bbc08f6b82fdc3` |
| Baseline refusal log | `7436645dbe46a339e49fed09c42a7f4d4ced0ddbef9044e0b408f3f704101a9d` |
| Media and stream digest manifest | `de83fd1638604378c894addac9f80ff15cb255d36fef57e131ee8b58dbdf9e9f` |
| `IncrementalSendBase.v` compile and check log | `e70ed2b02bbb05140ba7ad843b0286e87e58d01206b3dd29392066a9b0b9e012` |

**Open — recovery probe disagrees with a successful reopen.** The
`invalid_transaction_manifest_makes_newer_root_candidate_unselectable`
fixture retains its committed file and excludes the unselected raw
candidate on open, but the separate root-slot probe reports
`ExplicitIntegrityOrMediaError`. The same assertion fails on the unmodified
`d894885` baseline and the metadata-index candidate. Check the probe's raw
slot versus canonical typed-root authority before changing the expectation;
never authorize fallback past a damaged selected Pool checkpoint. The healthy
`transaction_manifest_is_written_and_validated_without_repair` test also
reports `EmptyStore` through the public audit on both `4718071` and `8d286ca`.
Treat that as a diagnostic authority mismatch, not evidence that the actual
mounted readback failed.

For sequential closes, reuse the exact dataset/inode/version/size predecessor
layout within one exclusive patch rewrite: planning, replacement accounting,
and placement all consume one strict Pool read. Keep chunk receipt checks,
capacity admission, close errors, and root publication unchanged. Do not retain
this layout between requests or reuse it during intent replay.

The mounted patch rewrite now shares its one strictly read layout across
planning, replacement accounting and placement. On 32 mounted partial
overwrites, manifest reads fell from 96 to 32 and all member reads from 964
to 580. Member writes, chunk reads and syncs were unchanged. Both builds
recovered every byte and mode on two passes after explicit file/directory
fsync and an immediate owner kill. A receiptless predecessor still refuses
flush and keeps the accepted dirty overlay without selecting a new root.
The 4,096-file Linux archive slice matched on both builds after the kill and
clean reopen; extraction I/O counts were identical. This is not a tar speedup.

Buffered truncate now prices the surviving portion of the last chunk before
it discards the dirty suffix. A write wholly beyond the new EOF no longer
pays for the retained prefix. This preserves the pre-mutation space check.
On the previous release build the mounted four-byte write at offset 1024
returned `EIO` after a 16 KiB file shrank to 4096 bytes. With the fix, the
same descriptor accepted the write; file and directory sync succeeded.
After killing the owner before descriptor close, a fresh read-only mount
returned the exact modified 4096 bytes and exported cleanly. The
[Linux FUSE regression](../validation/fuse-truncate-recovery/README.md)
checks owner loss, not a whole-guest cut or physical power failure.

A bounded writeback drain now seals independent complete new-file images
through one Pool batch. It caps each slice at 64 files and 4 MiB of input;
those caps also bound the number of encoded chunks and manifests. The first
unsupported image uses the existing per-file path. Commit, fsync, and ordinary
close still use their existing acknowledgement boundaries. A batch that fails
placement or readback does not retire any of its dirty overlays.

On the default mounted path, with 64 files held open until directory fsync,
member sync calls during the barrier dropped from 233 to 170 (216 to 153
`fdatasync`, 17 `fsync` both times). Untraced directory fsync took 466 ms
before and 193 ms after; at 130 files it took 837 ms before and 382 ms after.
Each case killed the mount owner as soon as directory fsync returned and
verified names, modes, sizes, and bytes twice after mounting again. These
cases measure draining already-accepted writes, not sequential tar closes
or archive parity. The 600-second full-unpack gate remains in effect.

The 32,768-file Linux 7.0 archive slice exposed two delayed tar symlink
replacements that returned `EIO` while unlinking mode-zero placeholders at
2,048/2,048 dirty permits. Namespace admission now commits its own existing
deferred group and retries once before starting the namespace mutation. The
cap, explicit transactions, and shared Pool admission are unchanged. The
mounted regression reproduces the failure after 2,048 ordinary closes on
the old build and recovers the exact acknowledged bytes and symlink twice
after owner kill on the fix.

The signed `7d019bed` build extracted the same 32,768-file slice, fsynced
all files and directories, and survived immediate owner `SIGKILL`. Both
read passes after fresh mount, and a third after clean export and reopen,
matched all 34,582 paths, including 8 symlink targets and 239,782,833 file
bytes. Extraction plus explicit fsync took 218.06 s versus 10.16 s on the
same slice on comparable OpenZFS storage. OpenZFS was not cut at that
boundary. Keep the 600-second full-unpack gate; these times do not justify
a full retry or establish archive-scale parity.

On the pinned `c5e9e2d` default mount, the 4,096-, 16,384- and
32,768-file Linux slices extracted in 14.26, 68.25 and 193.03 s. The
storage member's sync calls occupied 6.70, 25.12 and 54.52 s during tar;
median sync latency stayed near 1.3–1.4 ms. Owner CPU grew from 5.98 to
36.65 to 124.92 s, and owner read calls from 156,173 to 1,311,025 to
4,711,969. The largest slice reached the file and directory fsync boundary
in 222.91 s and recovered all 34,582 paths and 239,782,833 bytes on both
post-kill passes and the clean reopen. A separate 16,384-file CPU sample
placed about 15% under committed-root reclaim protection and 6% under the
clean-page candidate scan. These shares are inclusive, and not a prediction
of speedup. Leave reclaim ordering with session three.

The signed `2b12068` default build passed the 16,384-file slice after
explicit file/directory fsync and immediate owner loss. Both fresh-mount
passes and the clean reopen matched 17,314 paths, five symlink targets, and
88,510,127 file bytes. Extract plus sync took 138.70 s; the guest had elevated
I/O pressure and the revision also contains singleton retirement, so this is
not a matched timing comparison.

The 32,768-file slice on that same build failed before the sync boundary:
tar first reported `EIO` writing `arch/m68k/ifpsp060/src/ftest.S`, and safe
export refused a 4,636,844-byte payload above the 4,194,080-byte object limit.
The size is exactly the mounted reclaim-queue encoding of 110,400 entries.
The failed member contains earlier framed queues with 91,956 entries,
73,812 of them superseded filesystem metadata obligations. No deliberate
owner cut, fresh-mount acceptance, or speed conclusion applies to this row.

An integration test reproduced the exact 110,400-entry failure on the old
source. Large mounted queues now use bounded immutable pages selected by a
per-dataset index in the receipt-selected canonical Pool root. Existing
inline queues remain readable. A selected missing page refuses the read;
no fallback hides that loss. A raw-member test staged a new page, reopened
before selector publication, and recovered the unchanged previous queue.
The retry selected the exact new queue, reused unchanged pages, and the same
test checked that losing a selected page refuses load, publication and
retention. Root version 3 is used only while paged indexes exist; binaries
that support only version 2 refuse those Pools instead of silently ignoring
queued work. Use a reader that supports version 3 after migration.

The first installed paging candidate (`de5fc9f`) completed the 32,768-file
slice in 192.17 s including all file and directory fsyncs. After an immediate
owner kill, two passes verified all 34,582 paths, eight symlink targets and
239,782,833 file bytes; a third passed after clean export. This is a
correctness result, not a matched speedup or a full-archive pass.

The exact signed `45e551c` default package repeated the 32,768-file result on
one 12 GiB file-backed member. Tar took 184.66 s, file fsync 19.13 s,
and directory fsync 9.45 s (213.24 s total). After the last directory
fsync acknowledged, the owner was killed immediately. Reopening took 43.91 s.
Both passes listed and statted all 34,582 paths, and verified every file
byte and eight symlink targets. The exact reads took 39.99 s and
33.45 s. A third pass matched after orderly export and fresh reopen.
All four focused tests passed on the same source. The earlier comparable
OpenZFS slice reached extract plus fsync in 10.16 s; these separate runs
establish a large remaining gap, not a repeatable speed ratio. The full
archive remains gated.

Bound raw members now read indexed records up to 1 KiB in one window,
using the same verifier as split reads. An inadmissible or failed window
still uses the split reader. A successful read of corrupt bytes still
refuses; receipt observations and storage barriers are unchanged.

On installed builds from the same parent, the 4,096-file Linux archive
slice used 105,767 versus 72,897 member reads during extract and
102,418 versus 79,126 during two post-crash verify passes.
Extract issued the same 4,139 member writes, 4,133 fdatasync and
20 fsync calls. The untraced extract-plus-sync pair took
27.39 s and 26.82 s; one pair does not establish a repeatable speedup.
Every run verified all 4,322 paths and 18,318,872 file bytes on two passes
after the fsync/owner-kill boundary and again after clean export and reopen.
Full-tree acceptance and one-barrier-per-close serialization remain open.

The exact default package from `cfdf5af4` also passed the 16,384-file
slice. Extract plus file and directory fsync took 117.40 s. After the
immediate owner kill, the fresh mount listed and statted all 17,314 paths
and returned all 88,510,127 file bytes and five symlink targets on both
passes. The third pass matched after clean export and reopen. This is a
larger recovery check, not a paired timing result or a power cut.

**Measured — reclaim queue planning after paging.** An instrumentation-only
build on `85afc891` took 199.20 s through all file and directory fsyncs on
the 32,768-file slice. Both passes after immediately killing the owner, and
the pass after clean reopen, matched 34,582 paths, 239,782,833 file bytes,
and eight symlink targets.

The queue reached 311,000 entries. Across 39 paged plans, strict predecessor
verification read 10,999 page payloads (231,222,894 bytes) in 1.76 s. The
successor page encoding and hashing took 0.29 s. Thirteen ordinary commits
with a changed paged queue spent 1.08 s publishing the combined filesystem
root and queue; that time is not attributable to the queue alone. These
measurements do not include physical reclamation or the separate retained
root walks. Queue planning is not the main archive bottleneck at this scale.

Keep strict predecessor checks and prioritize per-file close costs. Large
queues still need bounded planning and safe retirement of superseded index
and page objects. Never free a page until its selecting roots are retired.
This run does not justify a full unpack under the ten-minute gate.

The clean-page cursor kept the existing recency order and skipped a prefix
already known to be ineligible, with no extra per-page storage. On matched
16,384-file profiles, cache insertion fell from 6.65% to 0.29% of sampled
owner user CPU, but tar took 64.06 s on the control and 70.07 s on the
candidate. The unprofiled pair took 65.36 s and 78.20 s respectively. Both
builds recovered the exact 17,314 paths and 88,510,127 file bytes after
explicit fsync and owner kill, and again after clean export. These runs did
not establish a mounted speedup; leave the production cache unchanged.

On an ordinary single attached raw member with replicated width one, a
strict receipt scan now also verifies the target's sole physical copy. The
Pool still observes that copy independently before and after authenticating
the payload. Missing or corrupt authority still refuses the read. Publication,
rebuild, and multi-member placement keep their existing paths.

On the default 4,096-file Linux archive slice, owner member `pread64` calls
fell from 118,101 to 105,767 during extraction; 12,334 fewer calls read
placement-receipt records. The traced extraction issued the same 8,237
writes, 4,133 `fdatasync` and 20 `fsync` calls. Across both mounted
post-crash verification passes, member `pread64` calls fell from 125,868
to 90,751. Every arm verified 4,322 paths and 18,318,872 file bytes after
explicit file and directory fsync and immediate owner kill, and again after
clean export and reopen. The untraced extract-plus-fsync pair took
17.50 s and 17.97 s, so the extraction
speedup is not established. The two untraced file-read passes took 3.13/3.10 s
and 2.66/2.78 s respectively. The 600-second full-unpack gate stays in place.

An earlier candidate verified the same bytes but timed out in the final
clean export while the owner joined the FUSE receive thread. Retaining the
mount in a separate private mount namespace can reproduce a receive wait
after the mount disappears from the owner namespace; this does not establish
the cause of the candidate stall. Keep Pool custody until the carrier drains.
Capture mount identity, receive state and elapsed time if it recurs.

The mounted filesystem now validates the successor manifest and changed
metadata against the exact bytes supplied to the Pool batch. The Pool still
syncs and reads those bytes back before root publication; cold recovery still
validates independently. In alternating releases built from the same parent,
a traced 64-file FUSE directory fsync used 1,536 member reads instead of
2,856, with unchanged write and sync call counts. The patched stock runtime
verified the 4,096-file archive slice twice after owner loss and once after
clean reopen. This is not cross-close batching or archive-scale parity.

The legacy development-store crash matrix fails its first, no-crash row on
the unchanged `0944e4d8` parent as well as the successor change. Repair the
matrix path without widening its allowed recovery outcomes. This was separate
from the ordinary mounted owner-cut check above.

Live batch reservations now extend the receipt ceiling through the same sync
and exact marker readback used by immediate writes, without scanning the
unchanged inventory. Import and topology changes still validate inventory.
The receipt-ceiling model checks the monotone bound and partial-marker refusal;
the Pool fault test refuses staged payload and writable reopen on a split
roster. A mounted 4,096-file Linux archive slice matched all modes, targets,
and bytes after the file and directory fsyncs, owner kill, and fresh mount.

The buffered patch path now seals changed chunks and their file manifest in
the same verified Pool append batch. In 32 mounted 4 KiB writes, every close
issued one member sync instead of two; median close fell from 13.0 to 6.7 ms
in that trace. All 32 files and mode bits matched after explicit file and
directory fsync followed by owner kill and reopen. This batches within a
file, not across closes. It does not qualify archive-scale parity.

The [local FUSE threading assessment](design/local-fuse-concurrency.md)
traces request dispatch, the shared Pool lock, CPU work, member I/O and
publication. It proposes bounded concurrent preparation and I/O without
weakening durability. No concurrency implementation is claimed.

The Linux live owner displays `tidefsd <poolname>` in `ps -o comm` for
Pool names of up to seven ASCII characters. Linux truncates longer `comm`
labels; automatic mount children carry the full label in `argv[0]`. Mounted
QA checked both paths. The executable, PID, UUID, socket, and admission
rules are unchanged.

**Ordinary mounted sequential reads miss the OpenZFS target.** On the same
Linux `7.0.0-44-generic` guest, release `tidefs/tidefs@15c8eeae5` and OpenZFS
(module `2.4.1-1ubuntu5.1`, tools `2.2.2-0ubuntu9.5`) used fresh 512 MiB
single-member files on ext4. Each run seeded the same 64 MiB uncompressed
file, synced the file and directory, then cleanly exported and reopened
read-only. One reader submitted 64 sequential 1 MiB `preadv` calls per
pass. Both filesystems kept checksums enabled. The first pass followed
reopen without dropping the host cache; it is not a cold-media result.
All 12 passes matched the expected SHA-256, length, and EOF.

| Pass | TideFS median MiB/s | OpenZFS median MiB/s | TideFS median run p95 | OpenZFS median run p95 |
| --- | ---: | ---: | ---: | ---: |
| First | 53.42 | 1,109.05 | 62.15 ms | 0.99 ms |
| Repeat | 71.35 | 2,241.26 | 22.73 ms | 0.47 ms |

Three runs per filesystem alternated the pair order. Timings exclude setup,
reopen, and the final digest check. Run log SHA-256:
`791f75e03dc264c895364dfe0a458ee8a83ca08116ccdb1300d2c0619189cde5`.
The miss is large even with run-to-run variation. Attribute the read path
before moving it to a host executor; this comparison does not locate the
cost or qualify timed xfstests. No runtime change.

**Retain 128 KiB chunks for ordinary sequential FUSE reads.** On the same
Linux guest, unmodified `tidefs/tidefs@d7974619a` repeated the 64 MiB fixture
with 128 KiB and 1 MiB chunks. Three rounds rotated both TideFS configurations
and the 128 KiB OpenZFS recordsize control through all three run positions.
Each run used a fresh 512 MiB member, synced the same file and directory,
exported, and reopened read-only. All 18 untraced passes and four separate
traced passes matched the expected SHA-256, length, and EOF.

| Configuration | First MiB/s | Repeat MiB/s | First p95 | Repeat p95 |
| --- | ---: | ---: | ---: | ---: |
| TideFS 128 KiB | 66.23 | 64.99 | 21.97 ms | 37.27 ms |
| TideFS 1 MiB | 11.42 | 12.50 | 136.99 ms | 117.86 ms |
| OpenZFS 128 KiB | 1,353.82 | 2,282.87 | 0.96 ms | 0.47 ms |

These are medians across the three untraced runs. Guest CPU steal varied;
one OpenZFS first pass had 79% steal. The 1 MiB layout was slower than
128 KiB in every TideFS pair, and both missed the OpenZFS target in every
round. The separate trace counted 4,096 successful member `pread64`s per
pass for either size. The larger layout reduced each manifest-bearing
return from 20,660 to 2,740 bytes but raised total returned member bytes
from 75.23 to 514.48 MiB: both layouts still made 512 chunk-bearing reads.
These are syscall bytes, not physical I/O. Keep request-sized verification
as the design target rather than raising the default to reduce manifest
size. No runtime, format, or default changed. Timing log SHA-256:
`0df57585acdc41bcd887f4c86e113fe8ce52c11148ab2947374c183e4ef083b3`;
trace log SHA-256:
`c063b076b4ae5790ecf929a0ea574b38392f39b23ed4f5345096383b7e359e57`.

**Removing the decoded chunk copy did not consistently improve buffered reads.**
Matched Linux FUSE release builds from `tidefs/tidefs@ba62adb48` repeated
three alternating pairs per chunk size. The candidate copied the requested
range directly from the verified plain chunk buffer. It kept the whole-chunk
read, checksum, and receipt checks. All 24 first and repeat passes matched
length, EOF and SHA-256 after clean read-only reopen. The focused range test
also refused a stale receipt and a checksum mismatch outside the requested
range.

| Chunk size | First MiB/s, base / candidate | Repeat MiB/s, base / candidate | First p95, base / candidate | Repeat p95, base / candidate |
| --- | ---: | ---: | ---: | ---: |
| 128 KiB | 59.22 / 50.25 | 40.09 / 46.84 | 50.07 / 56.24 ms | 69.99 / 58.52 ms |
| 1 MiB | 11.02 / 9.37 | 10.29 / 9.56 | 172.53 / 237.24 ms | 197.22 / 249.25 ms |

These are medians across the three untraced pairs; guest CPU steal ranged
from 20% to 35%. The repeat-pass improvement at 128 KiB did not carry over
to the first pass or the larger layout. Keep the candidate unmerged. This
experiment removed a copy, not whole-chunk verification or member traffic,
and did not rerun OpenZFS. Timing log SHA-256:
`805680b68f0c7902ed850c5b3ad6012a6c12dd43956d76e3c3c110c1d175aaf3`.

**Aligned direct reads avoid the buffered whole-chunk amplification.**
The `tidefs/tidefs@d7974619a` Linux FUSE build read the same 64 MiB file
using 64 aligned 1 MiB `preadv` calls. One buffered and one `O_DIRECT`
pass per chunk size used fresh file-backed singleton Pools, exact
checksums, and clean read-only reopen. All four passed length, EOF, and
SHA-256 checks.

| Chunk size and open mode | Member `pread64`s | Manifest-bearing reads | Chunk-bearing reads | Total returned |
| --- | ---: | ---: | ---: | ---: |
| 128 KiB buffered | 4,096 | 512 | 512 | 75.23 MiB |
| 128 KiB direct | 2,304 | 64 | 512 | 65.94 MiB |
| 1 MiB buffered | 4,096 | 512 | 512 | 514.48 MiB |
| 1 MiB direct | 512 | 64 | 64 | 64.31 MiB |

These are successful member syscalls and returned bytes, not physical I/O
or untraced timings. The larger chunk fits this aligned direct workload
but still amplifies ordinary buffered reads. Do not change the default or
require applications to use `O_DIRECT`. Keep verification units small for
buffered and partial reads, and batch adjacent units when a larger request
already covers them. This trace does not qualify either layout against
OpenZFS or a mixed workload. No runtime change. Trace summary SHA-256:
`0a56b6dc4aeeac7f7134ee56a42ae524829a809ff58582b5dafc41e8490312f9`.

**Sequential FUSE reads spend little time waiting for the Pool owner.**
Three instrumented runs from `tidefs/tidefs@80926ecb1` repeated the TideFS
side of the 64 MiB comparison above. All six passes matched the expected
length, EOF, and SHA-256. Every pass turned 64 application reads into
512 FUSE requests of 128 KiB. Each FUSE request read and validated the
same 20,532-byte manifest and read one data chunk, including on the repeat
pass.

| Stage | Summed time per pass |
| --- | ---: |
| Pool-owner acquisition in the filesystem read | 0.51–0.70 ms |
| Manifest read and validation | 139–157 ms |
| Pool chunk reads, including receipt checks | 460–535 ms |
| Filesystem chunk validation and decode after the Pool read | 131–193 ms |

Within the Pool chunk reads, payload fetch and verification took 423–493 ms;
the two surrounding receipt checks took 21–24 ms together. The timings are
nested and include guest scheduling and probe overhead; they do not split
backing I/O from checksum work. Trace summary SHA-256:
`6c3c5b08f6b4986d14e45c53f5d9cf17f702c72121187937776e1522faea4c3f`.
Investigate the payload stage first. Avoid repeating manifest work only
under an exact live view; removing receipt checks or moving the owner lock
alone does not address the largest measured cost. No runtime change.

**A held FUSE reply stops the child session, not the parent session.**
On Linux, a test interposer held the `writev` of a 1 MiB child read reply
to `/dev/fuse` (`tidefs/tidefs@8e425e1a0`). In both cases the parent mount
wrote and synced a different file while the reply was held. On the child
mount, both a same-file overlapping write and a different-file write
waited until release. The released read returned exact old bytes, and
clean read-only reopen verified the final files. The different-file
control shows that this wait does not require byte overlap. The current
session dispatches and sends inline; the fixture does not test concurrent
same-session completion, reply tickets, or asynchronous enqueue. No
runtime change. Comparison log SHA-256:
`ed8583332c59335498bab5084256499e0508db223f5456e736ba4179f93d1426`.

**Serialize current-view authorization with reply enqueue.**
[ScopedReadCompletion.v](../proofs/local-root/ScopedReadCompletion.v)
checks that overlapping dirty writes revoke a ticket, disjoint writes can
preserve it, and later changes cannot revive a revoked ticket. A successful
enqueue consumes the ticket; a full queue does not authorize delivery.
Checking early and using that answer later leaves a stale-reply window.
The model assumes exact mutation scopes and a serialized enqueue. No
mounted callback, runtime, or performance gate changed.

**A held partial read cannot reply under a superseded Pool root.**
The [raw-singleton regression](../crates/tidefs-local-object-store/src/store/selected_partial_reply_tests.rs)
matched the selected root receipt to an exact raw location and held a
shared pin. The old 128 KiB unit still verified after the real Pool
publisher selected a successor, but the fixture refused to invoke the
reply callback. A new read returned the exact successor unit before and
after clean read-only reopen. The release test checks a conservative
exact-root completion rule; it does not exercise mounted dirty overlays,
snapshot reads, uncertain publication, or performance. No runtime change.

**A held raw lease protects partial reads across a disjoint append.**
The Linux [raw checkpoint regression](../crates/tidefs-local-object-store/src/store.rs)
held the old 1 MiB record while the owner appended a same-key replacement
at a different offset. Checkpoint did not advance while either shared pin
remained. The last pin still read the old envelope and one exact 128 KiB
unit. Damage in that unit or the envelope refused the partial read; damage
in an untouched unit still refused the strict whole-record read. After the
last pin dropped, checkpoint advanced and the captured source could no
longer acquire a pin. This checks physical custody, not reply authority for
a changed root. No production verifier, allocator, or mount changed.

**Grouping plain units saves receipt work, not publication barriers.**
On a Linux file-backed raw singleton (`tidefs/tidefs@f3229d537`), both
layouts staged the same 1 MiB payload in one ordinary Pool batch. The
fixture then strictly reread the dependencies, published one root, and
verified the exact root, receipts, and payload after a clean read-only
reopen. Both repetitions of each layout produced the same counts.

| Through root selection | Eight 128 KiB objects | One 1 MiB object |
| --- | ---: | ---: |
| Fixture root bytes | 1,112 | 384 |
| Member read calls | 55 | 26 |
| Member bytes read | 2,119,262 | 2,105,045 |
| Member write calls | 5 | 5 |
| Member bytes written | 1,056,589 | 1,050,842 |
| Member sync calls | 5 | 5 |

Staging itself used one write and one sync in both layouts. The separate
strict dependency reread accounted for 28 of the 29 fewer read calls.
These are member syscall counts and returned bytes, not timings or
physical I/O. The fixture uses ordinary whole-object receipts, not a
production partial verifier or rebake format. No runtime change or parity
claim. Trace summary SHA-256:
`3e8e9702863f7e177bbcce735ee10103909aabec79201f4de3975d6e2e57a488`.

**One durable placement can carry independently verified plain units.**
The [shared-placement fixture](../crates/tidefs-local-object-store/tests/shared_plain_unit_placement.rs)
wrote one 1 MiB Pool object on a Linux file-backed raw singleton. A reopen
before root selection still found the predecessor. After selection, an
aligned request fetched and verified 128 KiB of payload; a 12-byte read
straddling a boundary fetched and verified 256 KiB. Both reads also checked
224 bytes of raw header, footer, and trailer against the root's envelope
hash. Each damaged envelope region was refused before payload I/O. Damage
inside a touched unit but outside the requested slice was refused. An intact
neighbor still read exactly, but the strict whole-object read failed. A new
placement with identical bytes did not satisfy the old root.

The fixture's selected root carries 368 bytes, including the envelope hash
and eight unit digests. The counted bytes exclude root reads, Pool reopen
work, and media I/O below the file; these are not throughput results. Both
partial-unit release tests passed. The fixture uses a quiescent image. It
does not change production reads or scrub and does not demonstrate live
pins, placement reuse, or crash recovery.

**A selected logical group can verify only the units a read touches.**
The [partial-read fixture](../crates/tidefs-local-object-store/tests/selected_partial_units.rs)
selected eight separately receipted 128 KiB objects as one 1 MiB logical
range on a Linux file-backed raw singleton. After read-only reopen, an
aligned 128 KiB read returned one unit through the Pool, a read across a
boundary returned two units, and a full read returned all eight. Every
slice matched the original bytes. A new valid object at one unit's key
made the crossing read fail without affecting a read of its neighbor.
The numbers count payloads returned by the Pool, not member traffic or
latency. The fixture establishes the read boundary; eight ordinary Pool
objects are not a proposed mounted layout. No runtime or format change.

**Vectored raw reads cut member calls but did not improve buffered FUSE.**
Matched Linux release builds from `tidefs/tidefs@e761238d0` repeated three
alternating pairs with 128 KiB chunks and a 64 MiB file after clean read-only
reopen. The candidate read the raw header, payload, and trailer together,
using the existing record verifier. Both builds returned exact length, EOF,
and SHA-256 in all 12 untraced and four separate traced passes. The focused
raw tests refused damage to the header, payload, footer, and both trailer
digests.

The trace dropped successful member calls from 4,096 to 3,072 per pass,
with the same 75.23 MiB returned. In untraced runs, median first-pass
throughput fell from 64.68 to 50.84 MiB/s and repeat throughput from 85.71
to 73.82 MiB/s. Median p95 rose from 35.20 to 60.99 ms and from 13.82 to
19.99 ms, respectively. The candidate had higher CPU steal in each pair,
so the timings do not isolate the cost of the vectored call. Keep the
candidate unmerged: fewer calls did not establish a mounted speedup and
did not reduce bytes read or verified. No OpenZFS rerun or runtime change.
Run log SHA-256:
`ae6ce6a3b5dca49eb2e378a030b413aa8c496083262356082ecc819bab2a2dd0`.

**Integrity checks dominate the measured raw chunk read.** Three runs
instrumented release `tidefs/tidefs@eb7926ad7` and repeated the same
singleton FUSE fixture. All six 64 MiB passes matched length, EOF, and
SHA-256. Each pass traced 512 raw chunks. The runs did not drop caches.

| Chunk stage | Summed time per pass |
| --- | ---: |
| Positioned member reads of header and tail | 13–16 ms |
| Raw payload checksum | 126–186 ms |
| Raw integrity trailer verification | 180–197 ms |
| Pool receipt's logical payload digest | 88–127 ms |

The three integrity stages together took 395–510 ms per pass. These elapsed
scopes include guest scheduling; they do not measure CPU time or cold-media
performance. The raw trailer hashes payload bytes in two different
transcripts; the Pool digest serves a separate placement check. Keep all
checks until an alternative preserves record identity, current placement,
and corruption refusal through live reads, reopen, and scrub. Prioritize
reducing repeated payload work over adding a member I/O queue for this
workload. Trace summary SHA-256:
`c9dcc9f97275f7ae023fc768a4ee7f1c4dc60ebee5b408e3e31273c7103db16c`.
No runtime change.

**Removing a raw payload copy did not give a repeatable read gain.** A
release candidate from `tidefs/tidefs@f3b659759` returned the payload in the
original raw read buffer after the same checks. Two batches of four paired
singleton FUSE runs used the 64 MiB fixture above. All 32 passes matched
length, EOF, and SHA-256. Focused Store checks refused damaged headers,
payloads, footers, and both trailer digests before returning exact bytes
after restoration.

| Batch | First pass, base / candidate | Repeat pass, base / candidate |
| --- | ---: | ---: |
| 1 | 65.81 / 67.65 MiB/s | 56.44 / 71.62 MiB/s |
| 2 | 36.20 / 35.65 MiB/s | 36.71 / 31.32 MiB/s |

These are medians. Repeat-pass owner CPU time and p95 also changed direction
between batches. Keep the existing path. This trial neither changes the
format or integrity checks nor establishes an OpenZFS comparison.

The [authenticated extent read design](design/foreground-storage-redesign.md#authenticate-an-exact-extent-with-one-payload-hash)
models one stored-payload digest for a plain extent. The selected mapping
binds the digest to the file range and exact physical birth. The model
refuses a stale view, wrong source, incomplete frame or digest mismatch.
The publisher model requires a barrier covering the exact install attempt
and a matching readback submitted after that barrier completes. It binds the
selected reference's digest to those bytes, not to staged bytes or a previous
attempt. Provider evidence, framing and carrier tests remain open. No runtime,
format or receipt checks changed.

The [authenticated mapping leaf model](design/foreground-storage-redesign.md#reuse-one-authenticated-mapping-leaf-for-adjacent-reads)
checks bounded metadata reuse across adjacent whole-extent reads. Completion
still requires the exact selected leaf, a clean range, and verification of the
admitted extent. Retaining metadata does not pin payload extents. No changes
to the existing FUSE cache, raw installer, or format.

Detached FUSE read preparation now retains at most eight decoded manifest
rows. It still fetches and verifies the entire encoded manifest, validates
every row, and refuses a malformed row outside the requested range. The
Linux release fixture returned exact nonzero-offset reads while a parent
member sync was held, and the parent synced while a child payload read was
held. A rewritten inode took the existing guarded fallback and returned
only the replacement bytes. This bounds decoded preparation memory, not
manifest I/O or latency. No disk format or read authority changed.

Attached direct reads reuse the verified layout when preparation declines
under the same Pool owner guard. If the read releases the guard, fallback
still resolves the current layout from scratch. On a file-backed Linux
singleton, a 512 KiB aligned direct read inside one 1 MiB chunk went from
three manifest-bearing member `pread`s to two in matched release builds.
Both builds returned the exact range and reopened with the full image intact.
The rewrite test returned only the replacement bytes. This removes one
fetch on that path, not physical I/O or a measured latency claim.

**Whole-file manifest work grows even for a fixed read window.** The
instrumented `tidefs/tidefs@80926ecb1` build repeated the same 8 MiB read
from byte offset 4 MiB in dense 16, 64, and 256 MiB files. It used singleton
read-only Linux FUSE after clean export and reopen. Each size ran three
times, rotating the order. All 18 windows and nine full-file SHA-256 checks
matched. Each window generated 64 in-range FUSE reads of 128 KiB and one
additional read just past the window, excluded from the metadata counts.

| File size | Manifest bytes per in-range request | Manifest payload per window | Median manifest time, first / repeat |
| --- | ---: | ---: | ---: |
| 16 MiB | 5,172 | 0.32 MiB | 11.44 / 10.37 ms |
| 64 MiB | 20,532 | 1.25 MiB | 21.50 / 18.60 ms |
| 256 MiB | 81,972 | 5.00 MiB | 79.74 / 97.72 ms |

These counts are verified manifest payloads, not physical I/O. Timings are
summed per window and include guest scheduling and instrumentation; first
pass wall times did not rank consistently. A bounded mapping leaf addresses
the dependence on total file size. Measure its actual parent walks and byte
cost before claiming a speedup. No runtime change or new parity result.
Run log SHA-256:
`042fa169d2e27a703097e692617328ff9f06f652c8f58a4ccf84ce9b03670f4e`.

The [mapping geometry model](design/foreground-storage-redesign.md#bound-the-metadata-work-for-a-fixed-read-window)
bounds the same aligned 8 MiB window to two logical leaves and at most four
page fetches at one parent level. An unaligned window can need three walks.
These are design bounds, not measured page I/O. No format, allocator, or
publication change.

The [mapping frame budget](design/foreground-storage-redesign.md#bound-the-metadata-work-for-a-fixed-read-window)
keeps exact identity and digest fields: a 32-reference page needs 3,680
bytes including raw framing; 64 references need 7,008. Fanout 32 adds a
parent level for the dense 256 MiB fixture. This is a byte-count model,
not an encoder, measured carrier cost, or format change.

The [authenticated mapping resize model](design/foreground-storage-redesign.md#remove-truncated-mappings-before-publishing-the-new-size)
checks that shrink removes the live suffix, regrowth returns zero there,
and an older snapshot keeps its bytes. At most one plain chunk straddles
the cut. The future carrier must select the changed mapping and size together.
No format, raw install, read pin, or runtime behavior changed.

The [full mapping leaf fixture](../crates/tidefs-local-object-store/tests/full_mapping_leaf.rs)
selected a 3,456-byte leaf with 32 rows through the canonical Pool receipt
on a disposable Linux file-backed raw singleton. A root-encoding refusal
left the predecessor selected on read-only reopen despite the durable leaf.
After selection and a clean reopen, all 32 rows resolved to the exact bytes
and receipt identities. The fixture refused a valid replacement at the same
leaf key because it did not match the digest in the selected root. The test
uses ordinary Pool dependencies, not detached physical references or the
mounted filesystem mapping. No runtime or format changed.

The [foreground acknowledgement model](design/foreground-storage-redesign.md#match-the-reply-to-its-acknowledgement-floor)
keeps close error reporting distinct from explicit sync and final-layout
selection. Exact evidence for one operation cannot answer another policy
or cut. Compare through the same recoverable cut and charge the deferred
work. No close batching, intent, or runtime behavior changed.

**Taken — host-wide foreground read/write executors (snajpagent):**
Use the [execution invariant](design/foreground-storage-redesign.md#wait-on-the-dependency-not-in-the-owner)
as an implementation gate. The dispatcher and Pool owner must not wait on
media, compute, queue credit, or a completion while they own a critical
section. Apply this across foreground, maintenance and recovery. The next
runtime gate is independent ordinary file placement on the same member,
followed by ordered selection through the existing root. Preserve separate
host-wide lanes and coordinate with the raw allocator/publication owners.

**FUSE file barriers at a busy receipt frontier, private candidate:**
The Linux singleton runtime `6d3d4d5fd` held one delegated receipt write.
`fsync`, `fdatasync`, and `close` reached FUSE while it was held. With
waiting disabled, both sync variants and close returned `EIO`. With
waiting enabled, requests parked before touching dirty state. Unrelated
read, lookup and a disjoint body write progressed. Eight requests shared
one receipt's wait budget, including across root and child mounts. The
ninth returned `EAGAIN`, and a kernel interrupt freed a slot for another
request. Syncs completed only through the existing barrier, and their
file bytes survived reopen. Owner and provider loss both refused parked
requests and recovered the predecessor. Fixture `547d9487e`; the two
previous torn-receipt cuts passed on the same runtime.

The private `b78afdbb3` follow-up charges a parked reply to the shared
Pool owner, not to the receipt that woke it. A Linux integration test
held eight credits across two real receipt tickets with different
completion descriptors: the second ticket admitted no ninth reply, and
releasing a credit made room for one. The mounted test shared the bound
across root and child mounts and now routed the child's 64 KiB direct
write through the host writer while the root mount's receipt was held.
On the previous binary, the same child request returned `EIO` without
reaching the member. On the candidate both files synced and reopened
exactly. Nine mounted scenarios, including owner and provider loss and
both torn-receipt cuts, and two filesystem integration tests passed.

Keep the runtime off `master`. The private limit covers one Pool across
receipt tickets, not node-wide reply admission. The normal barrier still
executes synchronously after readmission. General `O_SYNC`, `syncfs`,
no-flush release, same-inode changes and other mutation callers remain
unqualified.

**Host submission under saturation, private candidate:** Linux FUSE on
`40deba246` kept serving a cold lookup while a deferred read was parked
at a full host read endpoint; the blocking `b76ea1e81` control did not.
With the only host write worker held by Pool A, a write on Pool B parked
before sending descriptors. It completed after capacity returned. Killing
B before posting let a fresh import claim succeed while A still held the
worker; the separate mount startup probe refused the full endpoint. Once
capacity returned, reopen found B's exact previous bytes. The cut after
posting still blocked takeover while the provider held the import record.
Mirror service-loss recovery and cross-Pool capacity also passed. Fixture
`827b452f8`. This separates submission from completion. The current write
caller still waits under the owner, the transport still copies buffers and
uses a retry timer, and neither independent writes nor a performance gain
are qualified. No runtime change landed.

**Mounted write before admission, private candidate:** Linux FUSE on
`0298e9672` held file A at the host worker's tagged `pwrite` and ran file B
through another worker on the same raw member. B's tagged write reached a
separate range, and B's `pwrite` and `fsync` returned while A was still
held. This passed both within one mount and between a root and child
mount of the same Pool. The same build with detached writes disabled did
not send B's body to the member before release. In the same-mount cut,
killing the owner after B's sync refused takeover specifically for
in-flight member I/O. After release, read-only reimport found exact B,
empty A, and the unchanged guard. Fixture `906bde3c5`.

The private follow-up `44d59414e` separated `open`, read and `close` on
A. A preopened direct handle returned EOF, and both buffered and direct
read opens succeeded while A remained held. Close waited in `fuse_flush`;
truncate and chmod waited in `do_truncate` and `chmod_common`. Once A
completed, these operations succeeded and their effects survived reopen.
This did not reproduce the earlier `EIO` and does not explain that error.
The mounted races could not supersede A inside the owner. A separate
filesystem integration test changed A's predecessor before collecting
the real host completion; the owner withdrew the stale result and reopen
found exactly the competing sparse truncate. The Pool test also verified
that a completed body still holds one of the two range slots until
consumed, and that a reopened owner cannot seal the former owner's token.
The same-mount, child-mount, disabled-path control and owner-cut rows passed
again on that build.

The private `abbdee995` run held the locator and receipt pair at the
host worker's member write, not the file body. While the sole append
frontier was held, B wrote its tagged body to a separate range and a guard
read returned exact predecessor bytes. Neither writer was acknowledged.
After release, both writes and syncs completed and reopened exactly. In
an owner-kill run at the same cut, takeover refused while the provider
held custody; after release, cold reopen recovered both predecessor
files and the guard. The original body-hold, child-mount and body-cut rows
also passed. The first receipt-hold candidate let idle reclaim mistake a
busy frontier for a failure; the passing version leaves that debt queued.

The private `af4de2dd0` release forced two more cuts in the real member
write: after a complete locator but before its placement receipt, and
after the complete pair but before the filesystem could accept the write.
The interposer synced the intended bytes, then held the provider before
completion. Owner and provider loss at either cut recovered both previous
files and the guard exactly. In the locator-only Pool test, raw replay
found the locator. Disabling the compatibility guard made `Pool::get`
return the detached body with no receipt. With the guard, it returned no
object and the strict read refused without following the locator, including
after damage to the body. Seven mounted rows and three Pool tests passed.
These are controlled process cuts, not power-loss results.

Keep the runtime off `master`. It stages one aligned 64 KiB `O_DIRECT`
write into an empty file on a plain singleton with a fixed, non-reused
arena. The worker installs and verifies the ordinary locator and receipt;
that is not canonical root selection, which still does synchronous I/O.
Legacy mutations can refuse a busy frontier instead of parking. Buffered
and overlapping writes, retained-root reuse and matched performance remain
unqualified.

Keep the shared V2 integrity prefix experiment unmerged. It forks the
BLAKE3 state after the common fields and still hashes the entire payload
in both transcripts. The Linux release test matched both original digests
for PUT, DELETE, and RETIRE inputs, including payloads near a chunk
boundary. In seven alternating CPU-only rounds, median time per pair of
digests fell from 1.87 to 1.64 µs at 128 B and from 16.14 to 15.67 µs
at 4 KiB. It rose from 185.35 to 186.50 µs at 64 KiB and from 2.77 to
2.80 ms at 1 MiB. The candidate was slower in six of seven 1 MiB rounds.
This does not qualify the verified read path or justify a size threshold.
No runtime or format change. Log SHA-256:
`25400fbce59aa03691457623cd6bbaf36a329369e35a81fa109ad1cc1add8f28`.

**Do not ship full-span equality for ordinary raw batch readback.**
The private `451d0956f` candidate retained the encoded append buffer and
compared the post-barrier record prefix before skipping both production
hashes. It still checked the ordinary checksum and framing, and refused a
self-consistent replacement at the same indexed address. All 15
prepublication and 20 raw checkpoint tests passed. The Linux FUSE candidate
reopened byte-exact after acknowledged sync and owner kill; the mounted
write- and barrier-failure tests reported `EIO` and recovered the expected
acknowledged files.

This did not justify adding a full-span comparison under the Pool owner.
Six alternating `8e06beb7f` / `451d0956f` pairs used the same 12 MiB Zstd
fixture and two checksum workers on Linux. Median file fsync was 862 vs.
912 ms; median write plus file and directory sync was 1,119 vs. 1,290 ms.
The median paired ratios were 1.10 and 1.33; timings varied widely. This
was not an OpenZFS comparison or a measurement of the isolated comparison.
Keep the change off `master`. Log SHA-256:
`40c378055c18b1f818439daf119f70de64314399db664d7ab7a1a78178566264`.

The raw replay footer/successor coalescing experiment is parked. It does
not change the dependency or execution model; no runtime change landed.

**Ordinary mounted physical placement still serializes.** The
[placement probe](../validation/local-read-progress/README.md#independent-member-placement)
held A before a member write containing its payload marker. On Linux
`6.8.0-147-generic`, release build `0777c4423`, B started a 4 KiB overwrite
but neither its application write, its actual member write nor its fsync
completed during the 1.5-second observation window. That happened in all
three same-mount and all three attached-filesystem runs. Both files matched
after release and clean export/reopen. The child cold-read control completed
while an unrelated writer held the member barrier. The positive placement
requirement rejected this baseline. The result does not isolate time in
FUSE dispatch from Pool ownership or count durability barriers, and it
qualifies neither separate-Pool capacity nor crash recovery.
Log SHA-256: `bce4dbb7aeabfc80697555930acb81e1b9e337f2e092e97150546b3a9ef72f0e`.

A private Linux candidate (`b76ea1e81`, strengthened fixture `056458fe1`)
installed two disjoint ranges of one ordinary mounted append on a shared
host write lane. The tagged earlier range was held, while the later
adjacent range reached the same member; the serial control did not overlap.
The candidate withheld the fsync reply until release and reopened with
exact data. Killing the owner before release blocked reimport until the
provider dropped its custody; a fresh import read the previous file and
guard exactly. Startup refusal, a shared-capacity fixture across two Pool
processes, mirror fanout and separate read progress passed on the preceding
carrier. Keep the candidate private: concurrent ranges within one append
still leave the owner waiting. Neither independent files nor matched
performance are qualified.

**Taken — snajpagent, independent raw install and selection:** on a
fresh file-backed raw member, the existing relocation encoder installed B
at its exact range with A held before its install. After B's barrier and
readback, reopen without selection found only the predecessor; after
selection it found B and the unchanged predecessor, not A. A later
complete write of A remained unselected on reopen. The release raw test
and 15 checkpoint tests passed on Linux from `0315720d4`. The test uses
explicit fixture placements and a full member inventory checkpoint. The
[next slice](design/foreground-storage-redesign.md#select-a-bounded-mapping-update-not-a-new-member-inventory)
keeps one Pool root and uses bounded changed mapping and allocation pages.
It does not take over append-range search and reuse, mounted admission
retries, or the authenticated read design. No ordinary writes switched.

The Linux pilot `f0221db39` replaced fixture-assigned body offsets with
two bounded reservations on a file-backed raw member. The Pool supplied
births from its durable receipt-generation reservation without consuming
raw replay sequence numbers. B installed with A's range still held; a
normal append and a non-overlapping checkpoint both made progress. An
overlapping checkpoint was refused before media writes. Readback matched
before and after selection, and a newly admitted birth after reopen exceeded
the published one. The distinct birth test and 16 checkpoint regressions
passed. Keep the pilot off `master`: it still seeds the free region in the
fixture, scans retained history at admission, and does not restore durable
allocation ownership on reopen. A read of the selected mapping alone does
not protect its range from a subsequent checkpoint or reuse. No mounted
write, physical discard, or durable allocation policy changed.

A follow-up Linux pilot (`3f02e109f`) used the normal raw checkpoint writer to
reserve one bounded body region. On writable reopen, raw replay recovered the
region before the first append. A later append and checkpoint left the selected
body byte-for-byte intact; another reopen followed the same Pool receipt. An
otherwise valid selected checkpoint whose region overlapped the append window
refused both writable and read-only opens without changing the image. Both
targeted tests and all 16 raw checkpoint regressions passed. The pilot refuses
new body allocations after reopen and does not recycle a completed address even
before reopen. Keep it off `master`: it does not recover the selected extent
map, reopen body admission, or qualify mounted writes or performance.

The next private Linux fixture (`f72f52ec5`) recovered two exact body
references from one digest-bound leaf selected by the real Pool receipt.
After writable reopen, it overwrote the exact address of a fully written but
unselected body with a new birth, then allocated past both the live and
retained reference. Both protected bodies read back byte-for-byte, also
after a control append, checkpoint, and second reopen. A selected leaf with
a duplicate birth, and damage to a selected body, both left body admission
closed. Two targeted checks and 16 checkpoint regressions passed. The two
roles in the leaf are fixture data, not a walk of filesystem snapshots or
clones. Keep the prototype off `master`: it does not restore allocation
in the ordinary mounted owner, admit a general map, or qualify performance.

A second Linux release test (`ccad5ddef`, landed as `2c08389fb`) used the
existing Pool root receipt to select a 96-byte test mapping after installing,
syncing and verifying the exact detached frame. The raw sequence and old
root were unchanged before selection. Reopen followed the selected mapping
and returned the exact bytes; the detached body was never visible by raw key,
and a damaged body refused verification. The member inventory epoch did not
change during publication. The fixture reserves its own body range and
interprets its own mapping; it is not an implemented allocator, filesystem
mapping, or executor.

The private Linux release test `f3e62b98c` held A in an actual member
`pwrite` and delegated B to the same host write lane. B completed its
write, barrier and exact readback on the same member. The Pool appended
only B's locator and ordinary placement receipt, then selected a test
root before A was released. Reopen recovered B and not A; later completion
of A did not select it. B's payload marker appeared once on media. After
a byte flip the exact receipt read failed; there was no recovery by raw
body order. The recovered arena stays excluded from allocation. No FUSE
writer or format change landed. The test uses a synthetic root, not a
mounted manifest, and does not qualify performance or retained-root reuse.

The existing raw checkpoint mover now retains the digest it computed for each
positioned install. After the same member barrier it checks the destination
against that digest without rereading the source. It still verifies the
header, payload and footer; a valid frame with changed codec identity was
refused. The release build `a1a058500` passed that test, both independent
install tests and all 16 raw checkpoint tests. No selector, format, or
barrier changes.

Three alternating Linux FUSE runs per build each synced 128 MiB of
1 MiB overwrites on fresh 96 MiB members, selected a checkpoint, then
recovered the last synced file, guard and snapshot after owner kill.
Throughput before (`8b7755939`) was 2.88/1.85/1.65 MiB/s and after was
2.73/2.07/1.85 MiB/s; p95 was 586/834/917 ms before and 668/851/774 ms
after. The spread does not establish a speedup. The matched OpenZFS run
stopped at snapshot reopen in the private mount namespace, so neither its
first timing nor the TideFS before/after pair qualifies the OpenZFS gate.
Paired log SHA-256:
`ba20f875e48a0efa89c6157bfadb55c0df17ed267457e40071e16086c3aa8a22`.
This changes checkpoint relocation, not ordinary foreground placement.

**Local import waits for delegated member custody.** On disposable Linux
FUSE, release `631354e63` refused both writable and read-only mounts after
owner kill while a separate open description held the exact import record.
Neither the record nor any byte on the member changed. After its last
reference closed, reimport returned the exact synced file and exported
cleanly. The `78248202a` control replaced a still-held record. The focused
import suite passed 129 tests, including clean export refusal while a
provider holds a reference. This [fixture](../validation/import-provider-custody/README.md)
proves the import boundary, not a live executor, data-path concurrency or
power-cut recovery. The carrier does not yet delegate member I/O.

Route mounted foreground I/O through separate host-scoped queues shared across
Pool owner processes. Preserve each Pool's ordering and durability authority.
No per-mount executor or local executor fallback for admitted work. The
[completion custody model](design/local-fuse-concurrency.md#host-executor-completion-custody)
checks the exact owner and slot generation and retains in-flight buffers
until terminal release. The [lane budget model](design/local-fuse-concurrency.md#reserve-progress-in-a-shared-lane)
checks fixed slot and byte reservations for two Pools and control. One Pool
can collect its completed read even when the lane is full and another Pool
is stalled. This is a model of accounting, not an I/O progress result.
A [Linux backend probe](design/local-fuse-concurrency.md#linux-backend-drain-probe)
observed exact reads on one queue while another queue was suspended. After
the requester exited, cancel returned `ENOENT`, but the held read still
completed after resume. In a socket control, cancel succeeded before the
receive completed with `ECANCELED`. Reuse waited for the original
completion in both cases. The mounted executor and its Pool-owner tests
have not landed. This is not a Linux 7.0 selftests/OpenZFS comparison.

The local owner now runs independent encoding and checksums for complete
new buffered files of at least 512 KiB (and at least four chunks) on a
lazy write pool of up to four workers. Dedicated workers do not reserve
receipts or publish. Linux release-build FUSE tests verified exact sparse
bytes after owner loss, truncation/regrow and synchronous writes. In three
paired 12 MiB Zstd runs with the same binary and one vs. four CPUs available
to the owner, the four named workers ran only in the four-CPU case. Median
write plus file and directory sync was 2.19 vs. 1.91 s; median file fsync was
1.28 vs. 1.35 s. This is noisy activation evidence, not a speedup or OpenZFS
parity claim. Independent reads, async member I/O, adaptive per-Pool/per-node
limits, and separate primitive and maintenance pools remain open.

Device-level crypto has no supported mounted FUSE data path. Before this
fix, a mount without an envelope refused the encrypted member only after
leaving an import record. The ordinary filesystem mount now refuses an
explicit envelope or an encrypted label before taking import custody.
The [Linux CLI fixture](../validation/mounted-encryption-refusal/README.md)
checked read/write and read-only refusal with and without an envelope,
unchanged member bytes, and normal unencrypted mount and export. Offline
import is unchanged. The [TFR-006 inventory](MOUNTED_TRANSFORM_AUTHORITY_RAW_STORE_INVENTORY.md)
still gates a mounted crypto worker lane.

Mounted reads and scrub now size their decoded chunk buffer from the verified
manifest length. Zstd must end cleanly without producing an extra byte;
LZ4 must declare and produce the exact length. Receipt, encoded checksum,
chunk identity, and dedup verification are unchanged. This bounds the output
buffer, not all codec scratch memory, and adds no workers.

The [mounted fixture](../validation/mounted-scrub-workers/README.md) verified
exact reads and clean live scrub for Zstd and LZ4, including cold reopens
after killing the owner after acknowledged syncs. Focused codec tests also
rejected short, long, and truncated output. Across three alternating pairs
per codec (`tidefs/tidefs@c6b9b20a4` vs. `tidefs/tidefs@3f77602fc`), median
of run scrub p50s was 50 to 83 ms for Zstd and 67 to 87 ms for LZ4. Timings
varied and do not qualify a performance or worker-pool change.

A separate prototype (`tidefs/tidefs@6db054f24`) reset and reused a Zstd
streaming context on the calling thread. It kept the manifest-sized output
buffer and the clean end-of-stream check. A focused test matched the fresh
decoder on valid, concatenated, short, oversized, truncated, and malformed
streams. A mounted owner kill after acknowledged syncs also recovered the
file byte for byte and passed live scrub after read-only reopen.

In three alternating pairs per load on the same Linux FUSE binary, with
context reuse off versus on, the median of run scrub p50s was 66 vs. 81 ms
for scrub alone and 55 vs. 68 ms with concurrent direct reads. The three
mixed-load run p95s for 1 MiB reads were 79, 37, and 85 ms without reuse
and 41, 61, and 243 ms with reuse. Both paths returned exact data. These
runs do not justify retaining decoder contexts by default; the prototype
remains unmerged.

The shared Zstd prototype passed byte-exact mounted reads and writes but
was not merged. In three alternating runs with the same binary and a node
cap of zero vs. three, the build that overlapped receipt reads with decode
increased the median of run p50s for a 1 MiB read from 5.0 to 17.4 ms
(`3cf7c0674`). Using a separate positioned member-read lane still put p50 at
8.5 vs. 17.2 ms (`e17765803`). Moving shared decode to live `pool scrub`
kept ordinary reads unchanged, but handing verified bytes directly from
scrub readers to codec workers raised the median scan time from 149 to
309 ms (`b8f33dba8`, 12 MiB in seven scans per run). Run-to-run variance was high.

A follow-up instrumented the same mounted scrub prototype on a Linux guest.
Each scan verified 95 Zstd chunks and one sparse hole. Across three
alternating pairs, the median summed Zstd thread CPU time per scan was
7.6 ms on the existing path and 6.7 ms on the worker path. The worker
path's elapsed time in the combined member-read and codec scope ranged
from 34 to 443 ms across run medians. That scope includes work and wait,
not just queue time. The uninstrumented control also ran slower with the
worker path enabled (176 vs. 283 ms, median of run p50s).

A comparison with the same exact member reads and receipt checks measured
451 ms when decoding on the scrub read workers versus 366 ms when using
separate codec workers (median of run p50s). Run-to-run variation and guest
CPU steal prevented an attribution to the handoff.

A repeat on the same diagnostic prototype (`tidefs/tidefs@c1539122d`)
sampled Linux per-thread scheduling counters after a warm-up. In three
alternating pairs of seven 12 MiB scans, command p50 medians were 520 ms
on the scrub read workers and 378 ms with separate codec workers. Separate
codec workers were faster in two pairs. All 42 measured scans passed live
Pool scrub; selected direct reads after reopen returned exact bytes.

Summed guest runnable wait across the scrub and codec workers was 0.23
versus 0.43 ms per scan (median of run medians). The split path reported
39.5 ms of summed submit-to-start delay; this is not a critical-path time
or a measure of guest runnable wait. The guest reported 36–39% CPU steal
while timing the scans, and even matched member-read CPU times varied.
The run does not isolate a handoff cost or qualify a default change. Keep
existing lanes and repeat on less contended capacity before promoting a
shared codec pool.

Live `pool repair` uses the scrub/repair lane to compare two exact raw
mirror payloads when both records can be leased and each is 64–256 KiB.
Receipt selection, final validation, repair writeback, and reconciliation
stay with the owner. The [mounted fixture](../validation/mounted-repair-workers/README.md)
checked clean refusal, one damaged target, a replacement receipt, and
byte-exact live data and clean snapshot scrub after reopening. In five
alternating runs (`fbb129d4b` vs. `ed9262cfa`), median repair time was 2.53
vs. 2.45 s. The runs varied too much to claim a speedup. This does not
establish foreground progress during repair. The separate writer-first
stall during idle reclaim planning is tracked under locking and concurrency.

The installed default package from `tidefs/tidefs@6ad64bc1` also passed
this fixture on Linux `7.0.0-44-generic`. With two private mirrored member
files, the CLI refused repair on a healthy mount, and scrub then exposed
one damaged copy without attempting repair. Explicit repair selected the
clean mirror, advanced the receipt and reconciled the live and retained
snapshot manifests. A fresh read-only mount returned all 1,048,576 file
bytes and both scrub scopes passed. Repair admitted two verification
workers. This is not a timing comparison, a repair interruption, or a
physical power cut. Result SHA-256:
`8e19231fe21add50e4f19b5a469b0c609dcdb8329ad88ccc1a629a5a10177881`.

A normal writable `pool mount` can resume a pending device removal. The
startup probe uses read-only handles to authenticate the selected filesystem
root and resolve its access policy on the complete predecessor topology.
The writable owner alone resumes evacuation and commits topology. In the
[Linux interruption fixture](../validation/mounted-removal-resume/README.md),
the old build refused the pending removal. The fixed build recovered all
5 MiB and the retained snapshot; explicit read-only mount and a wrong root
key refused before recovery and retained the removal markers. The fixture
cuts the owner process, not power to the guest.

The default install of `tidefs/tidefs@e82ba8d3` repeated this removal
recovery and both [missing-mirror rebuild cuts](../validation/missing-mirror-rebuild/README.md).
Removal kept all 5 MiB and passed Pool and snapshot scrub on the survivor.
In each rebuild, the fresh recovery-only mount read the live file before
retrying, refused a different target without changing the members, and
verified all 37 receipts after rebuilding onto the original target. The
live file, retained snapshot and subsequent synced file survived a clean
reopen. These process cuts do not cover erasure, clustered rebuild, or
physical power loss. Log SHA-256:
`e8ced72b01b763e95b8cf26f9d30330f1f08a536f75869555a981202bba0fbf9`.

**Mounted evacuation workers are not merged.** The two-worker candidate
read bounded receipt inventories during live `device remove`. Across five
alternating Linux trials (`e15c48d68` vs. `d79370d07`), the serial and
worker medians were 5.08 and 5.24 s. Both builds reopened on the survivor
with all 5 MiB intact and a clean retained snapshot. The timings do not
establish a performance benefit.

A second candidate moved only the larger retiring-member payload reads and
digest verification to two workers; the owner still published in receipt
order. Across five alternating Linux trials (`a53286613` vs. `33170f04b`),
median live removal time rose from 4.09 to 5.02 s. Both builds reopened on
the survivor with all 5 MiB and a clean retained snapshot. With the mount
recovery fix, the worker build also recovered after an owner cut during a
worker read. This does not justify replacing the serial path.

A diagnostic release build (`tidefs/tidefs@da7331418`, based on
`tidefs/tidefs@4fa11e8ac`) timed the unchanged `device remove` stages on
Linux `6.8.0-147-generic`. Each size used two file-backed members and a
retained snapshot. Three trials per size alternated with three trials on
the same binary without stage logging. All twelve reopened on the
survivor with exact bytes and passed Pool and snapshot scrub.

| Live file | Command, profile off / on | Source read and check | Survivor object and receipt publication | Survivor sync after the loop | Manifest and snapshot reconciliation, including sync | Root ring and sync | Smaller topology and final sync |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 5 MiB | 5.43 / 5.11 s | 0.22 s | 1.58 s | 0.04 s | 1.68 s | 0.67 s | 0.08 s |
| 20 MiB | 13.28 / 12.72 s | 1.14 s | 6.22 s | 0.55 s | 2.64 s | 0.44 s | 0.08 s |

Values are medians of separate stages, not parts of a single run. Source
reads took less than one tenth of command time in each profiled trial.
The publication stage includes payload writes, receipt writes, and their
per-object durability work. The final survivor sync column does not
measure those earlier barriers.

A second diagnostic release build (`tidefs/tidefs@5499d3119`) split
survivor publication on the same carrier. Three trials per size alternated
with three controls on the same binary without stage logging. All twelve
verified exact bytes and passed Pool and snapshot scrub after reopening
on the survivor.

| Live file | Command, profile off / on | Survivor publication | Payload write | Receipt append | Receipt sync |
| --- | ---: | ---: | ---: | ---: | ---: |
| 5 MiB | 5.97 / 6.50 s | 2.17 s | 1.27 s | 0.49 s | 0.44 s |
| 20 MiB | 13.68 / 14.71 s | 6.08 s | 3.32 s | 1.51 s | 1.05 s |

Payload writes, receipt appends, and explicit receipt syncs consumed more
than 93% of publication time in each profiled run. Reading predecessor
payloads and receipts for rollback took under 2 ms in every profiled
20 MiB run. The write and append timings include any flushes within those
calls. The diagnostic build does not qualify a speedup or a worker change.

A diagnostic build (`tidefs/tidefs@b902ff679`) checked the existing
store predicate after each successful receipt append without skipping any
barriers. In four successful removals with member 0 as the survivor,
248 of 250 appends met the predicate. The two refusals still needed
raw-window work. All four runs reopened on the survivor with exact bytes
and passed Pool and snapshot scrub. This measures eligibility, not a
speedup or crash recovery after reusing a flush.

Reversing the single-copy fixture exposed a first-member removal bug.
The retiring primary contains the store's `SpaceBook` manifest and the
root dataset's 72-byte usage record. Those two exact keys are not
placement receipts or receipt-backed payloads. The evacuation inventory
therefore treats them as unaccounted objects and refuses detach.

A diagnostic release build (`tidefs/tidefs@2bda14313`) reproduced the
refusal with 5 MiB and 20 MiB files. Both live mounts still returned
exact bytes and passed retained snapshot scrub after the refusal. After
killing each owner and reopening with both members, read-only import
refused the pending marker and writable recovery found the same two
unaccounted keys. The marker signature remained in both label areas on
both members. Neither trial recovered a usable mount.

Mounted removal now preserves an exact root-only store accounting projection
when retiring the primary of a two-member, single-copy raw Pool. The owner
checks the manifest, record size, dataset identity, and checksum. After
reconciling retained roots, it syncs the successor's usage record before
writing and syncing its manifest. Unknown objects and conflicting projection
records still block detach. Mounted capacity authority is unchanged.

The [Linux removal fixture](../validation/mounted-removal-resume/README.md)
checked live detach and recovery in both directions. It also killed the
owner after the successor's usage record was durable but before its
manifest write. Writable recovery completed the operation, and the survivor
reopened with exact bytes and passed Pool and snapshot scrub. These are
process cuts on disposable file-backed media, not power-loss tests.

On mounted removal from a two-member, single-copy Pool of direct raw Data
members, the survivor can reuse the flush of its exact receipt append.
The store still runs the strict barrier if it has pending work. Receipt
readback, rollback, the final survivor barrier, retained-root reconciliation,
and topology publication remain unchanged. Other carriers do not use this
exception. The absent-object append batch does not authorize replacing
existing receipts during removal.

In three alternating pairs per removal direction on disposable Linux FUSE
(`tidefs/tidefs@0fc5d5602` versus `tidefs/tidefs@76621c207`), median live
removal for a 20 MiB file and retained snapshot fell from 11.20 to 9.69 s
when retiring member 0, and from 11.58 to 10.33 s when retiring member 1.
Five of six pairs were faster. All twelve reopened on the survivor with
exact bytes and passed Pool and snapshot scrub. On both builds and in both
directions, a separate owner kill after the survivor receipt append flush
allowed writable recovery from both members and a byte-exact survivor-only
reopen. This was a process cut, not power loss. Named-volume retirement
is separate.

A separate mounted removal prototype (`tidefs/tidefs@9e246c817`)
checked plain current-file chunks in waves of up to eight on two dedicated
workers. The owner still read strict receipts and published every manifest
and root. In three alternating pairs per removal direction with a 20 MiB
file and a retained snapshot, the median current-file reconciliation time
rose from 1.34 to 2.07 s when retiring member 0, and from 1.38 to 1.49 s when
retiring member 1. Median command time fell from 12.15 to 10.57 s in the
first direction but rose from 10.12 to 11.86 s in the second. The times do
not justify enabling this lane.

All twelve runs verified exact bytes on the survivor and passed Pool and
snapshot scrub. Separate 5 MiB runs verified inline fallback at a zero
worker limit and writable recovery with a limit of two after an owner kill
following a survivor receipt flush. The prototype remains unmerged.

The serial rebake fixture now names one exact transaction identity. On a
Linux raw singleton, an earlier partial transaction occupied that identity.
The encoder refused without appending, selecting a root, or changing the
occupied object. Only an explicit retry at another identity succeeded.
Ordinary commits still skip occupied slots. This is an internal check; a
production rebake entry point still needs a matched carrier comparison.

A Linux raw-singleton test drove a signed rebake through an attached
filesystem owner. It withdrew the old detached read view before selection,
then completed a read that already held the old raw pin. New reads used
the replacement mapping. The sibling's dirty namespace transaction stayed
live and uncommitted, and the retained snapshot still read the old receipt
after reopen. The test drives the existing owner and read paths directly;
it adds no mounted command, worker, or reclaim behavior.

The [signed rebake control-credit model](../proofs/local-root/RebakeControlCredit.v)
checks that a read reserves submissions and bytes for both receipt checks
and record framing before it probes. An exhausted body-read count refuses
without a probe. Once admitted, a failed probe does not return control
credit to the attempt, even if no body was issued. Rocq checked the model;
its upper bounds still need to be established on the reader. No runtime
admission or loader change.

Two Linux runs of the private detached-body prototype
(`tidefs/tidefs@f3e62b98c` plus a scratch test patch) held a posted member
write while an independent write completed on the same member. Dropping
the reply receiver did not release its admission slot. Another reservation
still refused when the provider status was readable but uncollected.
After collection and discard, a new write used a different offset; the
abandoned bytes stayed intact and had no receipt. Dropping a reservation
without submitting also returned a slot. This does not test cancellation
or the canonical append path. No runtime change. Test log SHA-256:
`2b190644307a2b61b9a217eabd9daabc7e38d5965ce832157a0b370be300fb43`.

**Taken — snajpagent, signed rebake final-seal failure:** compare the
serial and private shared-provider paths after selector verification. Test
live acknowledgment and strict cold recovery separately; no runtime changes.

The prepared successor design keeps one immutable encoded input and a
private owner continuation through selector verification and Runtime seal.
`PreparedSuccessorBoundary.v` checks exact terminal collection and delayed
wake, install, and acknowledgment. First integration must inject a final
seal failure after selection, then check live refusal and cold recovery
separately. No Pool barrier, provider, frontend, or runtime changes.

Two Linux runs of the private signed rebake fixture (`tidefs/tidefs@cf78d26a2`)
held the canonical prepare on the existing host provider. An exact file read
and sibling lookup completed through the mounted owner; a conflicting append
was refused. The waiter stayed blocked after selector verification and woke
after the Runtime's final seal. Cold reopen found the signed successor,
exact bytes, and retained snapshot. The serial control also passed. No
installed frontend, provider-loss result, or runtime change on `master`.
Result log SHA-256:
`cf86e4b51722ac876ead64460b961e7a7bbac4c0b6d29409338ab15a4210c6a7`.

The private mixed-append follow-up returned the original sealed body and
wait handle on busy receipt admission. Two Linux runs kept the body across
repeated retries, installed its receipt after canonical seal without
restaging, and found one tagged body copy on disk. A wake after abandoned
collection still required reopen. No FUSE barrier or runtime change on
`master`. Result log SHA-256:
`7a858ddd3c90dbd0e50f0b3da2874edbdceb92363ea7b78bc2ab1231d6ecbb4b`.

Two Linux runs of the private mixed-append fixture (`tidefs/tidefs@f44fbb2f2`)
used one Store append ticket for either an ordinary receipt or a canonical
pair. Both contention orders refused the loser before posting, preserved
the original wait handle, and served an exact guard read during the hold.
The canonical waiter stayed asleep through selection and woke after final
sync. Discarding an abandoned terminal result fenced further appends;
strict canonical reopen recovered the predecessor even though generic Pool
`get` returned no root. The fixture used a synthetic root and manual retries,
not mounted parking or provider-loss drain. No runtime change on `master`.
Result log SHA-256:
`a87e00e6b80110013cc65bb19f0ab8bb4ca9b01df0a92115a819df1081fb83cd`.

`SharedAppendFrontier.v` checks one Store reservation for ordinary receipt
and canonical rebake appends. A live conflict waits on the existing ticket;
an abandoned write fences the frontier after terminal collection. An
ordinary receipt install does not select a root. Canonical prepare keeps
publication exclusion through the existing selector and final seal, even
after the write slot is released. Test both contention orders with one
staged delta and the same bounded provider before integrating. No runtime
change.

Two Linux singleton runs (`tidefs/tidefs@d24d992d2` plus a scratch patch)
released the mounted owner while a canonical prefix worker was held. An
exact file read and a sibling lookup completed. A separate pending gate
refused conflicting Pool and Store appends without requiring reopen. The
owner matched the returned prefix, used the existing selector and final
seal without rewriting the prefix, and reopened the signed successor.
The fixture retained duplicate encoding and did not exercise an installed
frontend or bounded shared lane. No runtime change. Result log SHA-256:
`f3a57328c47d010b5119aa326603da647e50d201203796c7609b360a6f63bdeb`.

Two Linux singleton sweeps (`tidefs/tidefs@5d7f8fe7c` plus a scratch patch)
handed the exact canonical prefix to a worker under a broad mutation fence.
Conflicting Pool and Store appends refused while queued, after the worker
finished but before collection, and after the abandoned result was discarded.
The exact prefix reached the member without moving the live frontier or
selector. Fresh read-only open recovered the signed predecessor and file
bytes; serial controls reopened the successor. This did not release the
owner borrow or implement scoped admission. No runtime change. Result log
SHA-256: `0ed22dbcfe80b80a98597bfaaf44d5dceda21ed37e766bab2fc8cedbc33036c6`.

Two Linux singleton sweeps (`tidefs/tidefs@da784fa11` plus a scratch patch)
checked the encoded prefix against the live owner, exact selected receipt,
and append frontier. The fixture refused a foreign owner, 1,531 bytes of
buffer credit for a 1,532-byte prefix, and a stale ticket after an unrelated
append moved the frontier without changing the selector. No stale attempt
wrote the canonical prefix or acknowledged. Fresh read-only open recovered
the signed predecessor; uncut controls reopened the successor. This was
revalidation only, not a reservation or provider post. No runtime change.
Result log SHA-256:
`cc2a7d51059d3a30383c931247a33cc7d3612a17d953c34b5ec328002b9f57be`.

Store append and inventory relocation now use one frame encoder. The
encoder borrows the payload and supplies the same header, footer, and
integrity trailer. The callers still own buffer allocation, write order,
tail handling, and publication. On Linux, 30 targeted tests passed,
including signed rebake reopen and refusal to select a damaged staged
checkpoint. No reservation, executor, or selector changes. Test log SHA-256:
`23d810f37981492bfa5309fbaee5e39e248d94709863ce189ba8b69105f56244`.

Two Linux singleton sweeps (`tidefs/tidefs@399aa9082` plus a scratch patch)
encoded the canonical root, linked receipt, and tail without changing the
live cursor or indexes. The encoder refused 1,531 bytes of buffer credit
and matched the serial publisher's 1,532-byte buffer exactly. The pre-write
cuts reopened the signed predecessor; uncut controls reopened the signed
successor. This does not reserve a physical range or fund the full publish.
Keep the duplicate encoding off the runtime path. Result log SHA-256:
`d36dc521f2eaefdbe31fe98744ff26960746ea82aceea6ad6e5f62d85c1a6ea8`.

Two Linux singleton sweeps (`tidefs/tidefs@84aed8110` plus a scratch patch)
cut the signed publisher just before its 1,532-byte canonical prefix write.
Store had assigned both births and advanced its in-memory cursor, but the
old tail was still on media, the selector still named the predecessor, and
no publisher acknowledged. Fresh read-only open recovered the exact signed
predecessor and file bytes. Uncut controls wrote the exact staged prefix and
reopened the successor. This identifies the write boundary; it does not
test an asynchronous reservation or owner release. No runtime change.
Result log SHA-256:
`f90d96a54db5530196dba4a7bc95572c38313bcae0d5c474984839aa740f01ad`.

`RebakeWriteCustody.v` checks separate release of write completion credit
and append space. The serial append plan is not a reservation outside
the Pool borrow, and the private provider's import lock does not exclude
overlap within one Pool. A possibly posted write retains both charges
until exact terminal collection. An abandoned or failed write can then
release its completion slot but not its range without allocator evidence.
No runtime change; custody on the canonical append path remains open.

Two Linux singleton runs (`tidefs/tidefs@20f577797` plus a scratch patch)
held the existing detached member read pin in a one-result test slot after
the requester dropped its reply receiver. An unrelated read succeeded.
The conflicting exclusive read refused before worker execution and after
completion while the result was uncollected. Collecting and discarding the
result released the pin; the exclusive retry returned the exact bytes.
This was a read-side fixture, not a shared executor or kernel cancellation
test. No runtime change. Test log SHA-256:
`ccf833abc7044ddef26ab55b0f8d844b9b8a8aa220067d538df6f4611af735c7`.

Two Linux singleton sweeps (`tidefs/tidefs@ebeadc588` plus a scratch patch)
killed the existing signed publisher at three boundaries. Cuts before the
successor append and after prepare readback left both selector copies on
the predecessor. After the first selector copy's write, barrier, and
readback, one copy named the successor and one still named the predecessor.
The first two cuts reopened the predecessor; the third reopened the
successor without a publisher acknowledgment. The uncut control returned
success and both copies named the successor. Each case passed two fresh
read-only opens that checked the exact signed root and file bytes without
changing the member. Process loss only; no runtime change. Summary SHA-256:
`f2f4cfd9b211a9c6f16096172e655a4e191d71aded6ad71efa6f39a16d5a7bb1`.

`RebakePreparedSuccessor.v` checks the ordered handoff for an admitted
optional singleton commit. A completion for another ticket or phase does
not advance it. Failure after issue requires recovery, not preflight
refusal. One selector copy can suffice for recovery, but acknowledgment
requires both verified copies, the final seal, and a current owner. The
model assumes verified completions; it does not bound the carrier or
implement buffer custody. No runtime change.

In two Linux singleton traces (`tidefs/tidefs@b57dbe5a8` plus a scratch
patch), one 1,436-byte positioned read covered both adjacent canonical
predecessor frames; the test verified the selected receipt and payload
from memory. A one-byte credit shortfall, a deferred tail seal, and a
displaced payload each refused before any member read. A deliberately
shortened 17-byte request stopped without retry. The ordinary publisher
still selected and reopened the signed successor. This tested only the
read envelope; no production or durability change. Trace summary SHA-256:
`95cd462757a089d0fc2fade717d2201d8a08e9ea1f97f855f4b90248b030f32f`.

In two Linux singleton traces (`tidefs/tidefs@1ede178aa` plus a scratch
patch), exact-location verification of the clean canonical predecessor
took three reads (1,436 bytes). A newer unselected 256 KiB canonical
payload made the diagnostic defer without member I/O. The ordinary reader
read the entire newer payload, then recovered the selected bytes. The
signed filesystem fixture reopened the predecessor and later selected and
reopened the successor using the ordinary publisher. This tests a
conservative binding rule, not a bounded executor or all valid layouts.
Trace summary SHA-256:
`8265bef01a87953c5cb7ca5c076c517480d14162edbb7415047c94634da7a343`.

Source audit (`tidefs/tidefs@a4228e881`) found that the ordinary signed
rebake publisher cannot enforce a full device-work quote. Its two full
Pool seals can perform pending Store work, its strict predecessor read
can traverse retained payloads, and exact I/O helpers can reissue partial
or interrupted transfers. The clean Store predicate excludes several
seal branches but does not quote the Pool checks or locate the predecessor.
Keep the ordinary publisher for its existing callers; the optional lane
needs exact physical bindings and a bounded executor that preserves the
same durability order. No runtime change or new carrier run.

Two Linux singleton traces (`tidefs/tidefs@33384b0fa` plus a scratch patch)
put a test gate ahead of the signed rebake publisher. A one-byte tail-write
shortfall, a missing dependency-seal slot, and a stale append frontier
each refused without entering the planner or issuing member reads, writes,
or syncs. An unrelated immutable append moved the frontier but did not
change the selected receipt. Reopen recovered the predecessor after the
refusals and the signed successor after an admitted control. This tested
the gate's placement, not a full commit quote or production reservation.
Trace summary SHA-256:
`36306feea70e14c29c6009bf76f3b64fe201e44dc1434fe6b726b3cefd100a26`.

`RebakeCommitPreflight.v` checks a root-only raw-singleton admission rule.
With protected append space intact, the model still refuses when one write
byte or one barrier slot is missing. It also refuses a stale quote or a
receipt-generation rollover. The model assumes a live binding and a valid
device-work quote; the trace counts are not that quote. No runtime change.

Reanalysis of the same two signed rebake traces identified the pre-append
write as the empty dependency batch's raw tail terminator. Each wrote
96 zero bytes, read them back at the same offset, then synced before the
successor append began there. Charge this I/O even though it consumes no
new record birth. The trace did not exercise a receipt-generation rollover.
No runtime change. Attribution summary SHA-256:
`b8605ec4a21d66b911dc401ed151c48cadf80bac0657bc5d63b9c7a4842dc1b1`.

Two Linux raw-singleton traces (`tidefs/tidefs@f12606615`) separated the
signed rebake publisher's final typed-root reread from its canonical Pool
commit. The reread made three member reads (1,402 bytes). After it, the
commit made 19 reads (6,732 bytes), four writes (1,788 bytes), three
`fdatasync` calls, and two `fsync` calls. Planning issued a 96-byte write
and one of the `fsync` calls before the root write was marked started.
The stale capture returned without member I/O; the successful arm reopened
the exact signed successor. These counts describe the fixture, not a
physical-I/O bound. No sync or selector behavior changed. Trace summary
SHA-256:
`880073a81e76bba5e7a6cfa010660135f7fa04a2df803fc9ed9a50fd6e7f35c3`.

In two Linux raw-singleton runs (`tidefs/tidefs@3b0c2c8dd`), one diagnostic
ledger covered the existing signed loader and publisher's typed-root
reread. The loader used eight metadata reads (1,422 body bytes) and three
content reads (262,364 body bytes). One byte less content credit stopped
validation. Credit for the loader but not the final root reread stopped
publication. Both refusals left the predecessor and append frontiers
unchanged. One extra metadata read and 192 body bytes let the signed
successor select and reopen. The ledger reserved 36 control submissions
and 14,520 control bytes on the successful arm. These are ledger charges,
not total member I/O: the canonical Pool commit was outside this budget.
No production change. Log SHA-256:
`ac15074174e54301c5a7d215e3883e159477a31d39039a660c643e9478eb90f9`.

A Linux diagnostic (`tidefs/tidefs@4325ca4e9`) exercised a one-shot
positioned reader on a staged signed root. Exhausted body count and
insufficient control bytes issued no member reads. An injected `EINTR`
and a separate 17-byte short return each stopped after one receipt
request without returning control credit. The success arm requested
1,402 member bytes in four calls: 1,210 control bytes and 192 body bytes.
The ordinary signed loader and selector still passed and reopened the
successor. This bounds requests for the diagnostic, not wall-clock or
physical I/O, and does not change the production loader. Trace summary
SHA-256:
`c018f5f44b0d94e4690dbbde39c550a592c670162ee9e8a95e50f06864442dff`.

Two Linux traces (`tidefs/tidefs@341de0143`) exercised a test-only split
reader on a staged signed root. With 191 bytes of body credit, it read
only the receipt (493 returned member bytes). Bad header magic added a
96-byte header read but no body. With the header restored and 192 bytes
of credit, the reader returned the exact root and receipt, then refused
another body read without replenishing credit. The ordinary signed control
selected and reopened the successor. This tests one admitted object,
not a whole-attempt or physical-I/O bound. No production change. Trace
summary SHA-256:
`7fda348977866af5f1c3c5142c9702b41fc2c5367ff1b4cb27d6fb46977da1b8`.

In two Linux raw-singleton runs (`tidefs/tidefs@5e38f8f0c`), the exact
member reader returned the staged typed root (192 bytes) and its receipt.
For a retained chunk it refused the 131,072-byte decoded length and
accepted the 131,116-byte encoded length. The fixture obtained the encoded
length by an ordinary read and separately ran the existing signed loader
and selector. This verifies the planner on two real dependencies, not
whole-attempt admission. No production change. Log SHA-256:
`e75edf5032d8e948a4000a9c250cbe1471ee1b56c1254c130d68b904e2b26335`.

In two Linux raw-singleton runs (`tidefs/tidefs@471cd97d0`), the signed
rebake successor inherited a chunk from an unrelated, unchanged file.
The 131,116-byte stored body was outside the staging batch. Changing one
byte made semantic reload refuse without an append or root change; the
staged root and the chunk's receipt still matched. Restoring the byte let
the fixture select and reopen the signed successor. Budget content reads
as well as metadata for a complete reload. No runtime change or total I/O
measurement. Log SHA-256:
`dc3537a50d209cb6745521c86662dbba5b379e32fb77cd7c44c33ba2abc52f6c`.

A Linux file-backed singleton diagnostic (`tidefs/tidefs@1dbd6f939`)
staged five root and metadata objects totaling 2,802 bytes. Its signed
successor inherited 43 metadata bodies. The authenticated manifest implied
at least 48 object reads for a complete metadata reload, above the proposed
ceiling of 32. The fixture stopped before selection; read-only reopen
recovered the exact predecessor and file contents. A smaller control staged
seven objects totaling 1,250 bytes, had a lower bound of eight reads, and
passed semantic reload, selection, and signed successor reopen.

The larger fixture needed the attached owner's committed inode and directory
write indexes to reuse those entries. The reloaded candidate without the
indexes tried to rewrite the unchanged inodes and exceeded the staging cap.
The diagnostic counts a lower bound, not actual member I/O or all data
reads. Its refusal is test logic, not production admission. No runtime
change. Log SHA-256:
`dbcdfeec9716390af3afce63161c88c185e3d68854e4ff3b1c05eec4bb8bea43`.

An ordinary strict Pool read can touch a larger unreceipted body before
returning the exact predecessor. On a Linux file-backed singleton
(`tidefs/tidefs@f3e05023b`), two traced runs of the raw replacement fixture
read the newer 256 KiB same-key body before recovering the exact 4 KiB
predecessor under its unchanged receipt. The existing exact-record planner
refused after one member read (493 bytes) with no overlap with either
payload. Before the append, its control admitted the predecessor and the
prepared read returned the exact 4 KiB. Both runs also reopened the later
successful replacement with its new receipt. Counts are returned member
syscall bytes, not physical I/O. The planner is not the proposed rebake
limiter; ordinary recovery remains unchanged. Trace summary SHA-256:
`bb1da36ddccd5080865ca7726bbc08dee4b5156b3f2e3b42b8b3ce228a68cc64`.

Bounded rebake validation spends read count and bytes at submission, not
on successful delivery. Failed or cancelled reads do not replenish the
attempt. Terminal provider release and result collection free custody,
not work allowance. The model checks both limits across an issued trace;
no runtime, worker, or carrier behavior changed.

For bounded rebake validation, admit payload bytes inside the strict Pool
read. A best-available receipt lookup is not strict current authority, and
checking only the strict reader's returned length comes after allocation
and I/O. The first design admits a bound plain singleton record and refuses
unsupported transforms or a newer unreceipted body without history fallback.
The model checks refusal before body issue and receipt revalidation after
it. No runtime change or trace result for the proposed reader.

The Pool selector does not validate a signed filesystem transaction. On a
Linux file-backed raw singleton (`tidefs/tidefs@bf6d09aa9`), a diagnostic
changed and synced one byte in the receipt-backed transaction manifest after
the protected batch, while leaving the typed root intact. The manifest's
placement receipt still matched. Filesystem validation refused the damaged
transaction before selection. When the diagnostic deliberately skipped that
validation, `PoolRuntime` selected the intact typed root; read-only Pool reopen
found that root, but signed filesystem recovery refused its manifest.
Restoring the byte made the ordinary signed rebake fixture pass.

This is the intended abstraction boundary, not a safe rebake sequence:
`PoolRuntime` is format-neutral and checks the exact typed root and receipt.
The filesystem caller owns the signed transaction. Keep its bounded semantic
reload and Pool selection in one owner-serialized publication step; do not
publish directly from staged in-memory bytes or root receipt equality.
The 32-object, 2 MiB staging cap covers new writes, not inherited metadata
bodies. The first serial trial must admit the complete reload against an
independent budget. The design model checks that staging can fit while
validation cannot. No runtime, allocator, native recovery, or mounted
behavior changed. Diagnostic log
SHA-256: `f29213016a320066bb615f3dc8e73967de65f8b5c6ab8a900420e14f603685e0`.

The Linux raw-singleton regression damages the staged typed root after a
successful protected batch. Its placement receipt still matches, but the
publisher's strict reread refuses before any append or root change. A
read-only reopen recovers the exact predecessor. Keep the publication-time
payload check: staging readback proves what survived the staging barrier,
not what is readable when the publisher selects it. No runtime change.

The serial replacement stager checks the captured root before sealing an
ordinary Data batch. Each batch is limited to 32 objects and 2 MiB of
payload. The admission plan includes bodies, receipts, and the generation
marker, and leaves pending foreground claims and selected file reservations
untouched. On a Linux raw singleton, insufficient credit refused the batch
without advancing the append frontier. A funded retry returned exact
receipts without appending again. The signed reopen fixture now stages its
transaction metadata and typed root in one protected batch. The Linux test
verified no append when foreground claims blocked that batch or when it
exceeded either bound, and recovery still ignored it until explicit selection.
Ordinary transaction sealing is unchanged. This does not reserve a whole
rebake, start a worker, or make old space reusable.

A Linux raw-singleton filesystem test prepared a signed replacement
transaction for a sparse file, copying one verified chunk to a new key and
receipt. Normal read-only reopen ignored the staged root before selection.
After publication through the Pool receipt fence, reopen selected the new
chunk, preserved the exact file bytes and hole, and read the retained
snapshot through the old receipt. The test drives staging directly; it
adds no mounted rebake caller, power-cut result, or space-reuse result.

PoolRuntime can select one staged filesystem root through the existing
raw singleton receipt fence. It checks the captured owner, Pool root,
placement epoch, filesystem binding, and exact staged receipt. Root
publication leaves foreground claims and selected file reservations
protected. The Linux PoolRuntime test verified stale-source, staged-receipt,
and credit refusals, plus the retry fence after an injected final sync
error. Reopen recovered the selected replacement without changing the
snapshot or sibling volume. The test uses typed Pool roots with fixture
filesystem bytes; no mounted rebake caller or power-loss result yet.

The [serial rebake fixture](../crates/tidefs-local-object-store/tests/serial_rebake_selection.rs)
exercises the conditional Pool publisher on a file-backed Linux raw
singleton. A superseded root receipt is refused even when the new root
has identical bytes. That refusal and a publication credit refusal leave
the append frontier unchanged and do not call the encoder. A separate
Pool refusal leaves a durable replacement unselected on reopen. A funded
publication with the current receipt selects the replacement and preserves
the retained source and unrelated data on read-only reopen. No mounted
worker, power-cut result, or physical reuse was verified.

The [rebake selection design](design/foreground-storage-redesign.md#select-a-rebake-replacement-through-the-current-pool-root)
qualifies one bounded, receipt-backed move without changing protection.
The model checks exact source, policy, roster, and post-barrier destination
evidence. It distinguishes proposing a replacement from selecting it or
releasing its predecessor. No relocation or allocator behavior changed.

The [rebake reuse model](design/foreground-storage-redesign.md#count-reuse-only-after-a-fresh-allocation)
requires exact durable retirement, drained custody, selected allocator
geometry, and a fresh reservation at the old range. The first carrier
witness must recover the replacement allocation at that range. Omitted
metadata and reported free bytes do not establish reuse. No runtime change.

[Rebalance and rebake execution](design/local-fuse-concurrency.md#rebalance-and-rebake-execution-boundary)
remains open. The mounted scrub bridge records blocked rebake evidence, but
does not execute rebake jobs. Placement-runtime intents and the standalone
rebake service have no mounted publication and recovery path. Qualify one
serial receipt-backed move before attaching a dedicated worker lane.
Mounted evacuation and extent-map defrag do not qualify that lane.

The [erasure loss coverage model](design/foreground-storage-redesign.md#check-erasure-placement-against-the-losses-the-policy-names)
checks the required loss cases for one exact stripe and counts distinct
surviving indices. Rack-only checks cannot stand in for an uncovered
cross-rack loss. Serving authority and restoration remain separate checks.
No planner, repair, roster, or mounted behavior changed.

The EC projection model checks survivors and all replacements together. A
`3+2` fixture can place either replacement in a rack with one surviving
shard, provided the other goes elsewhere. It rejects placing both there:
loss of that rack leaves only two shards. A compiled mask that omits a new
member cannot stand in for the required rack loss. A passing projection
qualifies an assignment, not a physical repair or a selected receipt.

The [EC restoration capacity model](design/foreground-storage-redesign.md#fund-the-whole-repair-before-promising-restoration)
adds all repair charges in one loss history, including unsettled work.
Only mutually exclusive histories may share reserve by taking their maximum.
Two stripes that fit alone can exceed the same spare together. The model
also checks that each required shard is assigned exactly once and derives
charges only for eligible destinations. It assumes a complete inventory and
exact costs; it does not find an assignment, restore data, or establish
a deadline. Check topology separately on the same assignment. No planner
or repair behavior changed.

The [EC repair retirement model](../proofs/local-root/EcRepairRetirement.v)
checks which old physical records can enter the reclaim queue after
verified selection. It excludes both selected and retained births. The
whole batch must fit, and a change of protection revision invalidates a
stale decision even if the receipt is unchanged. The model assumes exact
identities and complete protection evidence for the old stripe. No
runtime repair, compaction, or reuse behavior changed.

Two Linux runs (`tidefs/tidefs@32ddd3f30`) compared named-history
retirement on a single raw member and a raw `2+1` Pool. Both had active
checkpoint pressure and verified the current root. The single member
returned a witness and visited its one selected predecessor. The `2+1`
Pool returned no witness without visiting history. Neither check moved
the append frontiers, and read-only reopen verified the selected root and
receipt in both cases. This tests witness acquisition, not checkpoint
installation or reuse. Log SHA-256:
`07258b76a0f0405d5b272241dda7c840c8b2ce7896d3a799528c20dc4d29c80c`.

In two Linux raw `2+1` runs (`tidefs/tidefs@28eb6f21c`), one member's
logical shard pin blocked both superseded records for that shard. An
unsynced release left both rows queued without examining them. After sync
and reopen, drain acknowledged both; it freed no blocks. The selected
stripe still returned exact bytes after read-only reopen. This verifies
the member's key-level veto, not exact retained-root coverage or physical
reuse. Log SHA-256:
`07b16711a21744241a27812b241b7e54da9b3bd7145280af39880f9c6ad56c84`.

In two Linux raw `2+1` runs (`tidefs/tidefs@ffbea035d`), a diagnostic
deliberately queued all three old shard records, then rewrote one and
published a higher-generation receipt for the same targets. With the
stable generation below that receipt, drain examined no rows. At the
receipt generation it examined all three but acknowledged only the
superseded record. The two still-current records and their queue rows
survived reopen, and strict reads returned the exact data and receipt.
Drain freed no blocks. This tests the raw queue guard, not compaction,
physical reuse, or a partial repair entry point. Log SHA-256:
`c0c29b0b82144b6b445d352efaff1f52967d9d40d34c9e1a6f7414160957ea08`.

A Linux file-backed `2+1` diagnostic (`tidefs/tidefs@848642cf0`)
removed one shard body without changing the receipt. The strict reader
refused the missing body and then a same-length refill with one changed
byte. With the exact bytes restored at a new raw record on the same
member, strict reads returned the whole object under the unchanged
receipt, both live and after read-only reopen. The two survivor records
stayed unchanged. The diagnostic used existing internal member operations;
it is not a repair entry point, a power-cut test, or a reclaim result.
Log SHA-256:
`614f1dfde639d22bb731f03a11388a11e578d4c7297ca40c00bf5425612f881c`.

The Linux file-backed `2+1` Pool repair regression removes shard bodies
without removing the selected receipt. After reopen with one missing body,
the repair read reconstructed one shard but wrote three new shard records:
384 KiB of stored payload for a 256 KiB object, before framing and receipts.
Read-only reopen found the replacement receipt and exact bytes with no
explicit sync after the repair call. With two missing bodies, repair
returned no result, kept the old receipt and append frontiers, and left
the stripe unreadable by the strict path. This tests the Pool path, not
mounted recovery, loss of a member, or rack independence. No runtime change.

The ordinary local erasure Pool defaults to two dedicated parity workers
for eligible receipt stripes. Encoding and the reconstruction helper calculate
disjoint byte windows without owning placement or publication. Healthy
reads and small stripes do not start parity workers. The [3+1 mounted
fixture](../validation/mounted-parity-workers/README.md) verified durable
writes, byte-exact cold reads, and refusal of a damaged shard. Separate
unit tests checked reconstruction and contiguous output across a partial
final worker window. Ordinary strict FUSE reads still reject a damaged
shard; this does not add degraded FUSE recovery or repair. Three
alternating 8 MiB Linux trials took 3.27 vs. 3.22 s at the median for the
write and both syncs (`b2a4bfd23` vs. `cd6e8dae6`). The runs varied too
widely to claim a speedup or OpenZFS parity.

`pool mount --active-worker-limit N` caps concurrent extra read, write,
scrub/repair, checksum readback, and parity workers under one mounted Pool
owner. The lanes keep separate executors. If a batch cannot reserve its
slots, it runs inline without waiting for another lane. The default keeps
existing per-lane limits; zero keeps these jobs inline. Attached filesystems
share the owner's budget and cannot override it.

The [held child read fixture](../validation/local-read-progress/README.md#shared-worker-admission)
showed that a parent write finished inline while a child read held both
slots. After the read joined, a second write and a later scrub each started
their own workers. The zero-limit run completed without worker threads in
those lanes. A 3+1 erasure run with limit zero also stayed inline, verified
exact data after reopen, and refused a damaged shard. The same-parent scrub
comparison without a limit had widely varying results; it establishes no
speedup. The limit covers admitted activity, not idle threads, total process
threads, or multiple owners on a host. Node-wide cluster accounting remains
open.

The [two-owner Linux fixture](../validation/local-read-progress/README.md#two-owners-on-one-node)
verified the limit is per owner, not per node. In three runs on
`tidefs/tidefs@73e19d73d`, two owners each reserved two read workers at the
same time. One read completed while a worker in the other owner was still
held. After killing the held owner, both Pools reopened with their exact
committed bytes. This tests local FUSE, not a clustered mount or a
node-wide limit.

On Linux, ordinary local mounted owners can share a fixed
[host worker budget](design/local-fuse-concurrency.md#shared-node-worker-budget).
The two-owner fixture verified that one owner read exact bytes inline while
the other held both node slots. The second owner then used those slots after
both a normal join and, in a separate run, an owner kill. Both Pools reopened
with exact data. A zero limit, malformed policy and missing slot also kept
both owners inline. With no host policy, the two owners kept their independent
limits. Clustered mounts and other carriers do not use this policy.

Three alternating 8 MiB mounted scrub comparisons on the same release build
used two workers in both modes. Without and with host slots, the medians of
run p50s were 326 and 414 ms, respectively. Individual p50s varied from 206 to
502 ms, so the comparison does not isolate lock overhead or qualify a
performance improvement or a new default.

The cluster-enabled CLI built on Linux `6.8.0-147-generic`, and
`authenticated_remote_mount_reopens_committed_pool_on_successor_owner`
passed. That test opens its owner directly. On the same guest, real
`pool mount --cluster` received a lease for a freshly created clustered
member, refused the member during import, and released the lease without
mounting. The CLI preflight still uses a lower scanner that reads only the
short label and groups candidates under standalone validation before
attaching the lease. Do not remove that refusal to qualify a worker cap:
[lease expiry does not fence already-issued writes](design/locking-audit-checkpoint-and-recovery.md#mounted-posix-lease-expiry-is-not-a-storage-fence).
Fix clustered import and qualify storage fencing separately before claiming
clustered owner coverage.

**Physical trim stays open.** The mounted reclaim path must be competitive
before it adds physical discard. The logical volume discard and the lower
compatibility helpers do not prove that the backing member released space.

On Linux `6.8.0-147-generic`, ordinary FUSE with `--enable-reclaim` and
OpenZFS `2.2.2-0ubuntu9.5` each used a fresh, preallocated 96 MiB file vdev
on the same ext4 filesystem. Each run synced two 1 MiB files, pinned them in
one snapshot, then issued 128 unpaced 1 MiB `pwrite` + `fsync` pairs against
one file. OpenZFS used `sync=standard`, 128 KiB records, no compression or
autotrim. Timing excludes initial setup and reopen.

| Build | Completed MiB, per run | Elapsed seconds | MiB/s | p95 ms per write + sync |
| --- | --- | --- | --- | --- |
| TideFS `78248202a` | 85, 85, 85 | 81.23, 80.83, 92.80 | 1.05, 1.05, 0.92 | 4,131, 4,459, 5,339 |
| OpenZFS, same alternating block | 128, 128, 128 | 46.80, 43.78, 52.95 | 2.73, 2.92, 2.42 | 614, 522, 724 |
| TideFS `8ea37b019` | 128, 128, 128 | 96.48, 57.08, 72.27 | 1.33, 2.24, 1.77 | 1,229, 692, 930 |
| OpenZFS, same alternating block | 128, 128, 128 | 48.78, 41.90, 41.53 | 2.62, 3.06, 3.08 | 795, 585, 529 |

Before the reclaim fix, TideFS refused overwrite 86 with `ENOSPC` and
had selected only sealed append spans, not a checkpoint inventory. With
`8ea37b019`, all runs selected a checkpoint and completed the workload.
Both TideFS builds recovered the last acknowledged data, guard, and
snapshot exactly after killing the owner. OpenZFS checked the same bytes
after clean export and import. Separate TideFS export attempts exceeded
30 seconds after the sustained run on both builds; the byte checks after
killing the owner do not qualify that shutdown path. The reclaim fix's
median throughput was 58% of OpenZFS, with 1.59× the median run p95. This
is not an acceptance pass. Separate foreground sync, checkpoint preparation
and selector I/O before reconsidering a trim worker. Do not discard any
range without a durable per-member free-space decision and a fence against
reuse until completion.

A diagnostic build (`tidefs/tidefs@8a7ef1e8e`) measured newly exposed 4 KiB
aligned ranges after both raw selectors were written and verified. It
excluded the selected checkpoint metadata, all retained record locations,
and the entire successor append window. In three runs of the 96 MiB
single-member fixture, the first checkpoint exposed no new ranges outside
that window. Two runs selected a second checkpoint: one exposed 1,081,344
bytes in ten ranges (largest 131,072 bytes), and the other exposed 1,064,960
bytes in nine ranges (largest 258,048 bytes). All three completed 128 synced
writes and reopened with exact live, guard, and snapshot bytes after owner
loss. The probe did not issue discard or measure physical release.

These ranges are candidates, not an authorization to discard. The next
checkpoint can stage records or metadata there or select the range for
appends. An off-owner discard needs a bounded reservation tied to the exact
member and selected epoch that excludes the range from those paths until
completion. Do not retain or replay unreserved requests after owner loss.

A separate diagnostic (`tidefs/tidefs@5ab0d60a9`) held one aligned gap
outside the selected append window and deferred raw checkpoints for that
member while the hold was active. In three disposable 96 MiB FUSE runs,
44 to 64 further 1 MiB overwrites synced after the hold appeared while the
held bytes stayed unchanged and a checkpoint attempt was deferred. Releasing
the hold let later checkpoints select new windows. Killing the owner while
it held the range preserved the old selected epoch and the last synced file,
guard, and snapshot. One writable reopen then synced 48 more overwrites and
verified those bytes and the retained snapshot after a second owner kill.

This tested an in-process hold, not a discard syscall. Blocking a whole
checkpoint is not a production trim policy: if the append window fills
before discard settles, foreground writes can run out of space. A production
reservation must protect the exact interval without unnecessarily blocking
checkpoint progress, and prevent a replacement owner from reusing it while
any previously issued discard can still reach the device.

The exact-interval diagnostic (`tidefs/tidefs@1e76f328d`) excluded one held
range from checkpoint staging, copy destinations, and the next append
window instead of deferring the whole checkpoint. Both 96 MiB mounted
runs synced 70 more 1 MiB overwrites after the hold appeared, copied 201
records during a checkpoint, selected a new window, and left the held
bytes untouched. The release run completed all 160 overwrites. In the
other run, killing the owner while the range was held recovered the new
checkpoint and the last synced bytes. Writable reopen synced 34 more
overwrites; a second cold reopen verified the live file, guard, and retained
snapshot byte for byte.

This tested interval exclusion in that layout, not a trim request. It did
not establish that every layout has room to checkpoint around a reservation
or that an outstanding discard cannot survive writer handoff. The
prototype remains unmerged.

On the same disposable file-backed carrier, the ordinary PID-based import
admitted a new writable FUSE owner after the original owner died, even
though a test helper retained an exclusive advisory lock and a writable
member descriptor. The helper did not issue any I/O in that run. The
import-directory lock serializes changes to PID records; it does not
fence I/O against the backing member.

A second run added a test-only mount wrapper that checked the same member
lock before calling TideFS. It refused takeover until the helper punched
and synced the exact reserved 24 KiB range. The backing ext4 file released
48 allocated 512-byte blocks, and the range read back as zero. After the
helper exited, writable mount and a new file sync succeeded. Both runs
verified the live file, guard, and retained snapshot after cold reopen.
The wrapper and helper are not part of the product. This checks a local
file backend with a cooperating opener, not block discard, cancellation,
or fencing of an already-issued request across process or host failure.

On the exact default package at `tidefs/tidefs@8568c8f2` on Linux
`7.0.0-44-generic`, a separate shutdown check did not reproduce the
30-second timeout. Ordinary FUSE with `--enable-reclaim` used one
preallocated 96 MiB file on ext4. After 128 unpaced 1 MiB `pwrite` and
`fsync` pairs, the live export took 9.82 s. The owner exited normally,
the mount disappeared, and offline status reported `EXPORTED`. A fresh
read-only mount verified the live file, independent guard, and retained
snapshot byte for byte, then exported cleanly again. The two-overwrite
control exported in 1.67 s. This is one shutdown run on a different
kernel and build, not a matched performance comparison or an explanation
of the earlier timeout. Installed CLI SHA-256:
`d7875bcf0b3624c6c618cf5779a10937487e2275d7f2258292ad654b91ab2485`.

The same 96 MiB fixture on exact default package `tidefs/tidefs@81c79e99`
completed 128 synced writes in 11.52 s and exported in 14.66 s. Offline
status reported `EXPORTED`; a fresh read-only mount verified the live file,
guard and retained snapshot byte for byte and exported in 0.22 s. These
individual runs do not establish an export bound or OpenZFS parity. On the
same package the [buffered truncate witness](../validation/fuse-truncate-recovery/README.md)
still returned `EIO` on the in-range write, with the owner alive and the
4096-byte retained prefix intact. The zero-truncate ACL fix was present;
it does not fix that buffered admission failure. CLI SHA-256:
`e96b2e1c36c08d2e7f9df87917b546c3122d2551f8e9d8ffba8f9d353758baf9`.
Log SHA-256: reclaim `a19acf4c904d8b1ab6cfaca853a8e25bf994abdaabf62d9e7b3f2988379356d6`,
truncate `6f381d22cfd4f362b7baf3657d7e79132c37bf6ec45964170e974fc31b6fe572`.

`perf.parity-workers` and `pool mount --node-parity-workers` bound the
local parity lane. On the mounted 3+2 fixture, the lane grew from two to
three workers, retired them after a live limit reduction, stayed inline
on reopen with a saved zero limit, and respected a mount-local cap of two.
The unit test also verified shrink after eight smaller eligible stripes.
Three alternating default 3+1 trials (`6a329f05b` vs. `e63c96687`) put
median write plus both syncs at 3.27 vs. 2.51 s and the median of run read
medians at 17.55 vs. 17.92 ms. Timings varied; the scope is verified
worker control, not a speedup or a node-wide or cluster-wide budget.

Post-sync verification of substantial raw member batches now uses a
separate, lazy checksum executor with up to four workers. One batch can
borrow the lane at a time; a busy lane runs the unchanged checks inline.
The join returns the first physical-record error without a per-record result
allocation. The unit test preserved that error in both execution paths, and
mounted QA verified exact recovery. Three alternating same-parent 12 MiB
Zstd trials on four CPUs showed the named checksum workers in the candidate;
median write plus file and directory sync was 3.99 s before and 3.53 s after
(file fsync 2.56 s and 2.26 s). Individual runs overlapped. This is isolation
and activation evidence, not an OpenZFS or general speed claim. The member
read, durability barrier, and publication still wait in order.

Checksum readback sizes its executor to the configured admission ceiling
instead of requiring all four workers. The [mounted checksum fixture](../validation/mounted-checksum-workers/README.md)
observed zero workers before the fix and exactly two after it with a limit
of two. A zero limit still ran inline, and an unset limit used four workers
on the same guest. Every run reopened with exact bytes, including one after
killing the owner after both syncs. In three alternating pairs, median file
fsync went from 1.52 to 1.66 s, and median write plus both syncs went from
2.65 to 2.55 s. Runs overlapped; this verifies sizing and recovery, not a
speedup. The unit test preserved the first physical-record error under
both worker and inline execution.

Raw readback also limits the requested width to the independent record
groups in the current batch, before applying CPU, Pool, and node caps.
Batches too small for two verification tasks run inline. On matched Linux
FUSE builds (`tidefs/tidefs@0b42150ec` and `tidefs/tidefs@871aa9da0`), the
1 MiB write used two checksum workers instead of four; the 12 MiB write
still used four. A cap of two limited the 12 MiB write, and a zero cap kept
the 1 MiB write inline. All 15 runs reopened with exact bytes, including
two owner kills after acknowledged syncs. Median write plus both syncs was
862 vs. 689 ms at 1 MiB and 3.27 vs. 1.98 s at 12 MiB across three paired
runs per size. The unchanged 12 MiB worker count and timing variation
preclude a speedup claim. Barriers and first-error order are unchanged.

Raw checksum readback now tries a smaller worker group if the preferred
width is busy. It still runs inline if fewer than two slots are available.
On disposable Linux FUSE, locking two of four host slots changed the
foreground write from inline verification to two checksum workers. The
candidate also used three workers with one occupied slot, stayed inline
with three occupied slots, and used four with none occupied. All nine runs
reopened byte-exact, including one after killing the owner after both
syncs. Ordered errors, barriers, and publication are unchanged.

With two slots occupied, the three paired 12 MiB writes had median file
fsync of 1.10 vs. 1.29 s and median write plus both syncs of 2.43 vs. 2.40 s
(`tidefs/tidefs@bfe446a15` vs. `tidefs/tidefs@8a0bfb95b`). This verifies
use of available slots, not a foreground speedup or clustered admission.

Live `pool scrub` now uses a dedicated two-worker lane for bounded batches
of plain content on a single raw member. The owner still selects and
records findings in file order. The [mounted scrub fixture](../validation/mounted-scrub-workers/README.md)
observed the two workers, reported two exact damaged chunks in order,
and verified that the scan did not change the member. Three alternating
runs on the 8 MiB fixture put the median of run medians at 421 ms before
and 399 ms after (`07fa3600c` vs. `e3c263b17`); individual runs varied
widely. This verifies activation and refusal, not a general speedup.
Foreground admission still waits for the owner, and repair, snapshot scrub,
and transformed or redundant members are unchanged.

**Mounted independent read selection:** Open retains an admitted inode and
member source, not a byte range or physical locations. Each eligible direct
read pins the raw generation, selects its own range, and checks the exact
placement receipt and payload. The member index lock protects location
lookups, not member reads. An affected mutation withdraws the view before
it acts; a held read keeps its physical birth until completion. This replaces
the offset-zero plan. The first carrier still admits only one such view per
Pool, with existing paths for other handles and ineligible storage shapes.

The [nonzero-offset FUSE case](../validation/local-read-progress/README.md)
reproduced the writer-first wait on `da7834c48` with Linux `6.8.0-147-generic`.
The child returned the exact 1 MiB at offset 1 MiB only after barrier release.
In the reverse order, the root writer completed during the held member read.
The same-handle read after a child rewrite returned the replacement range.
On the changed build, the child returned the same cold 1 MiB **before** the
held writer was released; the reverse cut also overlapped and a child
rewrite still returned only replacement bytes. The raw store test checks a
held birth, checksum refusal, and rejection of the old source after rotation.
The filesystem test reads two distinct ranges through one view, then checks
withdrawal at the reclaim handoff. Rocq checked `ParkedReadAuthority` and
`LeasedRawRead`. This is causal overlap evidence, not a throughput or release
claim.

The [held member barrier regression](../validation/local-read-progress/README.md)
reproduced the wait on release build `08b2f32f9`: an unrelated cold direct
read waited both on the same FUSE session and on a child session on the
same Pool. Both readers returned exact bytes after the writer's barrier was
released. The same-session case still waits for the FUSE dispatcher.

An experimental direct-read lane copied validated encoded bytes under the
Pool lock and decoded them after releasing it. Matched Zstd and LZ4 reads
returned exact bytes, but 512 KiB Zstd reads regressed at the median (2.8 to
7.6 ms) and LZ4 p95 regressed (22 to 51 ms). That prototype did not remove
the blocked member-read dependency and is not shipped.

After selecting the range under the owner lock, eligible plain direct reads
on independently attached children now do member I/O on a two-worker read
lane. One bounded lease per single-raw-member Pool prevents physical reuse
until those reads complete; it does not stop appends. A held child read no
longer stops an unrelated parent write from completing its real member
barrier. In three matched runs of 512 KiB reads (`08d8f1241` vs. `75a7e5e50`), median
run p50 was 42.1 vs. 39.5 ms and p95 was 123.2 vs. 124.8 ms. The runs
varied substantially; this is overlap evidence, not OpenZFS parity or a
general read performance claim. Same-session, transformed and degraded
reads stay on their existing paths.

An eligible read-only direct handle on a `noatime` child can also finish
its first matching read while the root file's write barrier is already
held. Open prepares at most one plan per Pool: eight chunks, up to 1 MiB
of file data, with no payload prefetch. The plan holds no raw allocation
until the read acquires it. Child mutations invalidate it, and an append
window checkpoint prevents it from reacquiring a stale physical location.
The mounted fixture passed both stall orders and returned only the new
bytes after a same-inode rewrite. Three alternating matched runs of
1 MiB open-plus-first-read (`6e11b025d` vs. `a081375dc`) put median run
p50 at 55.2 vs. 32.7 ms and p95 at 206.0 vs. 150.2 ms; individual runs
varied widely. This does not qualify same-session dispatch, other ranges,
transformed or redundant Pools, or OpenZFS parity.

The complete-file write lane now grows from eligible chunk demand under
`perf.write-workers` (durable Pool property, default four) and
`pool mount --node-write-workers` (a local owner cap). Zero or one keeps
preparation inline. Linux FUSE verified lazy activation, 2-to-4 worker
growth, a three-worker node cap, live disable/reduce, persisted policy on
reopen and byte-exact writes. Three alternating 12 MiB matched writes on
four CPUs put median file fsync at 1.21 s before and 1.20 s after; median
write plus both syncs was 1.91 s and 1.47 s. These results do not qualify
other workloads, cluster-wide scheduling, or OpenZFS parity.

The pinned xfstests `generic/002` hard-link row passed on ext4 and an
installed FUSE candidate, with the independent link observer. The FUSE
`generic/001` copy chain on `b21d30ab` was interrupted by a 360 s timeout;
its summary still printed `Passed` but the run did not finish and no copy
witness was published. These were harness checks, not matched performance
runs. The timed xfstests and representative OpenZFS gates remain open.

**Taken — session four, local mounted rename verification:** recheck the
copy-chain row on the installed integrated master build and verify the
reclaim fix once it lands. Session three owns reclaim ordering and root
protection. Keep the existing acknowledged rename and recovery boundary;
clustered rename, shared close, and OpenZFS are separate lanes.

### Raw mirror checkpoint preparation

`7da8e0706` stages the new canonical
root and its unselected receipt in one bounded append per member. The Pool
still seals both members and their reclaim rows, checks both payloads and
receipt parents, and uses the existing ordered selectors and final FUSE
barrier. It fences on failure after opening the batch; no rollback rewrite
can obscure the predecessor. Rocq checked five ordering and recovery
properties in [MirrorCheckpointPrepare](../proofs/local-root/MirrorCheckpointPrepare.v).
This assumes the member barriers persist and the selector copies are
isolated. The exact landed source passed all 73 focused raw Store tests
(log SHA-256 `cda859c90f511023e698f2808682a6a5197b9eb4caea389f71ddfc0956d21b2e`).

The default Nix install from `3f5f967d0ff6675714294923d1966c8e6616fc50`
(CLI SHA-256 `f0301035da840f89fee350fa819c916bbbed568c996d5ce42a405d82ad60d3bf`)
passed the mounted rename final-sync fault and healthy owner-loss controls
on Linux `6.8.0-147-generic`. On Linux `7.0.0-44-generic` in KVM, whole-VM
cuts before selection kept the predecessor; cuts after the first selector
completed the exact successor. This held in both FUSE-first and ublk-first
orders, with a second cold boot after export. A damaged lagging prepare
made read-only import refuse without changing either member. The earlier
payload-barrier cut also passed in both orders. The 64+64 and 64+96 MiB
pressure arms synced 115 and 143 MiB respectively, refused the next write,
exported cleanly and reopened byte-exact. These results do not qualify
physical power loss or sustained FUSE refill.

| Installed gate | Log SHA-256 |
| --- | --- |
| final-sync | `da094cc1825040495549ad53d8ea31bfa9e483257e9b048ac1be65570fb1bdf6` |
| prepare | `23bbdde550741788491c069d8f670cc246ab6d16729c46c8d25317bda6ee9a37` |
| select | `63f6fbcceb892455f1e7d1a11edfba49a4815f5bc716780c5f2e998a73369c8c` |
| payload | `e6b70146c5de24227eb9c8e4bc8781e0a6d8e948b20d919092f74086cd1228db` |
| pressure-64 | `389747019f8ce3b37a7985bcfb4fd3cac9d36b2bee6827fe3100eccb03d290b4` |
| pressure-96 | `69661dc9f327683cb920fed98cf0a5240c57f35071a7c78fc0d2783c522424ca` |

A same-host diagnostic compared the default packages from `4bbdd0893`
and its child `70a3e9aec`, before the rebase. Each run used a fresh pair
of preallocated 256 MiB loop members on Linux `6.8.0-147-generic`, eight
warmup pairs, then 96 serial `rename` + directory `fsync` pairs. All 12
runs verified the exact name, inode and contents before export and after
read-only reopen. The early series varied too much to attribute a speedup;
a repeat with no concurrent package build favored batching in all three
pairs. This measures a narrow local workload against TideFS, not
`generic/001` or the equal-durability OpenZFS gate.

| Series | Serial median pairs/s | Batched median pairs/s | Serial median trial p95 (ms) | Batched median trial p95 (ms) | Ordered logs SHA-256 |
| --- | ---: | ---: | ---: | ---: | --- |
| Early | 13.97 | 2.38 | 110.61 | 808.62 | `661b8f5072c70c70d1af63c45fa1dbf220ebf1e6e4d13d5b85f96c0280d34b6d` |
| No concurrent build | 22.41 | 38.94 | 59.88 | 32.55 | `cdf38a1ac9da1fd79c0c6c5400d1c1dfe4847ccd15d6e9a57f5a445403a52c0c` |

### Mirrored copy chain

The complete pinned `generic/001` row passed on installed FUSE candidate
`8b6b7de2` and ext4 over Linux RAID1. Both independent copy witnesses matched.
Both used two thick 1 GiB loop members on Linux `7.0.0-44-generic`. Elapsed
runner time was 230.40 s on TideFS versus 7.69 s on ext4. The runner unmounted
FUSE, so the wrapper could not verify its final drain and export. This was
one diagnostic pair, not a matched durability or performance acceptance run.

The namespace-isolated repeat used the same pinned row, kernel, and member
geometry. The runner could unmount its copy while the operator's mount stayed
live for `sync -f` and clean export. Both runners and independent witnesses
passed. On the installed `131bc1fc` candidate, runner plus drain took 196.22 s,
versus 7.44 s for ext4 RAID1 (26.36×). Close took a further 18.58 s for TideFS
and 0.03 s for ext4. This single diagnostic pair is far outside the 1.25× row
limit; it does not qualify performance or replace the alternating series on
the shipped build.

The default package from `0c780270` passed three alternating pairs against
ext4 RAID1, with exact independent copy checks, final drain and clean export
in all six runs. Runner plus drain took 239.40, 373.44 and 399.02 s on TideFS
versus 6.89, 10.90 and 11.54 s on ext4. The median ratio was 34.28×, against
the 1.25× row limit. Median clean export added 27.05 s versus 0.033 s. These
runs establish a performance failure for this installed revision, not a
controlled regression against the earlier single pair. Session four owns the
comparison; session eight owns healthy FUSE close batching. Keep the final
drain and export in the next run using the [paired row runner](../validation/mirrored-generic001/README.md).

On the replacement Linux `7.0.0-44-generic` guest, the default package from
`fbb129d4` passed the same six row runs, including the independent copy
witness, final `sync -f`, and clean close. `tidefsctl` SHA-256:
`73e3e8bc373d2133abe9dedf004cf3cb1d8790af8f00823199945a5b1b8d66ac`.
Runner plus drain took 164.61, 261.21, 245.18 s on TideFS and 6.59, 6.42, 12.38 s
on ext4 RAID1, in alternating pairs. The median was 245.18 s versus 6.59 s
(**37.18× against the 1.25× limit**). The separate median close was 11.54 s
versus 0.018 s. No benchmark or build overlapped on that guest, but I/O
pressure varied on the shared machine. This rejects the row on this package;
it does not establish a regression against the series on the previous guest,
or qualify newer source or the OpenZFS workload.

On these Linux `7.0.0-44-generic` runs, `sync -f` was timed as a live mount
syscall, not as a verified durable FUSE barrier. This kernel does not forward
TideFS `syncfs`. The row's copy check and subsequent clean export still count,
and even the runner alone misses the 1.25× limit. Before accepting performance,
repeat with a kernel that forwards `syncfs` and verify the actual owner
barrier separately. Do not compare the short syscall with a working drain.

**The comparison kernel forwards the mount-wide barrier.** With the same
installed `tidefs/tidefs@b0867c4f` CLI in two isolated KVM boots, file `fsync`
completed one FUSE request on both kernels. `sync -f` sent `FUSE_SYNCFS` only
on Linux `7.4.0-070400rc6-generic`, where it completed successfully. Exact
readback after owner loss in that run does not isolate `syncfs` durability:
the sync child inherited the writer and sent a separate `FUSE_FLUSH` as it
exited. Probe log SHA-256:
`8573cd42cbdd8a9d559a7eec3455115013f85351537d4083ea9870ac878359e0`.

The corrected probe starts the sync child before opening either writer. On
mirrored writeback FUSE with installed `tidefs/tidefs@55b680cb` and Linux
`7.0.0-44-generic`, the file-sync control completed, but `sync -f` still
sent no `FUSE_SYNCFS`. The trace recorded neither per-file flush nor fsync
for the outstanding batch. Corrected negative-control log SHA-256:
`42f49fcc2e380dd6505558ff317fd6a73d86dc3f89ac4f9e961b4c625f546796`.
On the installed `tidefs/tidefs@960d26d4` package with two equal loop
members and Linux `7.4.0-070400rc6-generic`, the corrected probe sent one
`FUSE_SYNCFS` request and matched its successful completion. The trace
showed no separate file or directory barrier for the batch. With both
writer descriptors still open, the probe killed and reaped the owner.
After a fresh read-only mount both names and byte images matched exactly.
This verifies an owner cut, not a VM or power cut, on the same package and
kernel as the paired run. Positive-control log SHA-256:
`8a8005e6d518b34d0a070b4a7463d35483d698e208dc88eb8be6ea54dc4715a6`.

**The corrected mirrored `generic/001` comparison missed the time limit.**
On Linux `7.4.0-070400rc6-generic` the installed default package
`tidefs/tidefs@960d26d4` and ext4 over Linux RAID1 each ran the complete
pinned copy chain three times, alternating on the same host. Both sides
used fresh, fully allocated 1 GiB loop members in pairs. All six rows passed
with independent exact copy witnesses. Tracing was off during timing.

| Filesystem | Row + `syncfs` by run (s) | Median (s) | Separate clean close by run (s) |
| --- | --- | ---: | --- |
| TideFS FUSE writeback | 175.117701, 157.904420, 161.666364 | 161.666364 | 11.392701, 10.985018, 11.526957 |
| ext4 RAID1 | 7.400284, 6.614858, 6.728197 | 6.728197 | 0.017180, 0.016749, 0.019356 |

The median ratio was **24.03×** against the **1.25×** limit. TideFS spent
0.489–0.603 s in the final drain; almost all elapsed time came before it.
This verifies one row and its independent copy witness, not OpenZFS
parity, the full xfstests set, or physical power loss. Series log SHA-256:
`9a271eaa788ba2e703333a17eb33cfc7fb73d3bc47484b53dc04845933b85dd6`.

**Rename dominates the copy-chain row, not close.** A separate FUSE trace
of the same installed package recorded 160.06 s in the row, with at least
one request outstanding for 151.95 s. Across 200 rename requests, elapsed
request times summed to 111.69 s. The 1,807 `COPY_FILE_RANGE` requests
summed to 36.02 s, and 5,558 `FLUSH` requests summed to 0.64 s. The row
and independent copy witness still passed. Request times may overlap;
this trace locates costs at the carrier, not inside the filesystem or Pool.
Trace summary SHA-256:
`58c288bed3e8da4ac54d6de3436ba82659b622b37dc6a131ee518183badfa073`.

**Foreground reclaim dominates rename latency.** A second trace used
entry and return probes on the installed `960d26d4` binary on Linux
`7.0.0-44-generic`. Both the pinned row and independent copy witness
passed; all 200 FUSE renames succeeded without overlap. Of 108.13 s in
those requests, 84.05 s were inside 124 foreground reclaim calls, 13.23 s
were inside root preparation and publication, and 0.71 s were in the
final member sync. The namespace edit itself took 0.04 s. The trace did
not enter the singleton checkpoint selector or canonical reclaim
protection helper, so the singleton speedups do not establish a fix for
this mirrored path. This diagnostic is not a new `syncfs` comparison:
the kernel did not forward it. Session three owns the shared reclaim fix;
session four will recheck the copy-chain row and acknowledged rename
recovery on the resulting installed revision. Phase summary SHA-256:
`0008dc8d51eac66e170ba5e20f0e7b2780911fd1f6f784ce90c3aa027f4909f7`.

**The local rename fence passed on the shipped revision.** The installed
package from `tidefs/tidefs@9e12af33` ran the
[mounted regression](../validation/mounted-rename-final-sync/README.md) on
Linux `7.0.0-44-generic` and two mirrored loop members. After `EIO` at the
final barrier, the same owner refused a later rename and directory sync.
Fresh read-only import found the selected first rename with its original
inode and bytes, and left the second name unchanged. The no-fault arm
also recovered the acknowledged rename after owner termination without a
later sync. These were owner-loss tests, not physical power cuts.
Evidence log SHA-256:
`004a5d91eb70bccee0ca48f8a3205459e5162bfe9491d9db6e40071fd9ec0e17`.

**Mirror reclaim is faster, but the copy-chain gate still fails.** On
`7.4.0-070400rc6-generic`, the installed combined QA build
`tidefs/tidefs@7206a3c5` includes the mirror reclaim change and the local
rename fence. Three alternating pairs each completed the pinned row and
its independent copy check on two 1 GiB loop members. Median row plus
filesystem drain was **120.98 s** on TideFS and **6.54 s** on ext4 RAID1
(**18.50×**, limit **1.25×**), down from **24.03×** on the earlier build.
The same new binary completed a traced Linux FUSE `syncfs` request, then
recovered two exact files on fresh read-only import after owner loss.
The durability probe ran outside the timed series. Neither test was a
physical power cut. Session four continues to own the copy-chain gap;
shared reclaim remains with session three.

Paired log SHA-256:
`e430133f6d67f5037c3ea51270cdacd9243facec97d79db3802fd9e5adf8911d`.

A separate loss-free trace on the same installed binary joined all 200
successful, nonoverlapping renames and all 1,807 successful copy requests.
Of 74.12 s in rename requests, 48.92 s were inside foreground reclaim,
including 2.05 s in the canonical protection walk. Root preparation and
publication took another 13.63 s; the final sync took 0.76 s. The namespace
edit took 0.04 s. The copy requests totaled 37.13 s, with 36.21 s inside
content cloning and no entry into the streamed-copy batch path. Request
totals are not CPU time. The trace ran separately from the benchmark.

**Taken — session four, mounted whole-file copy:** identify the remaining
cost in the VFS content-clone path and verify any change against the same
copy row and recovery contract. The 48.92 s remaining in reclaim still
needs the shared work owned by session three; these two costs require
separate changes. Trace summary SHA-256:
`1ceb95deb10224e2b4414206576fd85ee079db5c9128a5f101aaa5d945a213bb`.

A second loss-free trace used the same QA binary (`tidefs/tidefs@7206a3c5`)
on the older Linux `7.0.0-44-generic`, so it is not a `syncfs` or timed
acceptance run. Across 1,807 successful mounted copy requests, 2,362
individual destination leaf writes took **20.72 s**, against **1.88 s**
in verified source leaf reads and **0.03 s** in leaf encoding. The
separate manifest write was not measured by the leaf probe. Session four
is checking whether the existing Pool batch can seal a bounded copy's
leaves and manifest together without changing source verification, the
receipt bindings, or destination visibility on failure. Trace summary
SHA-256:
`3ed1f8798521d2b4b6558eb7766ddbf7b68585facecdd27e0f10f1cd11d0cc87`.

**Bounded copy batch: recovery passed, performance gate missed.** On an
installed candidate and its exact parent (`tidefs/tidefs@eb7926ad`), the
pinned `generic/001` row, independent copy witness and clean close passed
on two fresh 1 GiB members for every run. Both TideFS builds separately
verified kernel forwarding of `syncfs` and exact reopen after owner loss
on Linux `7.4.0-070400rc6-generic`.

| Installed path | Row plus drain, seconds (run order) | Median |
| --- | --- | ---: |
| ext4 RAID1 | 7.787 / 6.589 / 6.514 | 6.589 |
| TideFS parent | 579.644 / 435.980 / 204.196 | 435.980 |
| TideFS copy candidate | 213.358 / 201.384 / 130.855 | 201.384 |

The candidate median was **30.56×** ext4, above the **1.25×** limit.
The large timing spread precludes a precise speedup claim. Series log
SHA-256: `3b43eb120bdfbf6100b699b2b3edef5d78f33cdf745dc4c1c5f0a55976a670ef`.

A separate test on Linux `7.0.0-44-generic` injected one member-barrier
`EIO` into a mounted sparse copy. The destination stayed empty after
owner loss and fresh import. A retry through a fresh owner and a separate
no-fault copy both recovered exact bytes and holes after destination
`fsync` and owner loss. This was not a physical power cut. Recovery log
SHA-256: `4cf293b8d28ed940592b367c2e1f0a18457b85fa7d028988ce429fe38c30902c`.

This batch candidate was not shipped. On a preappend key conflict, it
repeated work by encoding the leaves before falling back to the serial
copy. Session four still owns batch admission and the mounted copy
comparison. Reclaim remains a separate change.

**Serial clone source layout, verified on `master`.** The default package
from `35b69f59ef529a5dd39784ced50ea682a6835280` passed two mounted sparse
copy runs on a raw mirror with Linux `7.0.0-44-generic`. Destination
`fsync` followed by owner termination preserved the inode, bytes and hole
boundaries on fresh import, and clean export and reopen preserved them
again. Both loss-free traces saw one manifest decode during admission,
none during the clone, and two strict source leaf reads. A separate
matched comparison of the same patch found fewer Rust allocation requests
and non-inlined glibc copy calls and bytes. Neither trace is a throughput
comparison or a VM or physical power cut. Shipped witness SHA-256:
`ff24b93b9283937bff33d0c2443eedaad853e508a45e17d7941b199af58d9c34`.

**Batch exact mirrored reclaim.** `727f633af` commits both handoff copies
before retiring payloads and receipts, and verifies both retirements before
clearing either handoff. Its barriers do not certify unrelated Store
transactions. On Linux `7.0.0-44-generic`, a five-round copy-chain workload
using the upstream file sizes and seeded operation generator on two fresh
1 GiB loop members took **31.86 and 30.95 s** on the control and **21.64 and
21.04 s** with batching. The integrated build took 21.76 s. The runs checked
36 exact source files and their surviving copy-chain tails after an owner
kill. The smaller isolated rename and create/delete workloads showed no
material change. This comparison did not run through the pinned xfstests
harness or count `syncfs`; the 1.25× gate is still open.

A separate integrated-build test killed the owner after the first member's
retirement barrier and before the second member's first retirement write.
Read-only import verified the surviving files; writable import reconciled
both members, exported, and reopened with a new file intact. The Pool
regression also exercises replayable prefixes of each phase with an
unrelated Store transaction open. The [Rocq model](../proofs/local-root/MirroredRawDeletion.v)
checks the handoff ordering given persisted prefixes; it does not prove
Rust refinement or physical power-loss behavior.

Integrated log SHA-256:
`38f321865977cbbe0ad30d30578b2992e4f77582bea2b13f5767f8f4d4d68f28`.

**Installed mirror checks at `tidefs/tidefs@629bd3b6`.** The default Nix
package passed the mounted late-barrier rename refusal and cold readback.
On Linux `7.0.0-44-generic`, it also passed the named ublk volume-map cut,
shrink and snapshot restore. In both sync orders on a shared FUSE/ublk
mirror, nested VM cuts preserved acknowledged file and volume data. A cut
after the next root payload reached one member did not admit the unfinished
edit; a fresh guest synced a different edit and another boot verified it.
These are VM cuts, not physical power-loss tests.

| Workload through drain | TideFS, seconds | Reference, seconds | Median ratio |
| --- | --- | --- | ---: |
| `generic/001` on Linux `7.4.0-070400rc6-generic` | 86.842 / 319.062 / 136.880 | ext4 RAID1: 8.306 / 7.692 / 40.724 | 16.48× |
| 5,198-path selftests slice on Linux `7.0.0-44-generic` | 81.760 / 61.647 / 43.075 | OpenZFS mirror: 1.641 / 3.965 / 1.708 | 36.09× |

All six xfstests row checks and independent copy witnesses passed. A
separate trace confirmed one completed kernel `syncfs` request and one
file `fsync`; cold recovery verified both files after owner loss. In all
six archive runs, two checks after reopen verified names, metadata and
25,128,021 file bytes. Run-to-run spread was large in both comparisons.
The row missed 1.25×; the slice does not qualify OpenZFS parity, p95
latency, or full-tree extraction. Neither comparison isolates the effect
of the reclaim commit from other changes or host variation.

Log SHA-256: rename `902a1fa653e6c295bb5b5ff03e78b76c0edaee8231da422b55700954ef4caba3`,
local cuts `f80dbea506f2fac2095014f5c2b0e302e68b2936204b11277c72bc965dd70f3c`,
row `e2d319e6979a601fa6a96dee2ad7c90be2ac80103081b9858f294e0ed216d3e9`,
archive `d4e5df0edcd488befef00dddc491d0cf124daff0dd7ebec2748f7fa6170fced2`.

**The installed two-member archive slice still misses OpenZFS.** On Linux
`7.0.0-44-generic`, the default package from `tidefs/tidefs@6ad64bc1`
ran on two freshly allocated 1 GiB loop members per arm. Three alternating
pairs used the same 5,198-path selftests slice, no atime updates, and explicit
`fsync` on each file and directory. OpenZFS used a mirror with `sync=standard`
and compression off (userspace 2.2.2, kernel module 2.4.1). Twice after
clean reopen, every run verified names, metadata and 25,128,021 file bytes.

| Extract plus explicit sync | Seconds in run order | Median seconds | Median MiB/s |
| --- | ---: | ---: | ---: |
| TideFS FUSE | 43.864 / 91.395 / 64.159 | 64.159 | 0.374 |
| OpenZFS mirror | 2.211 / 1.759 / 2.996 | 2.211 | 10.839 |

TideFS took **29.02×** as long by the medians. Most of the time was
already spent in extraction: the TideFS median was 59.905 s there and
4.254 s in explicit sync. Timing spread does not isolate a speedup over
the older run. This diagnostic is not p95, full-archive or physical
power-loss evidence. The slice does not justify retrying the full unpack.
Session eight owns buffered-close placement work; session four will
recheck the installed two-member slice with that work integrated.

CLI SHA-256: `b7fb43a2924005b6731073796f4a2182bc23b53a819efb98cb69679b847c5a00`.
Comparison log SHA-256: `24341f1dc41363ff147f792b38fe6c91362552e43045f496f892a78317041bc0`.

**The same installed package still misses the ext4 copy-chain limit.**
On Linux `7.4.0-070400rc6-generic`, `tidefs/tidefs@6ad64bc1` and
ext4 RAID1 each ran the pinned `generic/001` on fresh, fully allocated
2 × 1 GiB loop members. All three alternating pairs passed the row, the
independent copy witness, filesystem drain and clean close.

| Row plus filesystem drain | Seconds in run order | Median seconds |
| --- | ---: | ---: |
| TideFS FUSE writeback | 181.178 / 95.644 / 79.238 | 95.644 |
| ext4 RAID1 | 11.626 / 7.278 / 7.022 | 7.278 |

TideFS took **13.14×** as long by the medians, above the **1.25×** limit.
The final drain took 0.154–0.179 s on TideFS. In a separate probe, the same
package completed both a kernel-forwarded FUSE `syncfs` and a file `fsync`.
Fresh read-only import verified both files after the owner was killed.
This was an owner stop, not a physical power cut.

A separate loss-free trace joined all 200 successful rename requests and
1,807 successful copy requests. The renames totaled 28.88 s, of which
13.26 s was in root publication and 9.75 s in foreground reclaim. Copy
requests totaled 36.36 s. Of 35.39 s in content cloning, 2,362 receipt
writes took 20.72 s, while source leaf reads took 1.80 s and leaf encoding
took 0.027 s. These are elapsed request and phase totals, not CPU time;
they do not establish a causal speedup across revisions. Copy publication
remains with session four; shared reclaim remains with session three.

**Taken — session four, copy destination key formatting:** remove temporary
heap strings from the filesystem content-key builders so that the mirror
vacancy probe does not add allocations when it returns to the serial path.
Keep the exact manifest and leaf key bytes, including dataset scoping.
This changes neither Pool admission nor record and selector ordering.

Paired log SHA-256: `340cb97d188aa173d295ad2853c02b5dcce9580f87158a973cf7f40f66c63115`.
Barrier probe SHA-256: `386860f5386ec4a34ebb8031aeb2da06ee672723d37077f99d19473f9a940d4c`.
Trace summary SHA-256: `4c2c221dce1486462e0fab02cbba2df799830c88583ca3f9e791dda67802ca12`.

**Avoid republishing unchanged mirrored tables.** `a06e1f0e8` retains
quota and feature-root tables only when the current receipt verifies both
indexed mirror copies and the bytes match. Changed tables still take the
existing publication path. `cf6a02eb9` checks unchanged receipt generations,
changed quota publication, and cold read-only recovery. In two alternating
pairs of the same five-round loop diagnostic, unchanged-table reuse took
19.70 and 19.09 seconds versus 21.42 and 21.60 seconds on the control. An
integrated build took 18.79 seconds, then recovered from a kill between the
two retirement barriers and completed a synced update. These were owner
kills, not power cuts. This was not the pinned timed row, and neither the
1.25x gate nor sustained near-full reuse is established by this change.
Integrated log SHA-256:
`31bef9c9e2c0be740cd5ce31d421d8d12e540e273530f0e49c22937dce797a42`.

Use a trusted, uncompressed Linux source tar (record its SHA-256), Python 3.11+
with the [source-tree checker](../scripts/tidefs-source-tree-check.py), and a
fresh empty test mount for each backend. Keep the archive and oracle outside
both test filesystems. Record the exact shipped binary, kernel, member layout,
and cache-conditioning procedure. Never extract into an operator data mount.

```sh
check=scripts/tidefs-source-tree-check.py
python3 "$check" manifest "$archive" "$oracle"   # once, outside measured phases
python3 "$check" extract "$archive" "$mountpoint"  # exits 124 after 10 minutes
python3 "$check" sync "$oracle" "$mountpoint"     # files, then deepest directories, then root
# For owner-loss recovery, use sync-cut INSTEAD of sync; follow the
# owner-cut recipe linked below, then reopen writable before verification.
python3 "$check" verify "$oracle" "$mountpoint"   # two exact passes
# After orderly export and fresh mount, check once more.
python3 "$check" verify "$oracle" "$mountpoint" --passes 1
```

The [owner-cut recipe](../validation/source-tree-slice/README.md#check-recovery-after-losing-the-tidefs-mount-owner)
uses the PID of a foreground TideFS owner on a disposable regular member.

Stop if extraction times out: record the failed budget and discard the
partial scratch tree. Do not spend time syncing or verifying it. For the
next iteration, use a fixed real-archive slice on both filesystems; record
its hash and entry count and keep its modes and links. Move back to the full
archive only when the shorter runs justify it.

A 5,198-entry slice of Linux 7.0 `tools/testing/selftests` reproduced the
write-side gap. Installed FUSE candidate `c97f130f` and OpenZFS both matched
all names, modes, link targets, and 25,128,021 file bytes twice after clean
export and reopen. Both used two thick 1 GiB loop members on Linux
`7.0.0-44-generic`, with atime off and the same explicit file and directory
syncs. Extract plus sync took 391.77 s on TideFS and 2.22 s on OpenZFS.
Archive SHA-256: `a27d3e81042d451d4f4a0544ce661bec0aa36a73f0869b11f88d02b1ea7c8f4b`.
Use the [fixed slice preparation script](../validation/source-tree-slice/README.md)
to recreate the archive and oracle from the trusted upstream tar.
This was one diagnostic pair with builds running, not a matched acceptance
run, release-package result, or power cut. Repeat on the integrated package
with an idle guest before retrying the full archive.

The same slice on the installed default package from `5b35d902` and an
OpenZFS mirror matched all 5,198 paths and 25,128,021 file bytes twice after
clean reopen. Both used two thick 1 GiB loop members and the same explicit
file and directory fsyncs, with atime off and no build running. OpenZFS used
`sync=standard` and compression off; TideFS used its default data policy.

| Phase | TideFS | OpenZFS |
| --- | ---: | ---: |
| Extract and sync | 38.25 s | 1.26 s |
| First clean export | 3.71 s | 0.13 s |
| Import and mount | 8.20 s | 0.19 s |
| First name, metadata, and byte check | 6.09 s | 2.96 s |
| Repeat check | 6.10 s | 1.70 s |
| Final clean export | 3.51 s | 0.14 s |

Extraction alone took 32.44 s versus 0.94 s. This single diagnostic pair
is not an acceptance series or a controlled before-and-after comparison
against the earlier run with builds.

The same quiet pair on the default package from `0c780270`, including
bounded small-file writeback, again matched every path and byte. Extract
and sync took 40.21 s versus 1.35 s on OpenZFS; import and mount took
7.34 s versus 0.21 s. First exact verification took 6.02 s versus 3.19 s,
and the repeat took 5.81 s versus 1.80 s. Faster draining of already-accepted
writes has not translated into archive parity. Keep the full archive on
hold and measure newer changes on the same slice before declaring a gain.

Compare extraction plus explicit syncs, then report first and warm readback
and reopen separately. Bracket a candidate with reference runs when feasible.
Keep cache conditioning and the pre-cut workload the same. A normal OpenZFS
export/import is not equivalent to a TideFS owner kill, and neither exercises
loss of the guest or device power. The checker neither creates mounts nor
injects the fault. The shell example alone does not qualify crash recovery.

On TideFS `e1034757`, the full Linux 7.0 tree again survived an immediate
owner kill after the final directory fsync. Both fresh writable mount passes
matched 99,132 paths, types, sizes and link targets, and all 1,568,394,719 file
bytes. That checker did not compare mode bits; the repository checker above
does. TideFS took 3,692.751 s to extract and explicitly sync, against
32.169 s for the preceding OpenZFS run (same Linux 6.8.0-147 guest, single
sparse 12 GiB file members, same archive and sync sequence). TideFS reopened
in 399.886 s. Its two byte passes took 1,569.261 s and 1,288.389 s and clean
export took 549.594 s; these later phases overlapped low-priority builds.
Samples during readback showed idle reclaim walking protected roots while
holding the live owner lock needed by FUSE. This is a separate bottleneck
from write publication, and no part of this run establishes performance
parity or device-power-loss recovery.

On TideFS `5e29761`, an owner kill immediately after the final directory fsync
recovered all 99,132 paths and all 1,568,394,719 file bytes of Linux 7.0 on two
passes, plus a third pass after clean export/reopen. The mount took 294 s after
owner loss; extraction plus fsyncs took 3,844 s. Neither performance parity
nor power-loss recovery is established.

Removing the page-cache index rebuild from clean eviction (`76e2803a`)
reduced extraction of a 4,250-path TideFS source tree from 36–37 s to
20–23 s on the same Linux guest and fresh single-member FUSE pools. Both
candidate runs verified paths, metadata and file bytes after export and
read-only reopen. This is a smaller workload, not a Linux-tree or OpenZFS
comparison. Readback and recovery time still need separate measurements.

Keeping the ineligible prefix of the clean-page eviction search removed
repeated scans in the cache saturation test, but did not give a repeatable
mounted extraction gain. In the 16,384-file archive pair, extract plus
explicit syncs took 97.74 s on the base and 112.17 s on the candidate. With
the order reversed, it took 80.27 s on the candidate and 107.69 s on the
base. Owner CPU went in opposite directions too. All four runs verified
17,314 paths, 88,510,127 file bytes, and five symlink targets on both passes
after the immediate owner kill, and again after clean export and reopen.
Keep the existing cache path; this candidate did not ship. Do not retry the
full archive on the strength of the faster run.

On the same Linux `7.0.0-44-generic` QA guest, an OpenZFS mirror of two
4 GiB loop members extracted the pinned Linux 7.0 archive in 72.24 s.
Explicit file and directory fsync took another 6.39 s. Three readbacks
across two orderly imports verified every path and file hash. This is one
reference run, not a paired comparison or a power-cut check.

A Linux FUSE listing trial used a 17,314-path source subtree plus a separate
12,000-entry directory with long names. A directory cursor cache preserved
entries after rename, rewind, and reopen, but its matched median listing time
was 16.7 ms versus 16.3 ms without it. It was not shipped. The full source-tree
performance gate remains open.

### Share the last free space across mounted datasets

**Taken — session two, preallocated file under sibling file pressure:**
exercise a synced unwritten file while another file grows through ordinary
FUSE. Keep the promised range writable and recover both acknowledged files
on reopen. This is separate from unconditional fill, reclaim and statfs work.

On `4fb60c51`, the mounted regression `sibling_file_cannot_spend_a_synced_reservation`
reopened a synced 16 MiB reservation on a 96 MiB member, synced 86 MiB to
another file, then got `ENOSPC` on the first write into the reserved range.
Protecting only the unspent logical bytes was insufficient: on a candidate,
the sibling stopped at 72 MiB, but only 2 MiB of the reservation could be
written and synced. One 1 MiB conversion consumed 1,125,252 bytes of Pool
append credit; its content, transaction manifest, extent maps, reclaim queue
and publication receipts all used the same member. The fix must account for
publication costs as well as payload before acknowledging competing growth.

With a fixed sibling, a separate 4 KiB direct write and `fsync` for each
page still exhausted a 16 MiB reservation early on a 96 MiB member. On
`df4c7953`, a 48 MiB sibling left 11,239,424 bytes writable; a 64 MiB
sibling left 3,522,560. Retaining just the verified current filesystem
counter pair at checkpoint changed those results to 7,806,976 and
4,063,232 bytes. The checkpoint change was not shipped. All four runs
recovered the synced prefix, zero tail and sibling after a mount-owner kill.

The mounted reservation test also runs with a separately mounted child as
its competing writer. Both cases check the selected reservation, the synced
prefix, the zero tail and the competing file on read-only reopen after a
mount-owner kill, before requiring the full original grant to be writable.
On a 96 MiB member, an ordinary writer on `d3ee8c8f` could sync 86 MiB to
another inode and leave none of a synced 4, 8 or 16 MiB grant writable.
Buffered write admission now protects grants outside the extent being
converted. The Pool charges competing growth for a framed object and its
placement receipts per filesystem accounting block, rather than counting
the grant's logical bytes as its entire cost. The selected ledger and
`space.reserved` remain in logical bytes.

With incompressible 1 MiB writes and a sync after each write, the other
inode synced 82, 78 and 69 MiB respectively; the grant holder synced and
recovered all 4, 8 and 16 MiB. A separately mounted child also stopped at
69 MiB with a 16 MiB parent grant, and the parent recovered all 16 MiB.
Each run reopened read-only after killing the mount owner and checked both
files and the remaining reservation. The unchanged 16 MiB mounted tests
also require full conversion with buffered writes.

This is not full funding for arbitrary sync intervals. On copies of the
same 96 MiB image with a 64 MiB competitor already durable, syncing every
4 KiB still stopped after 4,145,152 bytes, just as on `d3ee8c8f`. Reopen
verified the written prefix, zero tail and all 12,632,064 unspent bytes.
The allocator must still fund repeated metadata publication and preserve
usable space for the remaining grant. Power loss is a separate gate.

On two copies of the same exhausted Pool, 13,254,656 granted bytes remained.
Truncating the competitor from 64 MiB to zero let the reserved file sync
all 3,236 remaining 4 KiB pages. Leaving a 32 MiB competitor let it sync
2,986 pages; 1,024,000 bytes remained reserved but unwritable. After killing
the mount owner both copies reopened with the exact synced prefix, zero tail
and surviving competitor bytes. Without truncation, the first 4 KiB retry
requested 133,722 bytes for buffered content and its manifest, against
121,414 placeable bytes. This was an admission refusal before publication,
not a failure to recover the reservation.

The competing file need not grow after the grant. On `4979c489`, each of
three fresh 96 MiB members already held a synced, incompressible 64 MiB
file when `fallocate` granted another file 16 MiB. All three used the same
page contents. With 4 KiB direct writes, syncing every 1 MiB converted the
entire grant; syncing every 4 KiB returned `ENOSPC` on the next write after
3,784,704 bytes. The 1 MiB write and sync control also completed. After
mount-owner `SIGKILL`, each reopened read-only with the acknowledged bytes,
zero tail and competing file intact. The failed run still reported exactly
12,992,512 reserved bytes. The shared allocator must fund repeated durable
conversions even when no other writer spends space after the grant.

In the same 96 MiB workload, a private cleaner staged whole retained records
in multiple free runs while keeping a single append window and the existing
recovery reserve. On a fresh Pool it synced 7,348,224 bytes, then refused
with 9,428,992 bytes still reserved. The prefix, zero tail, competitor and
balance survived a mount-owner kill. It is not a preallocation fix.

Two copies of the exhausted public Pool distinguish write admission from
cleaning. A clean file sync, directory sync and five seconds of idle time
left the public build unable to write a page. On the candidate, the same
handoff opened a 13,807,616-byte window after copying 513 records; a further
3,678,208 bytes of the grant synced and survived the owner kill. Without
the handoff, the candidate also refused the first page. Test an immediate
reserved write and a fresh full conversion: an application must not need
an extra sync, a sleep or a competing file deletion to use its grant.

On `4e2af157`, a 96 MiB member with an empty sibling file converted all
16 MiB in individually synced 4 KiB writes. When the sibling already held
64 MiB before the grant, the same writer synced 3,817,472 bytes; the other
12,959,744 remained reserved but unwritable. Both read-only reopens after
killing the mount owner verified the exact prefix, zero tail and sibling.
The mounted `synced_pages_can_spend_a_grant_after_a_sibling_is_already_durable`
regression checks recovery before asserting that all granted pages fit.

On `72f8123a`, changing only how often the 64 MiB sibling was synced
changed the failure point. Syncing after each MiB left 12,591,104 bytes
of the grant unwritable; a single final sync left 11,689,984. Both runs
exported and reopened before granting space, and both recovered the exact
sibling, written prefix, zero tail and remaining reservation after owner loss.
In each stopped image the sibling occupied 512 current chunk frames. Holding
only those frames fixed, even if everything else could move, the largest
contiguous gap was 5,411,518 or 5,372,480 bytes respectively. Aggregate free
space does not establish that the allocator can keep its promise.

A replay from the same synced 16 MiB grant on `6ad64bc1` stopped after
4,145,152 bytes. The earlier `a6731bff` release stopped at exactly the
same page. On private builds of that earlier release, disabling all
checkpoint copies cut the synced prefix to 462,848 bytes; allowing copies
but holding the 512 sibling data frames fixed raised it to 7,774,208.
Each run verified both files and the outstanding grant after killing the
mount owner and reopening read-only. Fixing the sibling alone was not
enough: 59 of the converting file's 60 selected chunks had moved after
their last rewrite. Test placement of the converted data as well as space
for the next durable publication. Neither fixed-layout policy shipped.

Placing the converted chunks in a separate area did not finish the same
replay. A private build synced 6,459,392 bytes with the completed chunks
in fixed slots. Putting each chunk's verified placement receipt beside it
reduced that to 6,279,168 bytes. After the owner kill, all 47 completed
chunks and their matching receipts occupied the intended slots, none of
the 512 sibling chunks had moved, and 10,498,048 bytes remained reserved.
Neither layout shipped. Space for the next publication is still required.

**Available space with outstanding file grants.** Pool and filesystem
`space.available` and filesystem statistics exclude bytes already promised
to files, including grants in another dataset. A dirty release cannot make
its previous grant available to another dataset before publication. These
figures bound new allocation; they do not prove an existing grant can be
fully converted. The mounted regression checks the root, child and Pool
with the grant on either mount, after release and on read-only reopen.

**Dataset usage listing.** Flushing one filesystem's usage record keeps
previously listed siblings and does not append another manifest when its
membership is unchanged. The root and child both remained discoverable
after independent flushes, a mount-owner kill, and read-only reopen. This
fix does not reconstruct records omitted by older writers until those
datasets flush again. The listing is not the selected reservation ledger
and the change does not guarantee writes into a preallocated file.

**Snapshot rollback of a preallocated file.** The mounted owner restores
extent maps through the snapshot's authenticated Pool manifest. The same
map supplies live allocation and the reservation selected with the new root.
On Linux FUSE, rollback after truncation restored a 1 MiB file with 4 KiB
of data and 1,044,480 unwritten bytes. A write to the last page spent 4 KiB;
after killing the owner, a read-only reopen verified all file bytes, allocated
blocks and the remaining 1,040,384-byte reservation. On a 128 MiB member,
a separate 76 MiB child grant caused rollback of a 76 MiB root grant to
refuse. Both datasets reopened with their prior grants. This does not close
the small-write capacity failure with an already durable sibling file.

**Verified — rollback preserves the mounted child filesystem.** On a 128 MiB
member, restoring a 76 MiB root grant while a mounted child held another
76 MiB correctly returned `ENOSPC`. The child kept its mount ID, its grant,
and its readable file through both an open descriptor and a fresh lookup.
After releasing the child grant, rollback restored the root grant and the
snapshot's name, removed the post-snapshot name, and kept the child mounted.
On `7402f4b6`, refusal had detached the child despite preserving its data.
Mounted rollback now expires cached names rather than unhashing them. If
the kernel cannot expire an observed name safely, rollback refuses before
replacing the dataset. This fix does not address the separate small-write
capacity shortfall above. The refusal now reports the available bytes from the
Pool admission check, after subtracting the child grant. Previously the
filesystem replaced that figure with a fresh query that included the grant.

**Competing file reservations.** `fallocate` checks the other filesystems'
selected reservations, unpublished growth on attached siblings, and pending
Pool payload claims before adding unwritten bytes. On a 96 MiB member, a
second 56 MiB request returned `ENOSPC` immediately, left the file unchanged,
and did not prevent its next `fsync`. Releasing the first reservation allowed
the second; its `KEEP_SIZE` allocation survived a read-only reopen. The mounted
regression covers one filesystem and a separately mounted child dataset.
This check does not fund later data or metadata writes into the reserved range.
In a separate, unshipped experiment, charging a framed object per 4 KiB allowed
all 16 MiB to be synced at 1 MiB intervals, but under the same sibling pressure
only three 4 KiB writes could be synced. The acknowledged prefix, untouched
zeros, and sibling contents survived owner loss.

**Recovery of selected file reservations.** Mounted recovery restores the
filesystem's unwritten byte count from the selected Pool root before replay
can publish another root. On a single 96 MiB member, a process exit after
root selection but before the accounting flush used to lose a 16 MiB grant
or revive a 16 MiB release, even after an unrelated rename was synced. With
the grant, the named ublk volume synced 73 MiB and the FUSE file then synced
all 16 MiB. With the release, the volume synced 88 MiB and the file remained
sparse. Both reopened with the expected contents after another owner kill.
This covers process loss, not media loss or general file-versus-file pricing.

**Named volume pressure after file preallocation.** The selected Pool root now
carries each filesystem's unwritten byte count. Growing a named volume's
pending write claim leaves those bytes available. On a 96 MiB singleton,
TideFS accepted and synced a 16 MiB file reservation, then exported and
reopened the Pool. Previously the volume synced 88 MiB and the file hit
`ENOSPC` at offset 3 MiB. With the fix, the volume synced 73 MiB and the
file synced all 16 MiB. After killing the FUSE owner, a fresh owner read
both datasets byte-for-byte and read zeros at the refused volume write.
A separate `KEEP_SIZE` run retained the zero-length file and its backing
after reopen, let the volume accept another 332 KiB in 4 KiB writes, then
recovered all file and volume data after owner loss. Both runs used a
file-backed member; neither simulated physical power loss.
The protected byte count is a lower bound: pricing fragmented conversions,
replica/erasure overhead, and writes from competing files remains open.

A refused file range reservation no longer rolls back earlier writes in the
same group. On the default Linux FUSE install from `765b6282`, keep-size
preallocation and both zero-range modes returned `ENOSPC` on a 256 MiB Pool
and lost the live contents of another open file. Ordinary allocation was
the passing control. With the shared admission fix, all four refusals left
the buffered bytes and rename intact. File and directory sync followed by
owner `SIGKILL` and a read-only reopen recovered both, the guard, and the
unchanged target. This checks refusal before allocation, not a guarantee of
future backing for successful preallocation or recovery from device loss.

On release build `21360834`, a sparse mounted file and a named 8 MiB ublk
volume survived whole-guest loss on four present `3+1` members in either
sync order. A second cut after the root-header shard reached disk but before
`fsync` returned recovered the previous bytes. Cutting instead after the
first member selected the successor recovered exactly the new edit. With a
required prepare damaged, read-only import refused without changing any of
the four members. After restoring the prepare, both carriers accepted new
writes, exported and reopened with exact contents, including the holes.
The [mixed-carrier test](../validation/power-cut/README.md#cut-at-the-receipt-decision)
also passed the shard cut on `2+1` and the existing payload cut on a mirror.
These are KVM guest cuts, not physical power loss or missing-member recovery.

A healthy two-member Pool now accepts a new file write after a guest stops
inside `fsync`. On `286a4461`, a sparse file reused a data version left
by the interrupted write. The volume synced, but file sync returned `EIO`:
the same immutable chunk key already had a receipt for different bytes.
In `796f8ba9`, the ordinary file writer chooses a higher version on this
specific conflict. It never replaces the earlier chunk or treats an I/O or
integrity error as permission to retry.

The corrected build synced new file and volume data on copies of the disks
that reproduced the failure. In fresh tests the host stopped the VM after
acknowledgement, then again inside the next file or volume sync. Each new
kernel recovered the last acknowledged sparse file and the whole 8 MiB
volume. Both accepted a different edit, synced and exported; another boot
verified every byte. The [mirror test](../validation/power-cut/README.md#ordinary-mirrored-pool-guest-loss-after-both-carriers-sync)
exercises FUSE and ublk. The model at `06e4485d` checks version selection,
not the Rust implementation or drive durability. These runs do not cover
deduplicated writes, degraded members, or physical power failure.

On `f936c100`, an ordinary Pool on two 128 MiB virtio members recovered
both a sparse file and a named volume after an abrupt guest stop. Both file
and volume sync orders passed. The host killed QEMU after the directory
sync returned, with both data descriptors still open. A new kernel read
every byte of the file and 8 MiB volume, wrote a new page to each, synced
and exported. A third boot verified both new pages and all untouched bytes.
See the [mirrored guest-loss test](../validation/power-cut/README.md#ordinary-mirrored-pool-guest-loss-after-both-carriers-sync).
This covers a healthy mirror after acknowledgement, not an interrupted sync,
loss of one member, or a physical power cut.

`f45da156` reserves each named volume's uncommitted writes against the same
Pool append space. Before this change, two volumes could each accept 56 MiB
on one 96 MiB member, and the second `fsync` would fail. In the mounted
regression (`66278ec3`), the first volume still accepts 56 MiB. The second
now gets `ENOSPC` on the excess write without changing the refused range.
Both volumes sync in either order. After killing the owner, a fresh mount
and two new ublk attachments read both prefixes, the zero guards and a
separately synced regular file. Both runs exported cleanly. The same check
on two replicated members of 64 and 96 MiB admitted 40 and 20 MiB in both
sync orders. Neither check simulates a hardware power cut or member loss.

`bfe1a370` also deducts pending volume writes from mounted available space.
On the single member, 40 MiB of direct writes lowered `statvfs` from 23,664
to 13,291 available 4 KiB blocks before sync; after sync it reported 13,333.
Dropping an uncommitted writer releases only its own reservation. Write
admission is not a durability acknowledgement.

`cabf3c3d` makes pending regular-file payload visible to named volumes on the
same imported Pool. A sparse extension reserves the old partial chunk if
its stored length will change, the new chunk, and the manifest growth at
the Pool's stripe width. Rewriting the same dirty chunk does not charge it
twice. Each file releases only its own claim when it stages the content;
a successful write is not a durability acknowledgement.

On four 48 MiB members with `erasure=3+1`, twelve files each had an old
4 KiB prefix and a new 4 KiB write at offset 256 KiB. The named volume
accepted 123 MiB plus another 956 KiB in individual 4 KiB writes. Both
the refused 1 MiB request and the first refused 4 KiB block left their
ranges unchanged. All twelve files and the volume synced in either order. After killing the owner, a fresh FUSE
mount and ublk attachment recovered every accepted byte, each hole, and the
zero guards. Both runs exported cleanly. The in-tree regression is
`sparse_files_and_volume_recover_at_the_erasure_pool_limit`.

Previously the files-first order left the volume's flush 115,176 bytes
short of its original reservation even though the graph it needed fit.
The ordinary volume publisher can now count each shared map parent once
on that refusal. It still checks both roots, its own reservation, sibling
claims, and Pool admission before appending. `PoolPayloadAdmission.v`
(`ccefef55`) proves the conditional bound, not physical placement or
media durability. The EC cleanup in `d92ab157` and the fresh-device queue
limits in `879d92de` address different parts of this same failure.

On a single 96 MiB member, recovery also passed with two mounted
filesystems competing with a named volume, and with a file overwrite that
had to retain its old suffix. These results cover owner-process loss, not
power cuts, degraded erasure members, every filesystem metadata operation,
or sustained space reuse. General filesystem publication space and release
performance remain separate work.

### Shared Pool read cost

On Linux `7.0.0-44-generic`, the installed block-enabled package from
`d1df8f246` ran a read-only attached FUSE filesystem and ordinary named
ublk volume on one singleton Pool. OpenZFS kernel `2.4.1` ran a filesystem
and zvol on a second same-size loop member backed by the same guest
filesystem, with checksums on, compression and dedup off, 128 KiB records,
and a 16 KiB volblocksize. Each reader verified an 8 MiB working set before
each six-second test, then checked every aligned `O_DIRECT` read. Trials
alternated in TideFS/ZFS, ZFS/TideFS, and TideFS/ZFS order. Run medians:

| Reader | Load | TideFS throughput | OpenZFS throughput | TideFS p95 | OpenZFS p95 |
| --- | --- | ---: | ---: | ---: | ---: |
| 128 KiB filesystem | Alone | 16.52 MiB/s | 280.43 MiB/s | 29.40 ms | 0.495 ms |
| 128 KiB filesystem | Both | 22.04 MiB/s | 419.51 MiB/s | 10.70 ms | 0.526 ms |
| 4 KiB block | Alone | 197 IOPS | 594 IOPS | 18.89 ms | 3.55 ms |
| 4 KiB block | Both | 250 IOPS | 1,130 IOPS | 5.94 ms | 2.55 ms |

TideFS reported zero retained userspace file payload and no guest member
block reads in the timed windows. ZFS issued member reads in the file and
mixed windows but not in the block-only windows. These are warm software
path results, not matched media-cache behavior, cold-media throughput, or
parity. CPU steal ranged from 27% to 40%; faster dual-reader medians do not
show that co-location speeds up either reader.

In two separate probes on the same installed build, holding one member
`pread64` for a 128 KiB direct FUSE request made a 4 KiB direct ublk read
on the same Pool wait for release. With a 512 KiB FUSE request, the block
read completed while the file pread was still held. Both paths returned
exact bytes and exported cleanly. The 128 KiB path holds the Pool owner
during the read; the eligible 512 KiB attached-file path releases it after
planning. This shows a specific cross-carrier wait, not general latency
isolation. Changing the FUSE lease threshold belongs to the mounted
independent-read slice above.

An ordinary named ublk read can repeat the entire immutable map walk when
it crosses a 1 MiB leaf boundary. A candidate at `5a36d713f` reused a checked
node only within one read and keyed it by level, object key and digest. On
Linux `7.0.0-44-generic`, matched block-enabled builds at `eeccc6421` served
one real 128 KiB ublk request per probe. Member preads went from 60 to 36
across two populated leaves and from 54 to 30 across a data-to-hole boundary.
Both probes avoided 7,071 requested bytes; an in-leaf read stayed at 33
preads. Both builds refused damage to the shared root map and to a later
leaf's data outside the requested sector and returned exact bytes on the
same attachment after restoration.

Do not ship that candidate. Three alternating pairs of 512 direct 128 KiB
cross-boundary reads reached 12.67, 20.40 and 5.97 MiB/s on the control and
12.99, 17.49 and 9.18 MiB/s on the candidate. Their run p95 values were
39.9, 16.0 and 83.8 ms versus 55.1, 30.1 and 55.7 ms. Median owner CPU time
fell from 1.99 to 1.70 seconds, but median p95 rose from 39.9 to 55.1 ms.
The guest showed 29–37% steal across the timed workloads, and the unchanged
in-leaf control varied substantially. These runs show duplicate member
work, not a reliable latency improvement or OpenZFS qualification.

Ordinary FUSE mounts of one live Pool share a 32 MiB retained read-payload
ceiling, with 16 MiB per dataset. `tidefsctl pool status` reports the total
and nonempty dataset charges. This only bounds the existing whole-file
copies; it does not allocate block residency, change receipt checks, or
count the kernel page cache or other Pools on the node.

On Linux `7.0.0-44-generic`, a root mount and two attached filesystems ran on
one file-backed member using the block-enabled CLI built from `e13ded480`
with the accounting patch. Holding 256 exact 64 KiB reads open in each of
two datasets filled the 32 MiB budget. Sixteen exact reads in the third
dataset bypassed admission while three root files were reread repeatedly;
the two existing charges stayed at 16 MiB each. Another file in the second
dataset displaced only its own entry. Closing the second dataset's read
descriptors released its charge. The third dataset then retained a new
64 KiB read; its subsequent exact direct read did not add a charge. An
export and reimport started with zero retained bytes and verified data in
all three mounts. This checks residency isolation and read correctness, not
tail-latency isolation: the rereads may have hit the Linux page cache. It
does not qualify mounted performance or a node-wide or cluster-wide limit.

The [adaptive serving payback design](design/foreground-storage-redesign.md#measure-payback-before-changing-the-serving-path)
uses matched, completed demand and a positive margin before proposing
optional retention, a read grant, or a tier move. It keeps tail latency,
resource limits, and authority separate from predicted savings. No cache,
delegation, or planner behavior changed.

The [paired FUSE retention check](../validation/mounted-ram-admission/README.md#compare-retention-under-a-synced-writer)
reduced member preads from 356 to 28 in a separate trace. Untraced read p95
improved in all four pairs, but combined offered-request wait improved in
only two. Each writer recovered its exact final synced bytes after owner
kill. This measures whole-policy admission versus bypass, not a pure
payload-cache effect, media reads, or OpenZFS/Ceph parity. No runtime change.

The [paced FUSE follow-up](../validation/mounted-ram-admission/README.md#repeat-at-lower-offered-load)
completed all writes within their slots in three 1,200 ms pairs. Retention
improved read service p95 in none of the pairs and combined wait in only
one. Guest CPU steal remained 20–24%. Do not extend admission
from these results. No runtime policy changed.

**Taken — Pool cache delivery:** measure backend I/O and latency for repeated
4 KiB reads through an ordinary named ublk volume, including two readers
that share a Pool, against a matched OpenZFS zvol. Separate immutable map
loads, data amplification, and owner-lock wait before changing the read
path. Preserve snapshot and clone reads, exact digest checks, and corruption
refusal. This does not claim FUSE close, Pool write publication, reclaim,
canonical cluster attachment, or voter transport work.

**Taken — Pool cache delivery, local read timing reference:** repeat the
byte-checked warm zvol workload before comparing TideFS. Require stable
reference throughput and p95 within the performance noise allowance. Do
not use an unstable run to qualify new cache policy. No runtime change.

An eligible 4 KiB standalone named ublk read now releases the shared Pool
owner after selecting and pinning the authenticated allocation. On Linux
7.0.0-44, a sibling direct read returned exact bytes while the primary
member read was still held. The control waited for release. Both volumes
reopened with exact data. The existing two-pin limit, guarded dirty read,
and single map selection for holes were checked separately. Mounted and
clustered paths are unchanged. This is a progress check on a raw loop
member, not a latency or throughput comparison.

The split-allocation candidate retained one extra verified allocation of
at most 64 KiB within a single leaf read. For one exact 64 KiB Linux ublk
request spanning an overwrite, the same old allocation was read once
instead of twice. Member reads fell from 27 to 24 and requested bytes from
144,910 to 78,657. Both builds refused damage in the old allocation under
the overwritten range, read the exact mixed bytes after restoration on the
same device, and returned the original bytes from the snapshot clone.
Three alternating pairs of 384 reads had median p95 of 7.04 ms on the
baseline and 8.55 ms on the candidate, with 23–31% guest CPU steal. Keep
`experiment/split-immutable-read` (`3c10a7bf6`) unmerged. This establishes
fewer requested bytes in one layout, not lower tail latency or OpenZFS
parity. There is no cross-request reuse or receipt format change.

The local replayable ublk candidate reused the decoded primary descriptor
only when a freshly read backup was byte-identical in the same slot and
the same read. It retained both reads and the existing catalog, map, and
payload checks. On Linux, both builds returned exact 4 KiB direct reads,
refused a damaged backup descriptor with EIO, and read exact bytes after
restoration and reopen. Three alternating 768-read batches per build gave
median p95 of 5.87 ms before and 4.00 ms with reuse; guest CPU steal ranged
from 26% to 37%, and baseline p95 varied from 4.00 to 26.40 ms. Keep
`experiment/local-redo-read` (`a6629076b`) unmerged. This is a corruption
refusal check and a timing diagnostic, not a measured improvement against
OpenZFS or evidence of lower member I/O.

The canonical local read-span candidate combined consecutive data frames
only after checking the live map and still authenticated every frame. For
one Linux direct 128 KiB read covering 64 KiB of data and 64 KiB of holes,
member calls fell from 25 to 11 and requested bytes stayed at 102,400.
A direct 4 KiB read went from 10 calls to nine at the same 40,960 bytes.
Both builds rejected damage to a later data frame with EIO and reopened
exact after restoration. The candidate kept pack and recovery routes
unchanged. Three alternating pairs of 384 direct 128 KiB reads had median
p95 of 4.48 ms on the baseline and 7.39 ms on the candidate, with 15–33%
guest CPU steal. Keep `experiment/local-verified-read-spans` (`117d719b9`)
unmerged. The trace establishes fewer calls for this layout, not lower
latency or OpenZFS parity.

The [mixed host RAM check](../validation/mounted-ram-admission/README.md#verify-shared-admission-with-a-managed-block-reader)
passed both arrival orders with the installed package on Linux
7.0.0-44-generic. With one slot and FUSE first, its open file charged 64 KiB
and each direct ublk probe fetched over RXE, even after FUSE exported.
With ublk first, the retained block used no RXE payload traffic, two
refills fetched over RXE, and FUSE returned exact bytes with zero retained
payload. Each probe still received voter responses. Each run checked
cache drain before the committed sink return, exact FUSE reopen with
retention, and committed source return. This tests colocated clean read
caches, not latency, minority handling in the mixed run, or a cluster-wide
budget. The runtime budget and quorum policy are unchanged.

The three-reader control (`experiment/ordered-peer-ram-control`,
`76c59904a`) ran the same direct ublk election and return schedule without
an ordered allowance. Both the installed baseline and the candidate
completed with the second reader bypassed by its host RAM policy, matching
the capped run's cache routing. The capped candidate also completed a
repeat: the first reader drained and returned, the second still fetched
from its peer, and the third took the allowance, read exact bytes over RXE,
then read the same block without RXE payload. All three readers drained
and returned, as did their sources. A separate uncapped candidate run hit
EIO on the first reader after election; another capped attempt stopped
at the lone-voter probe before attachment. The results show successful
live reuse is possible, not why earlier runs failed or how often. The
cap remains unmerged; these runs did not measure comparative performance.

The ordered RAM port (`experiment/current-ordered-peer-ram`, `eb2e96e13`)
passed the delegation proof audit, replay tests, and a journal compatibility
test. Uncapped volume and filesystem domains kept their existing wire
identity; changing the fixed allowance refused journal reopen. In two live
direct ublk runs, the first reader retained the sole allowance through the
voter election and the second stayed uncached. After the first committed
its return, the third reader received the allowance but failed its
pre-device source lookup with a TLS EOF in both runs. It drained and
committed its idle grant return without serving a device. Separate tests
with zero and one slot also did not qualify: the zero-slot run returned EIO
during the cold sweep, and the one-slot run stopped at the lone-voter
probe before any reader attached. Leave the runtime unmerged; the port
does not validate successful live reuse or competitive performance.

The updated ordered-reader RAM prototype (`9fdb7d61c`) passed the delegation
proof audit, allowance replay and journal compatibility checks. With a free
host reservation, direct 4 KiB Linux ublk probes used RXE for all three reads
with zero cluster slots. With one slot, the warm probe used no RXE payload
and the two refills did. Each successful probe contacted the voters. Both
arms recovered the writes after restarting all voters and refused the final
direct read with EIO and an unchanged buffer in minority. These two smoke
runs used one sink at a time; they do not qualify contention, installed
packages, physical RNICs, or performance. The prototype remains unmerged.

The ordered reader RAM contention runner (`2ed8ff197`) passed twice on the
same prototype binary with fresh Linux ublk/RXE guests. Both readers had a
host reservation, but only the first retained data. Before and after the
elected voter was killed, its exact repeated 4 KiB read used no RXE payload;
the other reader fetched over RXE. Both kept their existing attachments and
contacted voters. After the first reader drained and committed its return,
a newcomer acquired the slot and hit on its repeated read. The bypassed
reader was still live and did not upgrade. All three readers and frame
sources returned their grants. This validates the fixed-slot handoff in
this fixture, not latency isolation, a package release, or parity. No
runtime changes landed.

The installed fixed-slot prototype completed 1,152 timed direct 4 KiB
reads across six paired batches (`ca1a2d35c` runner). The admitted reader
sent no RXE payload in either arm. During loaded batches the bypassed
reader's route moved 65–76 kB of RXE Ethernet frames per batch. Loaded p50
was 1–17% higher in every pair; loaded p95 varied from 27% lower to 96%
higher, with 24–31% host CPU steal. This shows residency isolation under
that load, not latency isolation. One installed run also passed election
and handoff. In the other, after timing and the first reader's return,
the newcomer received the slot but its pre-device source check failed
with TLS EOF. Its idle grant was returned. The prototype stays unmerged.

The canonical Linux reader returned its idle grant when the restarted
quorum had no paired source grant. Both the installed and Cargo builds
reserved host RAM, refused attachment without RXE payload, and drained
before the committed return. The same guest could take the host slot
afterward. A distinct writer verified the two old blocks, flushed one new
block, and verified all three. No runtime change; this does not reproduce
the TLS EOF or qualify the experimental cluster-wide cap.

The ordered peer RAM candidate (`experiment/ordered-peer-ram-cap`,
`f0a13fd3c`) assigns fixed 128 KiB allowances when the canonical reader
grant commits. A full budget leaves the read grant usable without
retention. Recall and a new term do not free an allowance; the reader
must drain before exact committed return. A budgeted reader also needs a
host reservation. The cap covers retained payload, not staging buffers.

In nested Linux ublk/RXE, the host had room in both cases. With zero
cluster slots, all three exact 4 KiB probes sent 32 forward and two
reverse RoCEv2 datagrams each. With one slot the warm probe sent no
payload; the two refill probes sent 32 forward and two reverse each.
Both cases contacted voters for every probe and refused in minority.
A separate replay test confirmed that after a term change an outstanding
charge left a second reader uncached, and that only exact committed return
let a later grant acquire it. The runtime remains on the candidate branch:
this is not competitive performance evidence or a live-resize mode.

The ordered RAM candidate also passed a live contention test with separate
managed ublk readers and source routes (`0ba904b26`, branch
`experiment/ordered-peer-ram-contention`). Both hosts had free local slots.
With one cluster slot, the first reader's warm 4 KiB probe sent no RXE
payload; the second reader fetched exact bytes over RXE. Both kept the
same Linux device and socket through an elected voter kernel cut and a
fresh majority. The first reader drained and committed its return. A new
reader received its allowance and hit on the repeated probe, while the
already attached second reader still fetched from its peer. The first
test attempt timed out at source startup before any reader was attached.
This is a live contention and election check, not a latency or availability
estimate. The candidate runtime is not merged.

The ordered peer RAM candidate did not pass sustained direct-read timing.
On the same Linux ublk attachment, three completed 32-probe hot batches
sent no RXE payload and had batch p50s of 15–28 ms and p95s of 39–114 ms.
Three completed eviction-miss batches had p50s of 399–501 ms and p95s of
936–1,428 ms. Both paths contacted voters; untimed conditioning reads
were excluded from latency. Neither run completed all three pairs: both
hit Linux EIO, once in a miss batch and once in a hot batch, with reader
guest steal ranging from 2.6% to 15.5% across the completed batches.

A separate diagnostic build reproduced EIO and located that instance in
the peer receive path (`ConnectionReset`); no resumable discard observer
was returned. That does not prove the provider had no outstanding work or
explain the other failures. The runner and error attribution are on
`experiment/ordered-peer-ram-timing` (`08d45525e`). Neither run qualifies
as a performance comparison; no Ceph run was made. Do not retry the read
or change the drain rules on this evidence.

The sustained direct-read failure also reproduced on an unmodified Linux
package built from `1349af992`, without the ordered RAM candidate. With a
two-frame cache, 32 exact warm direct reads sent no RXE payload (p50 92 ms,
p95 203 ms), then the first eviction-conditioning read returned EIO. With
retention disabled, the three-block cold sweep was exact, but the first
timed batch failed with EIO. The source also reported a TLS shutdown error
while establishing a read pair; that observation does not identify which
endpoint failed first. An earlier attempt ended at lone-voter writer refusal
before any reader attached. The diagnostic runner is at `67a1bc158` on
`experiment/sustained-read-baseline`. This excludes retention and the
ordered budget as prerequisites for the observed failure. It does not
qualify performance or establish a safe retry.

On the installed `35961e184` build, after the pre-receive connect refusal
change, the same nested Linux direct-read workload completed all 288 timed
4 KiB probes without EIO. Three 32-probe warm batches sent no RXE payload
and had p95s of 53–151 ms. Three 32-probe eviction-miss batches had p95s of
1,068–1,289 ms. In a separate zero-frame attachment, three miss batches
had p95s of 513–1,402 ms. Every batch received voter responses, and both
attachments refused the follow-up read in minority without sending RXE
payload. The runner is on `experiment/sustained-read-retest` (`ef0225348`).
This does not isolate the cause of the earlier EIO, estimate availability,
qualify the ordered RAM candidate, or establish competitive performance.

The alternating kernel block comparison (`experiment/paired-kernel-block`,
`7df635322`) did not qualify the ordered RAM candidate. The same 4 KiB QD1
consumer ran on Linux ublk and kernel RBD in the same nested fixture. In the
two complete TideFS runs, median batch p95 was 62 and 107 ms for repeated
reads and 552 and 861 ms for alternating reads. In the three initial RBD
timing sets, median batch p95 was 34–67 ms repeated and 30–102 ms
alternating. Median batch throughput, including conditioning time, was
12–16 measured reads/s for repeated TideFS reads versus 10–51 for RBD,
and 1.1–1.2 versus 30–37 for alternating reads. TideFS repeated reads sent
no RXE payload but still contacted voters; alternating reads fetched over
RXE. Both RBD patterns carried payload; alternating blocks did not
establish a Ceph cache miss.

One TideFS arm failed the writer's readback before timing. The three
initial RBD arms completed exact timed I/O but did not pass the full
runner: two hit a switch shutdown race, and one failed the final clean-PG
check. The shutdown fix passed a separate RBD run. With incomplete pairs,
variable latency, and different backing-disk sizes, these data do not
establish parity. Leave the cap unmerged. No runtime path changed.

The sustained direct ublk retest after detached and bounded witness I/O
used the `c724cb7df` runtime and the runner on
`experiment/current-peer-ram-timing` (`149573a7f`). With two frames, 192
timed 4 KiB QD1 reads returned exact bytes. Warm batches had p95s of
53–96 ms and no RXE payload; eviction misses had p95s of 492–535 ms.
A zero-retention run completed two 32-read batches and failed in the
third. The console summary did not retain the reason. A repeat with
console capture completed all 96 reads at 581–661 ms batch p95. Both
completed arms contacted voters for every batch and refused the final
minority read without sending RXE payload. The current carrier still has
a large miss penalty and a failure even without retention. This is not a
matched Ceph comparison or evidence that the ordered allowance can land.
No product or transport code changed.

The immediate canonical block fallback reuses the authenticated spans
selected under the same Pool owner instead of walking the map twice. A
detached read that declines after leaving the owner still selects afresh.
The runtime test counted one map walk for both an in-chunk gap and an
absent chunk; it also verified exact bytes when both raw pins were held.
Both Linux ublk/RXE builds refused two disconnected source reads and read
the exact cold block and hole on the original descriptor after restoration.
Fresh quorum, receipt verification, transport and cache policy did not
change. The read-count result does not establish a latency improvement.

The canonical voter Pool-read diagnostic (`7ce8b9a46`, runner `72104ca3a`)
completed three batches of 32 exact 4 KiB direct ublk reads, each with a
conditioning read. In every batch the holder used RAM for the payload,
received voter responses, and sent no RXE payload. The voter's selected
volume open plus block read had batch medians of 0.52–0.55 ms and p95 of
1.59–2.89 ms, including conditioning operations. Median direct-read
latencies were 51–92 ms, with p95 of 193–321 ms. These measurements do
not include the quorum barrier or time waiting to enter the Pool read;
they do not locate the remaining delay. A Pool-open cache would not
address most of the warm latency observed here.

The same reader passed the exact warm follow-up but returned EIO on the
first eviction refill, before the minority test. This is diagnostic
evidence, not a carrier or performance pass. The instrumentation and
the ordered RAM cap remain off master.

The warm witness diagnostic (`59b7e6777`) completed 96 exact 4 KiB direct
reads in three Linux ublk runs. Each run used host RAM without sending RXE
payload and returned both grants. Per-run medians were 36–40 ms for the
direct read, 30–38 ms for the witness request, 4.5–4.7 ms for the voter
barrier, and 0.16–0.26 ms for the selected Pool read. Direct-read p95
ranged from 66 to 164 ms. The witness request includes the barrier, so
these are not additive. The measurement does not distinguish connection
setup from scheduling and reply time. Keep the tracing off master. An
optimization to the voter Pool read alone would not close this gap.

The follow-up warm witness diagnostic (`ad32b6106`) split the sink
round across three batches of 32 exact 4 KiB direct ublk reads. Median
TCP plus TLS setup (including peer checks) was 9.6–10.3 ms per batch;
the authenticated request and reply after TLS took 19.8–25.0 ms. That
phase exceeded setup on 73 of 96 reads and includes the voter barrier
(4.6–5.3 ms median). No warm read fetched RXE payload, and both grants
returned after each run. Setup is measurable, but eliminating it alone
would leave the larger request phase. These nested-guest timings do not
separate queueing, scheduling, and network delay within that phase.
The tracing remains experimental; no transport or quorum behavior changed.

Combining the fixed witness header and body into one write did not
improve warm reads (`919ace591`). Three alternating pairs each completed
32 exact 4 KiB direct ublk reads per arm, without RXE payload and with
both grants returned. Median batch TCP packet count fell from 660 to
634, but the median of the batch read medians rose from 31.4 to 37.6 ms.
Every paired median was worse, and median batch p95 rose from 64.0 to
69.4 ms. This nested-guest comparison does not establish a regression on
other hardware, but it does not justify changing witness framing. Keep
the experiment off master; the fresh quorum check and wire contract
are unchanged.

Canonical block witnesses now select a pinned single-raw-member read
under applied state, read and verify the selected payload outside that
lock, and recheck the exact grant, root and certificate before replying.
Unsupported or unavailable detached plans keep the serialized path. The
fresh quorum check and witness wire contract are unchanged.

The candidate (`experiment/detached-canonical-witness`, `465f16d0d`)
and its parent (`3445c9f36`) both passed the same nested Linux ublk/RXE
scenario on RAM-backed guest images. Two readers on one node issued
overlapping exact direct reads; only the admitted reader retained payload.
The bypassed reader kept fetching from its source after the first grant
returned, a successor reused the host allowance, and a later writer
flushed and read back exact data after both readers and sources returned.
The single overlap took 397 ms on the parent and 499 ms on the candidate,
including harness and guest scheduling; this does not establish a speedup
or a regression. The proof audit passed. The focused runtime test
(`c1fc972b3`) observed two live pins, an exact fallback at the pin limit,
and exact old and new bytes across publication.

In the matched socket-quorum regression (`d15215c1d`), a test-only gate
held delivery of the exact selected member payload to its decoder. A
second authenticated client completed the same witness through the same
voter before release on the candidate and only after release on the
parent. Both returned exact references. The rebased candidate
(`a113f706d`) repeated that result, passed the proof audit and scoped
Linux checks, and passed the real ublk/RXE two-reader test through cache
slot reuse and later exact writer readback. This removes one source of
lock contention; it does not qualify saturated executor progress,
physical media, or representative latency against OpenZFS or Ceph.

Canonical witness member reads now run outside the voter's async workers,
with two per-voter I/O slots. A request reserves a slot before checking
fresh quorum. The blocking operation holds the slot through actual
completion, including its serialized fallback. Expiring the RPC does
not cancel the member read or release its slot. Voter shutdown drains
those slots; transport, election and grant checks are unchanged.

The socket experiment (`6af6858d8` on
`experiment/canonical-witness-executor`) gave each voter its own runtime,
separate from the clients. With both reads at the member gate, the exact
authenticated recall poll had to await release in both two-worker runs. It
completed before release in both four-worker runs. Both witnesses finished
with the same exact references and the term did not change. One earlier
trial did not reach both gates; a separate single-stall probe timed out.
Neither is counted in the comparison. This distinguishes worker saturation
from the already-fixed applied-state lock contention in the socket rig. It
does not qualify the installed CLI, justify increasing its worker count, or
establish a performance result.

With the bounded worker path (`ea0b27626`), the same two-worker socket
fixture returned the recall reply while both payload reads were still
held. In the deadline arm both RPCs expired without a witness and a
third could not enter member I/O until release; it then returned the exact
reference. The formal audit and focused Linux build and static check
passed. The full CLI passed the real ublk/RXE two-reader test through
host slot reuse and later exact writer readback. A separate warm read
sent no RXE payload and still refused the cached block in minority.
This does not qualify shared listener saturation, physical media, or
representative performance against OpenZFS or Ceph.

The separate-kernel RBD reference (`experiment/separate-kernel-rbd`,
`bbcb0a862`) completed 192 exact 4 KiB direct reads with Ceph 19.2.3 and
Linux 7.0.0-44-generic. Three monitor/BlueStore guests and the client each
had two vCPUs and 1,152 MiB RAM. Verified three-member monitor quorum,
three clean replicas, and exact read-only reopen after a flushed write,
using separate CephX credentials and secure Messenger v2. Repeated-block
batch p95 was 55–109 ms; alternating-block p95 was 61–90 ms. Both patterns
transferred payload over the private switch. This was one four-guest
reference run, not a measured Ceph cache miss, a matched paired comparison,
or proof of durability across physical hosts. No TideFS runtime changed.

The Ceph 19.2.3 block reference passed a carrier check on Linux 7.0. All
three monitors were in quorum, all PGs were active and clean, and three
BlueStore OSDs acted for the test object (`size=3`, `min_size=2`). With
CephX and secure Messenger v2, the kernel RBD consumer flushed three
known blocks, reopened read-only under a separate credential, and read
exact bytes in all 192 timed 4 KiB probes. The runnable reference is
`experiment/ceph-rbd-reference` (`40e728f21`). Its daemons and storage
were colocated in one VM with 29–39% CPU steal during the timed batches.
This qualifies the reference workload, not a TideFS comparison or
separate-host durability. The first attempt timed out mapping RBD; the
passing run bypassed the udev wait and verified the device in sysfs.

Managed canonical block readers now hold a separate grant pin for retained
RAM. After the device and provider drain, the reader drops its frames and
host reservation before releasing that pin and requesting committed return.
The ordered grant and voter format are unchanged. A failed drain still
leaves the grant outstanding. This establishes the return boundary for
managed reader RAM, not a configurable cluster budget or flash reclamation.

In nested Linux ublk/RXE, the recalled reader drained its cache before
committed return. The successor verified the original three blocks, wrote
the fourth, verified all four and returned its own grant. With a held Linux
opener, the reader reported a failed drain and no return; the queued writer
withdrew without attaching. Other attempts failed at initial writer setup
or successor readback after the reader's committed return. These checks do
not establish an availability rate or performance result.

A disposable direct-I/O frame cache for read-only canonical ublk passed
the Linux carrier fault checks but did not land. A warm, independently
verified data frame survived damage to the member copy. Damage to both
copies returned EIO, and damage to the authoritative catalog returned EIO
even with valid cached data. With the optional copy damaged or absent, the
healthy member still supplied exact data. Reattachment started cold.

Three alternating warm pairs on Linux 7.0.0-44 repeated the same direct
4 KiB read 2,500 times per run and compared every byte. Median throughput
fell from 687 to 170 IOPS; median p95 rose from 3.98 to 26.26 ms. The
prototype sent a direct read on a hit where the plain path could use the
member's kernel page cache. Both files used guest ext4; there was no
physical NVMe or slower independent backing, and this was not an OpenZFS
comparison. Keep the candidate and runner at `c43a9885f` for reference. A
future flash candidate needs a way to avoid displacing cheap warm reads
and a qualified comparison on distinct cache and origin media.

Managed Linux clustered block readers can share the
[host RAM policy](../validation/mounted-ram-admission/README.md) with local
FUSE. A slot holds either one FUSE Pool or up to 320 independently locked
128 KiB peer payload allowances. One exact Pool and volume identity can
take at most one peer allowance on that host. Denial skips retention, not
authoritative reads. Voter, holder, frame and publication checks are unchanged.

Configured host RAM admission now refuses a limit file or slot mounted
separately inside the policy directory. On Linux, the old FUSE owner
admitted a second reservation through a bind-mounted replacement while the
original slot was held. The fix kept the original reservation, bypassed
retention on the second mount, and served exact data. The same guard made
a clustered ublk reader bypass the substituted slot and fetch exact data
over RXE; it still refused reads in minority. This does not coordinate
separate policies across mount namespaces.

Configured host RAM admission also refuses the entire `cache-ram`
directory when it is mounted separately beneath `/run/tidefs`. On Linux
FUSE, the old build reserved a slot in the replacement policy while the
original owner still held its slot. The fixed build bypassed retention,
read exact data, left the original slot locked, and reserved that original
slot after its owner exported and the policy was restored. The check is
shared with managed clustered readers, but this run did not exercise that
carrier or coordinate separate policies across mount namespaces.

An installed clustered reader also refused a separately mounted whole
`cache-ram` policy while a live local FUSE owner held the original slot.
On six nested Linux 7.0 KVM guests, the reader reported bypass, returned
exact bytes through direct ublk, and fetched every tested block over RXE.
After both non-source voters stopped, a direct read on the same live
ublk device returned `EIO` without peer payload. The FUSE owner stayed
reserved with exact data;
the replacement slot stayed free, and the original slot became reusable
after policy restoration and FUSE export. The reader was stopped in
minority without claiming a committed grant return. This was software RXE
on one outer QA host, not timing evidence or a cluster-wide cache limit.
Installed source `3c103fdd4`; carrier runner `9dc026c0f`.

Two Linux ublk readers for the same Pool and dataset shared one host
policy. Only the first retained data; the second fetched exact bytes
over RXE on every probe. After the first drained and returned its grant,
a separately enrolled reader took the allowance after a voter change.
The bypassed reader kept fetching, and the successor's warm read needed
no RXE payload. This checks a node-local limit, not a cluster-wide limit.

On Linux 7.0.0-44 with managed ublk and nested RXE, the exact last-block
probe with a free slot sent no payload datagrams; the first-block and
refill probes sent 32 forward and two reverse each. With the slot held
exclusively, all three exact probes sent 32 forward and two reverse each.
Both runs contacted the voters for every probe and refused without payload
after losing the two non-source voters. Two earlier free-slot attempts
reserved RAM but failed at attachment or cold readback. The Linux lock
test filled all 320 subdivisions, refused a duplicate dataset and refused
a whole-slot claim until the last subdivision was released. The two-FUSE
export, owner-death and reopen checks also passed. This is correctness and
traffic evidence, not a latency or availability estimate, physical RNIC
qualification, or cluster-wide capacity authority.

Ordinary Linux FUSE can reserve one 40 MiB clean-cache envelope per Pool
from an administrator's shared [host policy](../validation/mounted-ram-admission/README.md).
The host slot is held until the last reference to the Pool governor is
gone; dataset and category limits still apply. Exhaustion or an invalid
policy skips retention without changing authoritative reads. Owners denied
a slot retry on remount rather than resizing a live cache.

Two simultaneous independent FUSE owners sharing one slot read exact data:
one retained both kinds of cache entries, while the other retained neither.
The second owner acquired the slot after clean export and remount. Killing
it with payload still resident released the same slot; both members reopened
with exact committed bytes. Absent, zero, malformed and incomplete policies
produced the documented owner-local or bypass behavior. This is a fixed
reservation for participating local FUSE Pools, not a node RSS limit, block
or clustered admission, or a performance result.

Ordinary mounted FUSE now gives its inode ARC a separate reservation in the
same Pool governor as retained file payloads. `pool status --json` reports
`mounted_inode_cache`: at most 8 MiB of resident record weight per owner and
4 MiB per dataset. The 32 MiB/16 MiB payload limit is unchanged. The ARC's
weight excludes bookkeeping, kernel pages, and the authoritative namespace.

In a three-mount Linux test, the primary and one child each retained nearly
4 MiB of inode weights after checking 72 exact 60 KiB extended attributes.
The other child checked 14 more while the primary reread its metadata; it
got exact results without displacing either existing charge. Payload and
xattr bytes survived export and reopen, without carrying forward resident
charges. A separate three-mount run reproduced full payload admission,
bypass at pressure, release on close, and exact reopen. Focused tests also
checked child detach and a directory lookup with retention denied. These
are accounting and correctness results, not latency isolation or OpenZFS
parity. Block, node-wide and cluster-wide residency remain open.

Ordinary mounted FUSE now gives a clean whole-file copy a second chance
when it serves a nonempty, generation-checked read. A new copy starts
unreferenced; a hit sets one bit without moving the queue. Eviction clears
that bit and skips the entry once. Entry, byte, dataset and host limits
are unchanged.

In the Linux mounted check, all 256 entries were occupied before the extra
read. The control evicted the shorter reused file; the candidate's retained
byte total showed that it evicted an untouched file instead. Reads were
exact, including the overwritten bytes on the original descriptor and
after a clean reopen. The Rocq model checks charge preservation and that
eviction still progresses when every entry was referenced. This verifies
replacement and invalidation, not a latency or OpenZFS parity result.

Ordinary mounted FUSE skips the whole-file cache probe and the fill-only
inode lookup when the mount has no payload allowance. The authoritative
read and access-time handling are unchanged. The two-mount Linux check
verified exact reads with no retention on the denied mount, normal
retention on the admitted mount, and slot release on export and owner
death. Missing, malformed and zero-slot policies also served exact bytes
without retention. The model checks that a zero allowance leaves the
authoritative result unchanged. This removes cache work on bypass; it
does not quantify a latency improvement.

Strict replicated Pool reads no longer hash the returned payload a second
time after verifying each replica against the receipt. The length check,
all replica reads, and both receipt observations remain. On a two-member
Linux FUSE mirror, a direct 4 KiB read refused corruption outside the
requested range on either replica and returned exact bytes on the same
descriptor after restoration. Read-only reopen verified the full file.
The mixed FUSE/ublk guest-cut test recovered exact bytes and exported cleanly
in both sync orders. This removes one payload hash; no throughput or
latency improvement was measured.

The reverse mixed-read probe held the member payload `pread64` for a 4 KiB
named-volume request. Already-open 128 and 512 KiB direct FUSE readers had
to wait on the installed control. A candidate released the Pool owner
after selecting one allocation on a read-only singleton. It reused the
same raw member lease as FUSE and required the current receipt to match
the selected map digest and allocation length. Both FUSE readers finished
while the ublk read was still held. Altering the payload outside the
requested sector or changing its receipt after selection refused the block;
restoring the byte recovered exact reads on the same ublk attachment.
Rocq checked the held-address and full-observation invariants, and 53 Pool
Runtime tests passed.

Do not ship that candidate. In three alternating six-second pairs on
`b4338f96d`, the 4 KiB block reader alone reached 237, 299 and 476 IOPS on
the control versus 133, 286 and 414 on the candidate. Median p95 improved
from 8.51 to 5.19 ms, but mixed FUSE p95 rose from 8.96 to 15.63 ms, mixed
block p95 rose from 8.28 to 10.21 ms, and median mixed file throughput fell
from 30.06 to 21.29 MiB/s. All timed reads were exact; guest steal was 28–36%.
The controlled pause proves progress for that one dependency, not a
representative performance gain. No cache payload persisted across reads.

The installed block-enabled package at `59238192` served a 64 MiB volume
and a clone of its snapshot on Linux `7.0.0-44-generic`. The source's seeded
32 MiB matched exactly after closing and reopening the ublk export. OpenZFS
used a 64 MiB zvol and its clone on a separate, equivalent single virtual
member in the same guest (16 KiB volblocksize, checksum on, compression and
dedup off). fio 3.36 issued seeded, direct, queue-depth-one 4 KiB random reads
over the same initialized range. After a warmup, three alternating pairs
gave the following results (p95 for the slower reader in each dual run):

| Workload | TideFS IOPS by run | OpenZFS IOPS by run | Median-run p95, TideFS / OpenZFS |
| --- | --- | --- | --- |
| One reader, 512 reads | 80.1, 72.5, 68.1 | 792.6, 440.2, 2,015.7 | 29.5 / 2.0 ms |
| Base and clone, 256 reads each | 97.7, 87.0, 90.3 | 4,392.2, 3,232.9, 2,857.4 | 61.1 / 2.9 ms |

Neither guest member recorded a block read during the timed runs. The warm
gap is large despite variable reference timings; this is not a cold-media
result or a parity pass. A separate `strace` attach to the live owner caused
an I/O error and unclean ublk shutdown before capturing any member reads.
Do not use it to attribute the warm gap. Repeat on the current ordinary
Pool format and separate map, payload and owner-lock costs without stopping
the userspace block queues.

A separate kernel syscall trace on `59238192` observed 288 member reads
requesting 8,463,392 bytes for eight exact 4 KiB reads. All eight 1 MiB
record tails came from the same offset. These are userspace read requests,
not physical media traffic. The ublk server drained, flushed and stopped.
An ordinary raw-reader candidate removed one full-record copy, but noisy
results on `5ee455c0` did not establish a win. The installed base and clone
both refused direct reads after damage outside the requested sector and
returned exact bytes after restoration. Interleaved two-reader medians were
74.7 vs. 85.9 aggregate IOPS, with 21–34% guest CPU steal and substantial
within-build variation. The candidate is not on master. On the unmodified
build, separate CPU sampling attributed 67% of sampled userspace CPU to
the BLAKE3 bulk hash routine; that includes several different digest checks.

Ordinary Pool reads now share the unkeyed payload digest between placement
verification and the independent immutable volume reference check. The raw
fallback still hashes the bytes, and the erasure and domain-separated
member checks are unchanged. This does not change write publication or add
a cache tier.

Against the same `fcaa1c9a` control build and member, three alternating
warm 4 KiB runs with the volume and clone measured 74.0 vs. 91.9 aggregate
IOPS, 92.8 vs. 77.1 ms for the slower reader's p95, and 13.2 vs. 10.2 ms
of owner CPU per read (control vs. candidate medians). Guest CPU steal was
23–34%, and one of three candidate runs had lower throughput. The candidate
still measured 56.8 vs. 502.5 IOPS with one reader, and 64.5 vs. 2,696.3
with the volume and clone, against paired OpenZFS runs. This is not parity.
Both named ublk attachments refused reads with a corrupt raw payload
outside the requested sector and returned exact bytes after restoration.
The focused runtime regression also refused a placement-valid object whose
digest disagreed with the independent immutable reference. The rebased
installed build reread the full 32 MiB pattern from both attachments after
reopen, repeated the corruption check, and exported cleanly. Reads still
walk the radix map and load and verify the whole chunk.

An installed ordinary named ublk experiment at `ab66b7381` compared the
then-current 1 MiB allocation unit with a QA-only 64 KiB format. Each build
used its own 64 MiB volume and clone, seeded with the same 8 MiB and tested
in three alternating pairs. Median warm random 4 KiB throughput was 71.3
vs. 164.5 IOPS for one reader and 94.5 vs. 723.2 aggregate IOPS for the
volume and clone. The slower reader's p95 was 81.3 vs. 5.1 ms in the shared
run. For six 4 KiB overwrites with an fsync after each, member writes were
6,557,696 vs. 684,032 bytes at the median. Both builds reopened with the
expected original, overwritten and hole bytes, refused damage in an
addressed record, then read the exact bytes after restoration.

A separate kernel trace of eight exact 4 KiB reads counted 288 member
preads on both builds, requesting 8,450,912 vs. 648,992 bytes. The smaller
unit did not remove the radix or receipt walk; one map record grew as it
indexed more children. Timed reads issued no guest member block I/O. The
comparison was noisy, does not measure cold media or OpenZFS parity, and
the experimental format did not land.

New writes to ordinary unbound volumes cap each immutable payload at
64 KiB without changing the sparse map format. Reservations include each
payload's receipts. Existing allocations stay readable; the replicated
apply path keeps its original layout and keys.

Three alternating installed runs on `08d8f1241` with and without the
change used separate loop-backed Pools and the same 8 MiB seed. Warm 4 KiB
random read medians were 66.7 → 246.6 IOPS (41.2 → 17.7 ms p95) with one
reader and 85.7 → 230.4 aggregate IOPS (105.4 → 43.8 ms p95 for the slower
reader) with the volume and clone. Eight traced 4 KiB reads still issued
240 member preads, requesting 8,470,040 → 614,360 bytes. The first random
pass after attach issued 14 → 164 member I/Os at the median, reading
6,930,432 → 7,102,464 bytes; less work above the device is not less media
traffic. Eight sequential 1 MiB writes, each followed by fsync, wrote
8,712,192 → 8,810,496 member bytes and used 0.47 → 0.61 s of owner CPU at
the median. Elapsed write timings varied. Both binaries recovered the
synced regions and original clone bytes after reopen, refused a corrupt
addressed record in both attachments, and read exact bytes after restore.
The comparison does not establish parity, sustained write cost, or cache
admission. It did not change packed/native geometry.

### M3: reject pending host operations when the server dies

The Linux fixture now holds a live descriptor while each canonical owner
is stopped and killed. The kernel reported an outstanding request before
`SIGKILL`. FUSE `fsync` returned `ECONNABORTED`; the direct ublk write
returned `EIO`. Fresh attachments recovered the acknowledged file and
volume bytes and confirmed that the failed write's block remained a hole.
The run used the installed `5670024d0` CLI with Linux `7.0.0-44-generic`;
serial SHA-256: `a55bbbb2c45eb334993ddc594851e44245e91168179b79e96dfd433371f0455f`.
Run `validation/power-cut/run.py` with `--owner-loss`. This checks pending
host operations, not guest resets, a lost reply after commit, or the pinned
release package.

### M2: recovery rerun on the installed guest-carrier package

Four VM-cut rows passed using installed `598684abd0773b4a650c16e15181009df7646042`,
its archived recovery fixture, and pinned Linux 7.0.0. The explicit test
acknowledged a mounted file replacement and a volume flush before the
first cut. During recovery the harness tore the primary descriptors and
killed the VM again. A fresh boot recovered the exact name and volume
bytes; deliberate corruption then caused `EIO` instead of returning data.

Ordinary FUSE recovered the exact predecessor after a dependency-prefix
cut. Named ublk recovered through the original device path and verified
the exact successor after another write, flush and reopen. A cut before
acknowledgment of an ordinary FUSE receipt recovered the predecessor;
damaging the receipt after acknowledgment made a fresh import refuse
rather than silently roll back. This rerun does not retest software/circuit
correspondence or qualify electrical power loss.

| Artifact (`m2-recovery-packaged.KoO7J2`) | SHA-256 |
| --- | --- |
| Installed `tidefsctl` | `2e2da143f8042a4f769956e56ecdba926670cffbdaf5ee33c89fc6c47e172c33` |
| Four-row recovery log | `d34dfed3a826a3447f1582568da07f03cf2e19b14b30eca7c379cd4b2be775fa` |
| Gate input list | `3787a2bf8cf2140035dd1598140e0d4f3b05eb7b03a48653c9121e51aa776bec` |
| Recovery media manifest | `32715b497bad7acaf8340bdd8d3dad2a251191b15c461f4777cc2bdc52654d59` |

### M2: recovery and frame correspondence on the installed mirror-rebuild candidate

The installed CLI from `4c37c22ac8168f8228eafe6b91cc181d6275d349` passed
four runs on pinned Linux 7.0.0 guests. The double cut preserved both the
acknowledged FUSE rename and ublk flush after a second cut during recovery,
and a corrupted frame returned `EIO`. The normal filesystem reopened the
exact predecessor after a cut before its selecting receipt. Normal ublk
recovered after a cut at the durable dependency prefix, advanced through
the same named device path, and verified the exact successor on a fresh
boot. The receipt test recovered the predecessor after an unacknowledged
cut and refused a damaged receipt after acknowledgement, rather than
rolling back to an older root.

On the exact packaged source, Coq 8.20.1 checked the rotation model and
producer theorems; pinned Verus checked the production rotation guard and
rejected both negative controls. The Kôika/Rust replay checked the file
producer and receipt code against the model, including live file-backed
receipt histories. RTL simulation passed 186 frame cases and 24 complete
clocked hashes. The `m2.H03rSP` artifacts retain the scripts, media, console
logs, vectors and tool hashes. This is VM-cut and correspondence evidence,
not physical power loss or on-board FPGA acceptance.

| Artifact | SHA-256 |
| --- | --- |
| Recovery input list | `5658c6f96b92e116455ca46277936db68945b8092ed461ac0aa2004d5ada76d9` |
| Recovery run log | `9b58528721b3a9dd669a10a227e8d994384c010f2ff76e219bc437a96b3e0724` |
| Recovery media and console hash list | `07e3b2c058dde07fe3f7b2a05321e4e89baa47c84bd19c7ff3e52439a6b3bc65` |
| Verifier input list | `58fe5d1a2062ec471dc7a0b4cc2efed365f841c7cfec0c57136a4893b574fb37` |
| Verifier run log | `9f46f8475419557d84420b78f1238fd7e8576862fa58a7721e9b18d635b8069c` |

### M2: rerun the recovery prerequisite after receipt reclamation

The exact `4a4910e657c549d993dcca8c2c1c51eb1539ae28` default Nix package
installed offline into a fresh profile. With the pinned Linux 7.0.0 kernel
and built-in ublk, the four-boot cut recovered the acknowledged mounted
rename and block flush after killing the VM twice. The second cut persisted
an 88-byte descriptor tear during recovery. Reachable corruption returned
`EIO` on the live descriptor and was refused on a fresh mount. The named
ublk preselection case separately recovered the exact previous FUSE/ublk
prefix, synced a successor and exported and reopened it.

On the two-member 12 MiB raw mirror, 128 synced volume overwrites and 16
synced filesystem overwrites preceded the pressure check. The first
refused snapshot (`fs-snap-71`) returned `ENOSPC` with no sector writes on
either member. The previously accepted ublk write synced on the original
descriptor. The next boot after clean export verified both carriers, the
retained file and the exact snapshot catalog boundary. The harness raised
only the pressure timeout from 220s to 420s; the acceptance checks are
unchanged. Rocq checked six closed claims about selected/held receipt
births and preserving both members and held credit on snapshot refusal.
These checks do not qualify physical power loss or the six-carrier release.

| Artifact | SHA-256 |
| --- | --- |
| Installed `tidefsctl` | `b7ecc72aca2937cf33433a8697ee3d730468fa9cc5b2e687e716a17a8a4bff22` |
| Gate input list | `881049ebe5c280398c757c6ff2a71dde4b9edba6b0208a0dd429b3fd645e8896` |
| Double-cut and corrupt-read log | `adfb8ac8a5f723f7a6a6692b2394ad8353c35edd410f493f93892fbffce55943` |
| Named ublk cut log | `db1d132f35f1571071bb0e926a5e4b1d4403fea7ca254b1269aa6f7a062591cf` |
| Mirror pressure log | `503fc8fe915e93282a55c8b5b783bbeba34f40d0f6f58c16a45b58ee16c06449` |
| Rocq log | `8f30b9b1a2dba2264198ca3338a80b05ca66e83e7ae0e7b86c112cfeefaadbfa` |

### M3–M4: handoff on the installed receipt-reclamation candidate

The same `4a4910e65` install passed both native VFS root-copy cuts, writable
native takeover, and exact cold FUSE handback, including the hard-linked
inode. Native block covered flat and indexed ublk handoff, cold ublk
recovery after native flush and VM kill on both layouts, and refusal of
retained indexed corruption before selection. With an outstanding request,
owner loss returned `ECONNABORTED` on FUSE and `EIO` on ublk. Reopen recovered
the acknowledged bytes and the failed ublk write left a hole.

Both guest resets held a second operation in flight after a durable first
operation. The replacement vhost-user-blk queue wrote and flushed a new
marker before ublk handback. The replacement virtiofs guest opened the
root read-only, and a pinned FUSE reopen verified the exact bytes after
worker drain. This covers the stated local histories, not guest or native
carriers backed by a quorum.

| Artifact | SHA-256 |
| --- | --- |
| Carrier input list | `b6bdf56ad7e469956e5c3a42fdc332870f462a7353c2815d07b47adfcf773696` |
| Native VFS: backup copy cut | `eabf04923c95d739da9a530cb618a364c3e69e5b7432bee6672ca2d597a077d1` |
| Native VFS: primary copy cut | `d316673c95bdb43ee7476ee0b0410c1d2cb225855684c44ea6efd0d9b14bf9cd` |
| Native block | `f9aff0ba94efb4bff27830663ec42267a1a1cc8e72247bb5453eea5b8ce3f81d` |
| Host owner loss | `0c0fa329d9761695e1bd426628dea54449fd1ec744787496100a2304940f7e40` |
| Guest block reset | `9fe03d1814a16d6a6bb3bd6fdd56e083a48215b0f94923607100431c4a7948fe` |
| Guest virtiofs reset | `f75b667857e8aa911a00d25355ba10b548e3ffb40fc7587a6e3478787dc6b54a` |

**Taken — release integration (b851), M2 proof inputs on `598684abd`.**
Compare the rotation, frame and receipt verification inputs, including the
replay crates' workspace dependencies, with the verified `4c37c22ac` build.
Rerun the affected check if the inputs differ. This is separate from changes
to the frame provider or from on-board acceptance.

### M2: mirror replacement after VM loss on the installed guest-carrier package

The installed `598684abd0773b4a650c16e15181009df7646042` CLI passed both
`validation/power-cut/run.py --mirror-rebuild` phases with its archived
fixtures, QEMU 8.2.2 and the pinned Linux 7.0.0 kernel. The fixture killed
the entire rebuild VM while the command was pending, once before the
replacement's first write and once after its sixteenth successful sync.
The retained interrupted images confirmed that the first replacement was
still blank and the second had changed.

Each cold boot reported the same pending replacement GUID and verified the
mounted live bytes. A different target was refused without changing any
member image. Resuming the original target kept its GUID and verified all
49 rebuild receipts before completing. A writable reopen scrubbed the pool
and added a synced file. A fresh read-only FUSE mount reported the completed
replacement and checked the live file, the retained snapshot and the new
file byte for byte. It rejected writes and left both members unchanged.
These are same-host VM cuts on file-backed members, not physical power-loss
or near-full rebuild performance evidence.

| Artifact | SHA-256 |
| --- | --- |
| Run log | `cbeac509e64fc532d28cca7a2c2f6bb6e4c6e98e876ca8f85945f635ead0e5a2` |
| CLI, kernel and fixture input hashes | `d4c2f33bb5b4b4f08570bc1ad271fd463c021bdf981a5523c0b1d37627e2c086` |
| Interrupted and final member image hashes | `49454136a2d8b9f6e785a16a0d2bb9e750141c796d25f2a1f4ee7ae1d979de65` |
| Guest consoles and per-phase member hash lists | `f6b00143484b4d7d0e005b654edc2a6f8b9342855f434137431e13fd723359b0` |

### M3: host-carrier handoff on the installed guest-carrier package

The archived `598684abd0773b4a650c16e15181009df7646042` source resolved to
both previously built native module derivations and outputs. An offline
Nix build resolved those outputs without recompiling. Both derivations
use the pinned Linux 7.0.0 kernel that booted the fixtures. The tests used
these modules and the same installed CLI as the preceding M2 recovery run.

The native VFS fixture held the source and destination inodes open during
an occupied rename. A cut before the backup descriptor preserved the
predecessor; a cut before the primary recovered the successor from the
backup. Each cut staged exactly five frames. Read-only FUSE verified the
selected digest, complete namespace, bytes, inode identities and link
counts without changing the member. The acknowledged rename control also
passed. This covers the bounded native namespace, not directory-tree rename.

Native block read the exact bytes and holes from flat and indexed ublk
volumes, refused a stale digest and an active writer, and rejected indexed
corruption. After acknowledged native writes and flush, fresh ublk boots
recovered both layouts after VM cuts. Pending host operations returned
`ECONNABORTED` on FUSE and `EIO` on ublk after owner loss; reopen recovered
the prior durable bytes and the failed block write left a hole.

| Artifact (`host-handoff-packaged.SqAkhP`) | SHA-256 |
| --- | --- |
| Installed `tidefsctl` | `2e2da143f8042a4f769956e56ecdba926670cffbdaf5ee33c89fc6c47e172c33` |
| Native output derivations | `39316b4ecf1dee77e6fe607138562fbe817a21d78e951e313348cc7403e1b33f` |
| Kernel and native module manifest | `05826d6ab61121006d9c9358da079def5ea04055582451791ce704b979671913` |
| Gate log | `d8e14c91f3de643b7915c55df68d7a61a6cd90be118a463c289e99b7915b9388` |
| Gate input list | `36e7f7a103a6c187bf3705736df4bba5f4ab793b9347e2ed8b8f55175844d7ae` |
| Media and console manifest | `10720fe2589b75bf74cab73edd679d5bbfe12848b044b5e18838422a521fe794` |

### M5: clustered FUSE minority and cold recovery on the ARM64 virtiofs package

The installed `tidefsctl` from `598684abd0773b4a650c16e15181009df7646042`
passed the separate-VM minority test and the warm lost-reply control. The
voters ran Linux 7.0.0 with separate raw virtio members. After Linux
acknowledged one overwrite and file sync, the harness killed two voters.
The retained writable file descriptor returned `EIO` for read, overwrite,
and file sync. The retained directory descriptor also returned `EIO` for
sync. The failed read left the caller's buffer unchanged.

The harness killed the last voter and cold-booted all three on their
original disks without restarting the FUSE client. The old descriptor
and a fresh open read the exact bytes with the same inode identity. The
holder returned its grant, and a replacement verified the bytes and
returned its grant. Each original raw member and its reopened journal
verified exactly one committed edit, the acknowledged overwrite at
index 3. In the control, the second durable reply was withheld on an
already-used TLS edit stream. The retained descriptor recovered through
the surviving quorum, and cold verification found exactly two edits on
each voter. These tests use distinct guest kernels on one physical host;
they do not qualify physical failure domains or power cuts.

| Artifact (`clustered-fuse-minority.nUu5z9`) | SHA-256 |
| --- | --- |
| Installed `tidefsctl` | `2e2da143f8042a4f769956e56ecdba926670cffbdaf5ee33c89fc6c47e172c33` |
| Two-row gate log | `1c13b846f0172ae8a839425df09f51abfab70d9c9063670d78fb610c4bb4e67a` |
| Gate input list | `2665a3224dae88949d478fd7d5989204a92cc3600d6597edb39290db2e3a487d` |
| Raw media and console manifest | `e48d566939eb9d040c4382117a466bff336d2313e5ec6e0e413fbe739e51d593` |

### M5: clustered FUSE on the installed mirror-rebuild candidate

The installed package from `4c37c22ac8168f8228eafe6b91cc181d6275d349` passed
both clustered FUSE rows on three separate Linux 7.0.0 voter VMs with
raw members and a separate FUSE client VM. The first run held the second
durable reply on a warm TLS edit stream and killed the leader before the
reply reached FUSE. The retained descriptor recovered the exact overwrite;
after restarting the voters, each original member verified exactly two
committed edits. The replacement writer verified the bytes and returned
its grant.

The second run reused six previously staged slots on a small raw member.
The fixture killed voter 2 before its backup root write, then killed it
again during cold replay after only the backup contained the new root.
The final reopen changed only the exact root sector, recovered both root
copies and verified all eight committed edits on all three voters. The
FUSE client and the replacement writer read the exact final bytes.

Logs, images and inputs are retained in `m5-filesystem.4ptgZj` under
the installed candidate's guest artifacts. These tests share a physical
host. They do not qualify physical failures, clustered native carriers,
clustered virtiofs or release performance.

| Artifact | SHA-256 |
| --- | --- |
| Installed input list | `e3d950379008a441725ba5f0eaf6441bbd529a2d09abd56170765918596c49f9` |
| Both FUSE run logs | `606d4d45fd005d91114f4e949875fc5d2a243a5fc9bdbea884e0663bf5580144` |
| Raw media and console hash list | `3139e232c268c222a613a2cac5f1e956eafc909f21f701ec519671a8144503a4` |

### M5: voter-loss replay on the installed receipt-reclamation candidate

The same `4a4910e65` package passed the raw clustered FUSE cut. The
fixture withheld the second durable reply on the already-used TLS edit
stream and killed the leader VM. The retained FUSE descriptor recovered
exact bytes through the surviving pair and after all voters rebooted.
All three reopened members verified exactly two committed edits, and a
replacement writer verified the bytes and returned its grant.

The guest block case withheld the elected voter's full 245-byte reply and
killed its VM. A survivor supplied the receipt; the guest flushed without
resubmitting the write. After all voters reopened their original media,
Linux ublk read both guest blocks and the hole, synced a third block and
returned the grant. A fresh guest read all three blocks and the hole.
Separately, a direct minority write returned `EIO` and a healed majority
refused another attachment while the faulted grant remained live. The run
did not resolve that grant or establish the failed range's later outcome.
These are separate Linux VM fault domains, not independent physical hosts;
this does not cover clustered native carriers or clustered virtiofs.

| Artifact | SHA-256 |
| --- | --- |
| Voter and consumer input list | `d0b074c3d84617c32868db3ad59a30d3203f3c1ce905932af76d5b77c7e86668` |
| Clustered FUSE warm-stream cut | `7831ce932b448bd151b04d2b1a59066208fdb7628ea5318e291d12b6501cf49c` |
| Guest block lost receipt and ublk handback | `bcd299633da3dcbf42001b6977c70e5570ab154d57fb02a59cc444cf8d8b47b9` |
| Guest block minority refusal | `32d96607765227cabec43f54215945693f8466cb71d379bbf1d725fd400bf819` |

### M3–M5: carry the installed snapshot-admission candidate through handoff and voter loss

The installed `b9788312d5f1c6ee0d1203ece2cc0488050198d7` M2 candidate passed native VFS
cuts before each root copy, same-member writable takeover, and exact cold
FUSE readback. The packaged native block module passed flat and indexed
ublk handoff, cold recovery after a synced write and VM cut on each layout,
and refusal of a corrupted indexed root. Host FUSE and ublk preserved
acknowledged bytes after owner loss. In-flight guest resets passed on both
carriers: vhost-user-blk wrote and flushed again on the replacement queue
before ublk handback; virtiofs reopened read-only and handed the member back
to host FUSE.

The raw clustered FUSE overwrite fixture initially failed before boot
because its shared certificate generator required a reader count even for
fixtures that use only voters and writers. The generator now defaults to
zero readers; the ublk fixture still passes its explicit count. After
that fixture fix, the same installed CLI passed `--raw-members --overwrite
--reply-cut`. The original FUSE descriptor saw the lost reply, synced and
read exact bytes through the surviving pair, and still read them after all
three voters rebooted. Each cold member/journal pair recorded exactly one
edit. After committed grant return, a replacement holder verified the bytes
and returned its own grant.

| Artifact | SHA-256 |
| --- | --- |
| Local carrier inputs | `3b47383986699f0633a31b622735a77270ed6c3cf1b3361bd953ca9da749fb51` |
| Local carrier run | `0956d29248037e370c6b76a8614560599d63542aed747354e9edac790cadb903` |
| Cluster gate inputs | `c40dd65ec172c4b04e9f3326ecb349b6624c945766f6aa0ab86e9edd3bf13548` |
| Cluster gate run | `800e1dfe7f342638af343ab8c0c3cd75bbb64413eb142f176a415484ec99bc1d` |

The separate Linux VMs share one physical host. These checks do not qualify
physical fencing, clustered ublk or guest carriers on clustered backing.

### M3–M4: extend the installed M2 candidate through host and guest handoff

The installed M2 candidate `25412ec7b5c12c2778336b1b771965c2821d3d42`
also passed these host and guest histories on QEMU 8.2.2. The x86 host
used the packaged Linux 7.0.0 kernel with built-in ublk; the virtiofs
consumer used ARM64 Linux 6.8.0-31.

- Killing the busy owner returned `ECONNABORTED` to the pending FUSE
  sync and `EIO` to the pending ublk write. Fresh attachments recovered
  the earlier acknowledged bytes and found the failed block still a hole.
- Native block reopened flat and indexed ublk volumes, including holes.
  The native writer refused a competing path to the same member inode.
  After both flat and indexed VM cuts immediately after native flush,
  a fresh ublk attachment recovered the exact writes. Damaged reachable
  indexed data prevented native writer publication.
- Both guest reset tests held a write while the old queues began stopping.
  The old guest saw no result from the held write. Fresh guests and host
  ublk or FUSE read the committed data, and stale roots were refused.

| Artifact | SHA-256 |
| --- | --- |
| Input manifest | `780cd1c937734ad28cb53f9d9688ba70ffeb736beebe962c8642471282fb2f26` |
| Combined run log | `3ad66a628e930c67740188f1bde3cf51b6ae69365cd5b4c73a9d6eef7e992589` |
| Native block digest checks | `b0dbb851602ba693e69730521e44aad087a3a7cf56bcebd8ab96fb6ef1df6250` |
| Guest block result | `33c18e19aa4a2a5d86f80aeca10a0b1d9fb39f0bcec65bac557be3ea7805971c` |
| Guest virtiofs result | `f75b667857e8aa911a00d25355ba10b548e3ffb40fc7587a6e3478787dc6b54a` |

The guest tests check drain before stop, not an injected callback after
stop. This does not qualify the full POSIX or lifecycle matrix, clustered
backing, physical power loss, FPGA, or matched performance.

### Exact-package M2–M4 VM run

The locked Nix package at `9d1f0bd0088e359e57dd49804c6fd8ef36484318`
installed into a fresh profile. Its CLI, virtiofs worker and both modules
passed these histories on the flake Linux 7.0.0 host kernel with built-in
ublk:

- M2: acknowledged rename and volume flush recovered after VM loss and
  a second torn-root cut; corrupt data returned `EIO`. The ordinary FUSE
  interruption reopened the exact predecessor. Both sync orders on the
  two-member Pool recovered and advanced.
- M3: pending operations failed on FUSE and ublk owner loss and earlier
  acknowledged data survived. Native VFS reopened the FUSE member and
  rejected reachable and unselected corruption. Native block read the
  ublk-written media, wrote back to the same media, and refused retained
  corruption before publishing. The cold ublk replay recovered the first
  native intent and, separately, the first intent after a complete rotation.
  The named-volume test recovered after an injected sync failure and refused
  a busy standalone export without disrupting the open Linux disk. After
  descriptor close the export completed.
- M4: an in-flight write did not outlive either retired guest attachment.
  A fresh guest and host ublk verified the volume; a fresh ARM64 Linux guest
  and pinned host FUSE verified the file after virtiofs reset and drain.

The local-root proof suite passed on the same source. This does not
qualify physical power loss, physical FPGA, clustered carrier parity or
matched performance. The ARM64 guest kernel was Linux 6.8.0-31; only the
host kernel and TideFS artifacts were built by this flake.

| Tested artifact or output | SHA-256 |
| --- | --- |
| Installed `tidefsctl` | `72d536cb4c69c5066a00e94d23b7b08b4ab91f2cd134652ad463aca6c35f6ba4` |
| Installed `tidefs-virtiofs-worker` | `4879d7fe08b9a90affe3916989d43619fe41d1a2c5e0a8e00f03f0b5978f379c` |
| Linux 7.0.0 `bzImage` | `6c04feae855c3fa0178b228545f287fa21800ce3cf6eef6e4d83e9cba3c378b9` |
| `tidefs_block_kmod.ko` | `bb0b65e1c934d5d64d87e06913e397a4f57263d182f7209967a1a665e792ad18` |
| `tidefs_posix_vfs.ko` | `a4c733d1d5556f3512a0c8fa7e769e324721d6f229c6f0e0bb3cc7cbd04b4d99` |
| Nix build output JSON | `6536893d9fb37c661639726c98bd1169f9531fd850f2ba0f1980ba7ea3408dfb` |
| Main VM log | `e93c60988e7c8d1a035dda21a41f3989b06b6a775096a24249b4791d93b1cd9b` |
| Standalone export and virtiofs log | `40fdbab9418b72044b94b4de18f8709d6da070eea9210f048d49205e4e0f649b` |
| Local-root proof log | `97ef7a0226ae868e8135a39ffde927d9a6ba433488374248bedf7eeb3487428c` |

**Earlier exact-package run.**

The sandboxed Nix build at `a35b87039398f88d0a934e39d8e8a51076d03d1a` produced `.#default`,
`.#tidefsBlockKmod`, and `.#tidefsPosixVfsKmod`. The default output contains
both `tidefsctl` and `tidefs-virtiofs-worker`. The module tests booted the
matching flake Linux 7.0.0, with ublk built in. All eight selected scenarios
passed using those exact outputs:

| Stage | Observed history |
| --- | --- |
| M2 `power-cut/run.py` | Acknowledged rename and volume flush recovered after whole-VM and torn-root cuts; reachable corruption produced `EIO`. |
| M2 `--ordinary-fuse` | A cut after root payload durability but before its receipt recovered the predecessor and reopened it exactly. |
| M2 `--mixed-mirror` | File-first and volume-first sync histories both recovered and advanced after interruption; fresh reopen read the successor. |
| M3 `--owner-loss` | Pending FUSE sync returned `ECONNABORTED` and pending ublk write returned `EIO` after owner loss; both recovered earlier bytes. |
| M3 `fuse-to-native --neighbor-ublk builtin` | Native VFS recovered the exact file and hard link, refused active custody and stale roots, and rejected corruption even in unselected graphs. |
| M3 `ublk-to-native` | Flat and indexed volumes reopened exactly; native writer excluded the alternate inode name, flushed changes, and ublk recovered those changes after VM loss. |
| M4 `guest-block/reset.py --inflight --handback-ublk builtin` | The old queue drained before rebind; the fresh guest and host ublk verified the full volume, and ublk refused the stale root. |
| M4 `guest-virtiofs/reset.py --inflight` | Both old queues stopped after drain; a fresh ARM64 Linux guest and host FUSE recovered the exact changed file with the old root refused. |

SHA-256 of tested outputs:

| Artifact | SHA-256 |
| --- | --- |
| `tidefsctl` | `7bce77fc6795ae986f4e3ce27c35f909f8baf47bf1f1ccbe62901552d82c5286` |
| `tidefs-virtiofs-worker` | `1372e6ed919c55f9894fdf04c4554a1371504697d7e2c8da5f9d19ddae45b432` |
| Linux 7.0.0 `bzImage` | `6c04feae855c3fa0178b228545f287fa21800ce3cf6eef6e4d83e9cba3c378b9` |
| `tidefs_block_kmod.ko` | `28ec05c625512a210d3820f6d505ef3d2d4404316821a11e1460f588c79a3270` |
| `tidefs_posix_vfs.ko` | `8089ad0e32638c29160c77618a72fe327f44e512ab239f831fd524160a5c04a2` |
| Nix build output JSON | `c6804f950d9d389f40c647b158223c34061eaf43bb83b542e9aab93f8d8934d8` |

The same default output installed offline into a new Nix profile. The
profile resolved both executables to the built output, and its `tidefsctl
--version` reported `0.421.0`. Both kernel modules loaded in their VM tests.

The M2 correspondence checks also passed on this exact source revision:
Coq 8.20.1 checked the rotation and acknowledgement-floor proofs and nine
closed producer theorems; Verus checked the production rotation guard.
The extracted Kôika histories, 186 simulated frame-check cases and 24
clocked RTL frame hashes agreed with the Rust-generated vectors. The
scheduled replay also accepted the matching receipts from a live file-backed
producer. The run log SHA-256 is
`92dde5b6e56062a5409c8e62ed6ed5eacf95c2d6780b85d6f93a844af2c3bd11`.
This adds correspondence to the VM-cut results, not a physical power cut or
on-board FPGA evidence.

An independent sandboxed default install from `5086039c13657fbe1398ba3e3fe8c19b9584b841`
passed five selected cases on Linux `7.0.0-44-generic`. Nested KVM recovered
both mixed-mirror sync orders after whole-guest cuts, including the exact
successor after clean export. The ordinary FUSE cut before the root receipt
recovered the predecessor. Pending FUSE sync and ublk write failed after
owner loss, and the previous bytes recovered. The explicit-member case
recovered acknowledged file and volume data and refused reachable corruption.
A real named ublk device carrying ext4 returned exact files on a fresh
attachment after clean export. The installed `tidefsctl` SHA-256 was
`f5dabe6baf609f4fa88431e4c7e59cabbb848cc2a51f1b351302f9871e9d08ec`.
This run did not repeat receipt-damage, native handoff, guest reset, or
performance tests and does not qualify later revisions.

On the exact candidate source, Rocq 9.3.0 with Stdlib 9.2.0 checked all
26 queue assumptions and the emitted completion, block transport, read-only
and stable-write rules. Verus `0.2026.11.29.f823b28` (Rust 1.100.0) checked
the production ticket predicate and register bank: five verified items,
zero errors, and all nine intended mutants rejected. The read-only emitter
comparison used the workspace Rust 1.88.0 formatter. This covers the named
queue lifetime and completion checks, not the full release proof matrix.

This is one pinned package run across the listed histories, not cumulative
milestone or release acceptance. It does not cover the full proof, POSIX,
clustered-carrier or performance matrices, physical power cuts, or the FPGA.
The current `master` may be newer than the tested source.

### M4: check the queue proofs for the installed guest handoffs

On the source of the installed `25412ec7b` guest handoffs, Rocq 9.3.0
closed all 29 audited queue assumptions and checked completion, block
transport, read-only decisions, and stable writes against the compiled
Rust rules. Verus `0.2026.11.29.f823b28` verified all five ticket and
register items and rejected all nine negative controls, including old
tickets on reused heads and a stop acknowledged before drain.

The Rust tests exercised the canonical ring, socket stop and rebind,
same-head retirement, terminal notifier refusal, and guest data integrity.
Both lifetime compile-fail tests passed. The clocked block admission test
passed with a short UNIX socket path on the same ext4 scratch filesystem;
the original path exceeded the socket limit before the test reached TideFS.
The ignored Rust test requiring a new ublk capture was not run; the matched
package's separate Linux guest-to-ublk handback is recorded above.

| Artifact | SHA-256 |
| --- | --- |
| Proofs, socket unit checks and lifetime compile-fail tests | `e99aca090812b9a78e039f47f8027dbc832cecc62132b4367c7afa2e365d2d3b` |
| Canonical ring, queue ownership and guest volume tests | `7199697b2ab2c185635a628f5bd311f422776bbd587cff8e89d38235f8bab33e` |
| Clocked block admission | `7e6ed49067886b88345f26bc9fa9cbb845a5d3ce079901ece9bc2e4c6f0967ad` |

The live guest run observed drain before stop. The checked queue rules
and shared-memory tests are software evidence, not an injected post-stop
callback through a Linux guest or a test of physical DMA.

### M4: drain an in-flight virtiofs write on guest reset

`validation/guest-virtiofs/reset.py --inflight` held a second canonical
write after the guest's first file and directory sync. On QEMU 8.2.2 and
ARM64 Linux 6.8.0-31, the old queue started disabling without returning a
stop acknowledgment while the write was held. After release both queues
returned their cursors. The old guest never reported a return from that
write. A fresh virtiofs guest and pinned host FUSE read the committed bytes.
Releasing before reset let the old syscall return and failed the trace
check. The baseline and two held runs passed with the focused worker build
and earlier installed CLI; exact-package validation remains open. This
checks synchronous drain before stop, not an injected post-stop callback.

### M4: synchronous writes through ARM64 virtiofs

The ARM64 worker now admits `O_DSYNC` and `O_SYNC` on writable regular
files only under a write grant. Both use the existing write path, which
confirms publication before replying. This does not grant append, truncate
or write authority. The installed worker from `4c37c22ac8168f8228eafe6b91cc181d6275d349`
refused both opens. A focused candidate worker with the same installed CLI
passed both [synchronous write rows](../validation/guest-virtiofs/README.md#guest-reset-and-host-fuse-reopen)
on QEMU 8.2.2 and ARM64 Linux 6.8.0-31. Both still refused synchronous
append. After each successful write and descriptor readback, the runner
killed the worker before the descriptor closed or the guest explicitly
synced the write. Fresh virtiofs and pinned Linux 7.0.0 FUSE returned the
exact updated file; neither read-only attachment changed the member. The
held-write reset and writable successor control also passed.

The 121 guest-ring library tests passed. Rocq checked `GuestFlags.v`,
including preservation of access, append and truncate bits, and matched
its generated guard to Rust. The unchanged acknowledgment rule in
`PublishCopies.v` was rechecked. This used a focused worker build, not a
new install of the complete package. It does not qualify physical power
loss, clustered writes or guest ABIs other than ARM64.

| Artifact | SHA-256 |
| --- | --- |
| Candidate worker | `19df0db832282e97b310a5a7c7cbb846ab829db2300e9b9c39af8670c51eb390` |
| Baseline and candidate carrier log | `226fd1dcf28b34b8e0333c85da1534a8610ea05e6ce4b2aa2ab592dbfe0b031d` |
| Binary and fixture input manifest | `8d4e24a750a6222417330929dffe6ea8ae42a070f02ee7c51d4507a00e3f8da6` |
| Raw member and console manifest index | `bef9723865e2f5b59b346597622a577cf3cc7e2ae37c8f57dd78979aeece00b6` |
| Rocq and ARM64 UAPI check log | `67b184952e672e56d864fc5878039487a6ec2fb818223c2736bef177e2ff75bb` |

**Exact-package repeat.** The default Nix package built in a sandbox
from `598684abd0773b4a650c16e15181009df7646042` and installed offline into a
fresh profile. Its `tidefsctl` and `tidefs-virtiofs-worker` passed all five
rows on QEMU 8.2.2, ARM64 Linux 6.8.0-31 and Linux 7.0.0 FUSE. `O_SYNC`
and `O_DSYNC` writes recovered exactly after worker loss before close or
an explicit sync of that write; synchronous append remained refused. The
pre-payload cut preserved the whole member. The post-sync cut selected
the exact successor without a reply from the old guest. Both abrupt cuts
and the orderly drain let a replacement guest reuse the scrubbed RAM and
sync a new file. Fresh read-only virtiofs and FUSE verified the expected
namespace and left the member unchanged. This covers the local carrier
rows only, not physical power loss or the cumulative release gate.

| Artifact | SHA-256 |
| --- | --- |
| Source archive | `b635aca246565ab59b74d3e1811d333f9702bffb406f606ef4906d9c3d331701` |
| Nix build output record | `c18c2aa3b7071dce76336621f26eca2624c5363cbdb3e96daf64f60a09cdf50a` |
| Installed `tidefsctl` | `2e2da143f8042a4f769956e56ecdba926670cffbdaf5ee33c89fc6c47e172c33` |
| Installed `tidefs-virtiofs-worker` | `05cdbaa4bfeb92986fa37d9a061aedf98ac77d52b8a1119cbb838cb8cfa058c4` |
| Carrier input manifest | `55fa6a99859b39070e1bed34754e1fbe14a2ca40b10dc2246db8aaaf1629fb02` |
| Five-row carrier log | `6d738390ee40e7bde637bbd88c853101ee39de06fd9f6db9bb79ba20430cda2d` |
| Raw member and console manifest index | `d8ab9bb0776dbe80666f9672cbc566dfea774f607b28a5a14315fd5bfc12492c` |

### M4: abrupt virtiofs worker loss before the write reply

On installed `4c37c22ac8168f8228eafe6b91cc181d6275d349`, QEMU 8.2.2 and
ARM64 Linux 6.8.0-31, the [worker-loss rows](../validation/guest-virtiofs/README.md#guest-reset-and-host-fuse-reopen)
killed the worker while a second write was pending. Neither old guest
reported a result. The pre-payload cut preserved every member byte. The
post-sync cut preserved both copies of the exact successor and its new
frames; it did not replay the write. After both old processes exited, the
runner scrubbed and reused the same RAM. Each replacement guest verified
its expected 811-byte file, then created a 733-byte file and synced it and
its parent. Fresh virtiofs and pinned Linux 7.0.0 FUSE checked both names
and payloads. The read-only checks did not change the member.

The three virtiofs reset controls and the guest block reset with ublk
handback also passed. A fresh virtiofs verifier set to expect the old bytes
rejected the committed cut on payload hash. This is local process loss, not
physical power loss, clustered fencing or DMA quiescence. The test uses
an ordinary write. The installed worker refused `O_SYNC`; the candidate
worker's separate synchronous-write checks are recorded above.

| Artifact | SHA-256 |
| --- | --- |
| Five-row virtiofs log | `df858a6b8c0e331f572bdb2c2cf39d0fe7c3f7609214467d208766fb558198b1` |
| Installed binaries and fixture input manifest | `2bcc12907fced198a828e1116e998c840e23220363a04729a303f5c27fa9b6ce` |
| Raw member and console manifest index | `d692cd09b8105e3f23ba13e27b571abb22ee78432ce20878c74a3bbc7f8bd318` |
| Wrong-payload and guest block controls | `36179405f8990399db2319a415e2ffbe7e9a64c558492c0a9acbee4da7f09b30` |

### M4: writable virtiofs reattachment after a held write

The installed CLI and worker from `4c37c22ac8168f8228eafe6b91cc181d6275d349` passed
[the successor reset check](../validation/guest-virtiofs/README.md#guest-reset-and-host-fuse-reopen)
on QEMU 8.2.2 and ARM64 Linux 6.8.0-31. The old queues did not acknowledge
stop while the write was held, and the old Linux guest never reported its
result. Both queues stopped and the old worker exited before the runner
stopped QEMU, scrubbed the same RAM file, and started a new writable guest.
That guest verified the first file's exact 811 bytes, created and synced a
733-byte second file, and synced the parent directory. A fresh read-only
guest and pinned Linux 7.0.0 FUSE mount verified both files and the exact
namespace. The read-only checks left the whole member unchanged.

The ordinary and held-write controls also passed. Changing one byte of the
second file in the test workload caused cold readback to fail despite a
successful sync. The `virtiofs-successor.Pmwigl` artifacts include the media
and console logs. This checks local reuse after drain and old process exit;
it does not inject a post-stop callback or test migration, clustered backing,
or physical DMA quiescence. No product binary changed.

| Artifact | SHA-256 |
| --- | --- |
| Run inputs | `cd7d80c876794040ac600958f1de7e71910da589220c44b182b6d13f7d91d875` |
| All three runs | `bf427746ad7c5b32819fa0fc92ca8c44ca757f25ce2ae857614df0d915423591` |
| Successor media and console hash list | `a70cba771379d1884de5bb2b2feeb3b675242aa1a68b15a4d96e2ae926602f94` |
| Wrong-byte control log | `bcad29ac2e8656f5db9b7e4d9638dd3e15e9acafeab5de4ed461e7664f9998a5` |

### M4: virtiofs reset and host FUSE reopen

Both the ordinary reset and held-write cases passed on the same offline
Nix profile built from `349964c45ba7e0c2ad9c9ad5463df93e5ecb08dd`. QEMU 8.2.2 ran the
Linux 6.8.0-31 ARM64 consumer; a separate flake Linux 7.0.0 VM exercised
host FUSE. In the held case the old queue started stopping while the write
was paused and did not acknowledge stop until release. The old guest saw
no write result; both old queue positions were returned. A fresh virtiofs
guest and host FUSE read the exact updated 811 bytes, and FUSE refused the
old root without changing the member. This reruns the previously recorded
single-package in-flight gate, adds the ordinary reset control on that
same package, and does not inject a completion after stop or test clustered
backing, physical power loss or the cumulative release.

| Artifact | SHA-256 |
| --- | --- |
| Installed `tidefsctl` | `d2a41b3da55241d54a77ac4a4d8d49c4ec68612ce8f8f0028054e26535eca723` |
| Installed `tidefs-virtiofs-worker` | `763c9d93a808a18ce89bb1ed70743057c2a529b2c9c8bd7e0aaeb01adb2d3334` |
| Flake Linux `bzImage` | `6c04feae855c3fa0178b228545f287fa21800ce3cf6eef6e4d83e9cba3c378b9` |
| Input manifest | `24ac8d54d7c23c4e9ac6a8de31c46e6255fac77924ba9eab23ea984de188a03e` |
| Ordinary reset log (includes manifest verification) | `7594b5b14de36b6996c5c7ae382347f20aa2ee3d355b0b25209592813b11acf0` |
| Held-write reset log (includes manifest verification) | `e40031361efa56937eb062465adff71ff16f8af27ea8d56f6aff3564860de5cf` |

Earlier mixed-build history:

The default Nix derivation now builds and installs the canonical virtiofs
worker (`6ea21238a`). The [reset runner](../validation/guest-virtiofs/README.md#guest-reset-and-host-fuse-reopen)
used a focused build of that worker and the installed `5670024d0` CLI. An
ARM64 Linux guest synced a new 811-byte file and its parent. After QMP
reset, the old worker returned both queue positions and exited while
QEMU was still alive. A fresh worker and guest recovered the exact file.
Host FUSE refused the old digest, then read the same bytes at the pinned
recovered root without changing the member. A wrong data oracle failed.

The reset QEMU cannot restart virtiofs on its stopped connection; the
runner uses a fresh QEMU and worker. It does not inject a late completion,
check clustered backing, or substitute for the single-package result above.

### M4: guest block reset on the installed host-handoff package

Installed `598684abd0773b4a650c16e15181009df7646042` passed normal and
held-write guest block reset on pinned Linux 7.0.0 and QEMU 8.2.2. The
first guest flushed a direct write before reset. In the held-write run,
the old queue did not acknowledge stop or register a new ring while the
second write was paused. After drain, the new guest queue read the first
page, wrote a different page and flushed it. The old guest reported no
result for the interrupted write, which committed exactly once. A fresh
read-only guest and ublk read the exact entire volume, including holes;
ublk refused the stale root digest.

On the archived source, Rocq 9.3.0 checked all 29 queue audit theorems
without axioms. The source checks matched completion, block transport,
read-only admission and stable write rules. Verus
`0.2026.11.29.f823b28` verified all five ticket and register items and
rejected all nine negative controls. The live fixture tests drain before
rebind; it does not inject a post-stop callback or test physical DMA.

| Artifact (`guest-block-packaged.r5wpVH`) | SHA-256 |
| --- | --- |
| Installed `tidefsctl` | `2e2da143f8042a4f769956e56ecdba926670cffbdaf5ee33c89fc6c47e172c33` |
| Two reset and ublk handback runs | `aa90766f893b33848b45ea569be61bbdfb88afe688033740c06c9202c31d2aad` |
| Gate input list | `bb0df357f7495ae3610914e1be6c4e6fcc6af11d24972fc5d9396a6b986f3069` |
| Console and member manifest index | `7ce12aa1f268908c707dbe9f148a80c34dd552eb4ed34ce396b9bf8153c7b3e2` |
| Rocq and Verus log | `00bfc5d21c50c65b3bbe8139be7142046fabe05e689191fcd89c207e1c642da8` |
| Proof input list | `add43f451b45aff3cb2900385bd63fb748ad15b39617e8796ad739400cecd1a6` |

### M4: verify a successor write after local guest block reset

The installed `25412ec7b` CLI passed ordinary and held-write QEMU reset on
the pinned Linux 7.0.0 kernel. The rebooted guest read the original page
on the new queue, then wrote, flushed and read a distinct page. In the
held-write case the old guest reported no result from its interrupted
write. The root advanced once per write. A fresh read-only guest and host
ublk verified all expected pages and holes; ublk refused the stale root.
The old probe, which stopped after reading on the replacement queue, failed
the new check even though it recovered the original page.

| Artifact | SHA-256 |
| --- | --- |
| Input manifest | `327059437056c3b4a0ae28c4fe45e7473c34a30c8af7cac4eb8934d6c7b27229` |
| Reset and ublk handback manifest | `f67ed147f805dca0d08e5f2142e898d7aa10f4c78167d65baf1cda1899957450` |
| Held-write reset and ublk handback manifest | `9801abf458a6a8aaf4de800f04bdf5f226b622ff9fb1eaf2ad735e928fc082f7` |
| Original probe refusal | `2b23b42a7e12eee35f0a7a034c02956d40b829b7a607201ee60895b103aac929` |

This extends the local reset fixture. It does not inject a post-stop
callback or test clustered backing, host power loss or physical DMA.

### M4: recover one canonical volume across guest reset

The installed `5670024d0` CLI passed the real Linux vhost-user-blk flush
and system reset check in QEMU/KVM. The client saw a completed block flush
and recovered the exact page after reboot. A competing writer got
`MemberBusy` while the first export was live. Disconnect released its
socket; a fresh read-only guest read the entire expected volume and holes
before and after rebinding its driver. The test rejected a deliberately
wrong expected digest even when both guests ran successfully.

Reproduce with `validation/guest-block/reset.py`. Reset console SHA-256:
`13b426848ecb73a49cef70d18324403e058eadaf9e30fd58057b08e733a09690`.
This check does not exercise a completion held across reset, host handback
after that reset, virtiofs, or the pinned release package.

The `--inflight` variant pauses a second Linux write before member payload
I/O. QEMU initiated queue disable while the old request was held. Only
once the test released the write did it observe the old queue's stop reply
and then the replacement ring. The old guest did not report a second write
result; the recovered volume contained both pages with exactly one
publication per write. A control that released the write before reset was
rejected. The run used installed `5670024d0` and QEMU 8.2.2; reset console
SHA-256: `07fb4c73b3f510cd5748cb4f4c3ed1329a9c0228b284c25b8705b8bd8313b1ed`.
The checked queue model excludes old effects after stop acknowledgment;
this guest run observes the synchronous drain order, not a deliberately
injected post-stop completion.

After guest reset and detach, the installed `5670024d0` CLI also reopened
a byte-identical copy of that canonical member through Linux ublk. A stale
digest returned `RootDigestMismatch` without exposing a device. With the
correct digest, a read-only ublk export returned both pages and all holes;
detach removed the device and left the member unchanged. The handback test
failed explicitly without a usable ublk driver. Reproduce with
`validation/guest-block/reset.py --inflight --handback-ublk MODULE`.
Handback console SHA-256:
`8e838b82ddef64321b4fb1bf5f0907a0ff2936d413a8ee79b15263e798980ea5`.
This still does not qualify virtiofs or the pinned release package.

### M3: exact-package native handoff gate

**Taken — release integration agent:** make the same-member FUSE/native VFS
and native block/ublk handoff fixtures runnable against the pinned Nix
outputs. Keep the module-backed development checks; the pinned kernel has
built-in ublk and must exercise the same I/O without an external module.
This covers gate wiring, not ordinary filesystem performance or lifecycle.
The current build plan needs 6,212 MiB of uncached dependencies unpacked,
plus kernel build space and test disks; VM 102 had 516 MiB free at planning.

Pass `builtin` instead of a `.ko` file to `validation/ublk-to-native/run.py`
for the pinned kernel. The fixture requires the actual ublk control device
before the test can run. The module-backed test still passes after a whole
VM cut; a boot without either built-in ublk or the module correctly fails
before exercising the volume. A positive run on the pinned kernel remains
outstanding.

### M3/M7: current native VFS durable overwrite performance

The matched overwrite gate remains below target on `4e68459c2eaf1c96d65dbd5f940e57424314963c`.
The Nix-installed CLI and same-source native module ran on Ubuntu
Linux `7.0.0-44-generic`, the same kernel and guest geometry as OpenZFS.
Each arm ran three times; all nine cuts recovered exact file contents.
Each timed batch used 96 `pwrite`/`fsync` pairs, not setup or export.

| Arm | Runs (MiB/s) | Median MiB/s | Runs (p95 ms) | Median p95 ms |
| --- | --- | ---: | --- | ---: |
| Sparse TideFS | 1.2524 / 1.1869 / 1.2161 | 1.2161 | 3.193 / 3.457 / 3.312 | 3.3118 |
| Zero-initialized TideFS | 2.0147 / 1.9717 / 2.0258 | 2.0147 | 1.992 / 2.010 / 1.964 | 1.9918 |
| OpenZFS | 2.2863 / 2.1737 / 2.2044 | 2.2044 | 1.754 / 1.813 / 1.834 | 1.8126 |

Zero-initialized TideFS was 8.6% below OpenZFS throughput and 9.9% higher
at p95. It wrote 5,376 sectors and completed 288 lower flushes per timed
batch; sparse TideFS wrote 9,216 sectors and completed 384 flushes. OpenZFS
wrote 6,144 sectors and completed 192 flushes in that interval, which does
not include work deferred beyond the cut. In a separate zero-initialized
trace, each of 108 edits including warmup issued a data write and flush,
then a backup descriptor write and flush, then a primary descriptor write
and flush. The trace is diagnostic, not a timed comparison. Neither it nor
these narrow overwrite results qualifies richer native features.

| Artifact | SHA-256 |
| --- | --- |
| Installed CLI | `0f07a7ee291c710b2612377dbc17ce9d26cc5ae9be6ee6f65f8271f017928633` |
| Ubuntu native VFS module | `adb696c5f51238eb397d7bfa562207403f4650559eb58e4c5439d73b965e45f4` |
| Matched three-arm comparison | `d49fef48e6af588fb26b9722aef878410b18e5783ac12082f2aea1a64e681cd1` |
| Ordered lower-I/O trace console | `6a01d1a5481678b576e563853176c9943cf73078e793e67f1c2c0009a1fb37b6` |

### M3/M7: reuse native VFS digests of identical fresh bytes

Native overwrite and resize (`f0619f097`) now reuse BLAKE3 results within
one edit, only after freshly supplied input matches the full saved 4 KiB.
The 129 KiB optional per-writer buffer falls back to fresh hashing if
allocation fails. The cache keeps no authority, freshness decision or I/O
result. Reads, authentication checks and all three publication barriers
still run. Rocq checked the digest reuse and insertion lemmas, and the
focused test changed a byte deliberately omitted by the slot selector.

The instrumented zero-initialized arm on `4e68459c2` recorded 34 digests
in each of admission, prediction and confirmation. Their median combined
time was 648 µs across 96 traced edits. Console SHA-256
`142ad693956890fec907d49c89b4e67d1a47f2f7ef11bb5939b135f5ad0b7de9`.

The Ubuntu comparison changed only the native module (control
`5b608147f`, candidate `25412ec7b`); it used the same installed CLI and
rotated trial order. All 24 arms passed exact cold FUSE/OpenZFS recovery.

| Arm | Runs | Median MiB/s | Median p95 ms |
| --- | ---: | ---: | ---: |
| Zero-initialized control | 6 | 2.0190 | 1.9758 |
| Zero-initialized candidate | 6 | 2.3020 | 1.7685 |
| OpenZFS | 6 | 2.0682 | 1.9568 |
| Sparse control | 3 | 1.2093 | 3.3576 |
| Sparse candidate | 3 | 1.2698 | 3.1577 |

Write-sector and flush counts were unchanged in each TideFS pair. OpenZFS
spread was 15.87% in throughput and 15.81% at p95, above the 5% noise
limit. Sparse still misses the target. This does not open the representative
performance or timed xfstests gates.

The exact Nix-installed candidate `25412ec7b5c12c2778336b1b771965c2821d3d42`
passed native write, truncate, append, rename, links, create and
positioned extension VM-cut recovery, descriptor cuts and handbacks, and
same-owner interrupted takeover. Its Ubuntu module also refused corrupt
selected and unselected files and an unselected indexed volume. This is
not a physical power-loss test.

| Artifact | SHA-256 |
| --- | --- |
| Installed candidate CLI | `8e7edc7b4b7c807d86a19ea3dca9714c897c17e19c9ad4bf7b6372d40fd6bca3` |
| Packaged native VFS module | `14f088b3f1c8d15a3ab8238fe4498a0f50e4e3ae680e3c73b8b1ad2ae8934abe` |
| Ubuntu candidate module | `a0968e0e462447259b80c06e772daf5306c9202d854e3b4361643108932e44bf` |
| Rotated comparison | `ed5910f4a517667b594939c0d9f40864afa56a036eb5e2bd54c7388811670989` |
| Pinned carrier gates | `c791a64b1036ea0e1ff9890f499b72314a6aab8df962ece72884b7832c956d50` |
| Ubuntu carrier gates | `e45078c7cbe0c220429d9a7c13fb352d75171c7293b316f4f94f0bedf056e28f` |
| Ubuntu corruption refusal | `23e129c33f831e77b939e3e17807104b6e180b857b03867bd727609d3ebfb5a1` |

### M3/M7: measure remaining native filesystem overwrite cost

The installed CLI and same-source Ubuntu-kernel module from `25412ec7b`
ran the same nine cold-recovery overwrite trials described below. Each arm
used Linux `7.0.0-44-generic`, QEMU 8.2.2, and one `fsync` after each of
96 writes. All recovered exact file lengths and contents.

| Arm | Median MiB/s | Median p95 ms | Timed sectors written | Timed flushes |
| --- | ---: | ---: | ---: | ---: |
| Sparse TideFS | 1.1902 | 3.2857 | 9,216 | 384 |
| Zero-initialized TideFS | 2.2117 | 1.9334 | 5,376 | 288 |
| OpenZFS | 1.8536 | 2.2103 | 6,144 | 192 |

Sparse TideFS missed both targets. Run-to-run spread exceeded 5% on at
least one metric for each arm, so this run does not qualify parity. Zero
initialization also pays up front to write and allocate the full 64 MiB
member: median create time was 71.064 ms versus 23.116 ms for sparse.

Separate traced runs classified all 108 native edits (including warmup)
in each arm. The first stage wrote five frames. Sparse ext4 also wrote
40 journal sectors and issued two flushes in that stage; initialized ext4
issued one flush and no journal writes. Each descriptor stage wrote eight
sectors and issued one flush in both arms. Median time from data-write
issue to final first-stage flush issue was 1.455 ms on sparse versus
0.180 ms on zero-initialized ext4 in these traced runs. This measures issue
intervals, not completion latency. Both traced arms cut after a complete
acknowledgment and recovered exact bytes; the first zero-initialized trace
was excluded after a kernel message split its serial acknowledgment.

| Artifact | SHA-256 |
| --- | --- |
| Matched comparison | `30ca6c7c49d9f5b659cf38e892e5b0fbe3a0b9e2c338c5a9f9009fa1581285b3` |
| Sparse lower-I/O trace | `24548689e7984fa8194ca84010f14c9075428723616a24bf4366c7a5c238495d` |
| Zero-initialized lower-I/O trace | `4b3288a2c11cd93a114785c51053036fa1f270c1a2bcbce6924336c0016a2d66` |

The next optimization should remove first-write backing work or reduce
publication cost without relaxing the data, backup, or primary durability
checks. The diagnostic does not qualify representative performance or
open the timed xfstests gate.

### M3/M7: measure durable overwrites on the native filesystem

The [installed comparison](../validation/native-file-overwrite/README.md)
from `b9a17fce664019a1a5e9c326ce55df839a1668b4` missed the OpenZFS target. On the
same Ubuntu `7.0.0-44-generic` kernel and KVM geometry, both arms acknowledged
96 overwrites with one `fsync` after each 4,032-byte write. All six cold
recovery runs read exact bytes and lengths after QEMU was killed. TideFS
reopened through FUSE; OpenZFS imported the same file vdev. The TideFS CLI
was Nix-installed; its module was built from the same source against Ubuntu
headers, not the pinned Nix release kernel. OpenZFS userspace was
`2.2.2-0ubuntu9.5`; its kernel module was `2.4.1-1ubuntu5.1`.

| Arm | MiB/s by run | p95 ms by run | Median MiB/s | Median p95 ms |
| --- | --- | --- | ---: | ---: |
| TideFS native | 1.1320 / 1.1888 / 1.1799 | 3.815 / 3.405 / 3.469 | 1.1799 | 3.469 |
| OpenZFS | 2.1275 / 2.0640 / 2.1370 | 1.976 / 1.978 / 1.886 | 2.1275 | 1.976 |

Both arms issued zero lower read sectors during the timed batch. TideFS
wrote 9,216 sectors and completed 480 flushes per run; OpenZFS wrote 6,144
sectors and completed 192 flushes. The counts do not account for deferred
OpenZFS checkpoint work. TideFS p95 spread was 11.80%, above the 5% noise
limit; its fastest trial still missed both targets. This is a bounded
hot-file diagnostic, not xfstests or a release performance pass.

| Artifact | SHA-256 |
| --- | --- |
| Installed CLI | `ee9bc419ab67ef8b00721475dd2d223b3f9b62b024592e285bcb24052abbd991` |
| Native VFS module | `c18b5f7a32509c7d84123eb78fda90c0144f2313d8d55ccd8477b7a6e650f740` |
| Guest kernel | `b9bf9d1463a63a53512e473f3589e66097eb6d40981d6059af231b6ef251a3b9` |
| OpenZFS module | `7a5c7cd83080df26a7a32f78d850286234ba58ff1e63c7483583b1fb406043ee` |
| Boot archive | `7c27c5198f82dbecbc7440bac346446383889c901512d468d863b0ac48ce8d7d` |
| Comparison log | `af6fd7bd1860a1171c90698e1ed635e83696b3066a9c2926dff69382f5ea1773` |

The installed `40b093bf604f5130a8126054b0cf7407c2b2bf81` candidate made file and
directory `fsync` observe the confirmed durable root under the mount lock.
The lower-file writeback error check remains; admission and the publication
barriers are unchanged. The pinned-kernel read-only and writable handoffs
passed, including a neighboring indexed ublk volume, both corruption
refusals, and native `fsync` followed by QEMU kill and FUSE recovery. In a
separate Ubuntu-kernel run, device mapper returned lower write errors:
`pwrite` failed with `EIO` and two rounds of file `fsync`, `fdatasync`, and
directory `fsync` all refused with `EIO`. After a VM cut, FUSE read the exact
prior bytes and lengths. Rocq checked `native_namespace_sync_exact` and the
Rust predicate it emits; focused canonical-frame tests passed.

The matched diagnostic rerun cut 96 of the 480 lower flushes in every run,
with the same number of sectors and all six cold reopens passing. It did
not establish latency or throughput improvement within noise, or pass
OpenZFS parity: the best TideFS run missed both targets.

| Arm | MiB/s by run | p95 ms by run | Median MiB/s | Median p95 ms |
| --- | --- | --- | ---: | ---: |
| TideFS native | 1.1847 / 1.2388 / 0.8052 | 3.405 / 3.228 / 5.847 | 1.1847 | 3.405 |
| OpenZFS | 2.1002 / 2.2455 / 2.2041 | 1.878 / 1.791 / 1.872 | 2.2041 | 1.872 |

An Ubuntu-kernel function/block trace of the same installed source found
108 edits including warmup. Each edit staged five frames, then ext4
committed one journal transaction with two lower flush requests. Each
of the two descriptor confirmations then caused one lower flush, with
no intervening journal commit. All 2,700 trace entries were retained;
FUSE cold recovery passed. Trace console SHA-256:
`cbb3c5499a3649de58e469e63111d0cc85769a6075868380f23f0434230aeb84`.
Native length and namespace changes remain unqualified.

The same installed candidate was tested with an identical logical member
image prewritten into a fresh ext4 file before native admission. This
removed 3,840 lower write sectors and 96 lower flushes per timed batch
(9,216 to 5,376 sectors; 384 to 288 flushes), with exact FUSE cold recovery
in every run. Compare with `--prewritten-control` in the same runner. The
prewritten arm writes and syncs all 64 MiB before timing; the setup cost
and additional space are not free. This is a carrier diagnostic, not
an operator procedure or OpenZFS parity.

| Arm | MiB/s by run | p95 ms by run | Median MiB/s | Median p95 ms |
| --- | --- | --- | ---: | ---: |
| Normal ext4 file | 1.1377 / 1.1741 / 1.2243 | 3.417 / 3.458 / 3.218 | 1.1741 | 3.417 |
| Prewritten ext4 file | 1.9684 / 1.9424 / 1.9659 | 2.004 / 2.038 / 2.016 | 1.9659 | 2.016 |

Prewrite comparison log SHA-256:
`4ba8eb8472b04a4482e7bef640c80ed9483ed7d285d13096c31af8dd31c66ec4`.

Installed `37ecd6f0b35e04a59202a8f6090ad21c2ce706d0` accepts existing `pool create --zero`
on a new append-only canonical regular-file member. It writes and syncs
zeroes under the exclusive open before publishing either label. The
pinned-kernel gate checked native overwrite, VM cut and exact FUSE reopen;
it refused a second create without changing any bytes. Other canonical
member formats refused `--zero` before creating a path. On a 40 MiB ext4
scratch disk, initializing the 64 MiB member returned `ENOSPC`. The partial
file still read as all zeros, and pool status refused it with `LabelMismatch`
both before and after the VM cut. The default sparse create is unchanged.

The matched Ubuntu-kernel run (`--zero-create`) verified cold recovery in
all nine trials. The 64 MiB zero initialization took a median **65.772 ms**
versus **20.406 ms** for sparse create. It allocated **131,072** backing
sectors versus **64** and wrote about 64 MiB more during create. In the
timed overwrite batch, zeroed members wrote 5,376 sectors and completed
288 flushes versus 9,216 sectors and 384 flushes on sparse members.

| Arm | MiB/s by run | p95 ms by run | Median MiB/s | Median p95 ms |
| --- | --- | --- | ---: | ---: |
| Sparse TideFS | 1.1887 / 1.2134 / 1.2233 | 3.343 / 3.307 / 3.323 | 1.2134 | 3.323 |
| Zero-initialized TideFS | 2.0261 / 1.9908 / 1.9581 | 1.957 / 1.994 / 2.023 | 1.9908 | 1.994 |
| OpenZFS | 2.2064 / 2.2456 / 2.1529 | 1.896 / 1.847 / 1.888 | 2.2064 | 1.888 |

Zero-initialized TideFS was 9.8% below OpenZFS throughput and 5.6% higher
at p95, outside the measured variation. The test is bounded, excludes
setup from the hot path, and does not qualify performance or physical loss.

| Artifact | SHA-256 |
| --- | --- |
| Installed CLI | `fd3c14c6158b51a7f95ca4453b31c3d88a99eb38ff8bd674bb4d5bb2a58a81af` |
| Matched three-arm comparison | `86a21316febffc2a0658f131530ea988434ac6a02767987936cf72f44c87df5a` |
| Ubuntu-kernel ENOSPC gate | `dc78382ec6ebf967e86dacd2c39dd4b1ed175d29d685264ee4830fb7ca3149cf` |
| Pinned-kernel mounted and refusal gates | `257bf2384121c002250e879b8e60f998af20affb7061eecbea9f63f7af357d35` |
| Rocq, focused Rust and CLI check | `219184b3947a99419514313081ff194111ad85d66dd5566aa457a53cab1b4253` |

| Artifact | SHA-256 |
| --- | --- |
| Installed CLI | `ac10d5a01333a8c53d734d696b472e54f6c21d5ac764063597a068dca0932cfd` |
| Pinned-kernel native VFS module | `568d7e0418127faf8da4b34fd47cd9def9ca06e6d64fc29a4fbb978745093ace` |
| Ubuntu native VFS module | `010886066d3c1eb32f101156f687d42015404cf09aee458994d27cff478472f6` |
| Pinned-kernel handoffs | `7236a851ae44cce2befcef70af566636343e11339e281fa483330bf9db347be4` |
| Device mapper error cut | `8e76379af1d322d31e73f5047a07848ad126517d938eb63e703fbe0ccc6c16bc` |
| Device mapper cold recovery | `8b0672ffb0a82edbe3a79328a0c23497bca344d3f4a2a840f01a9d53f54bb35a` |
| Matched diagnostic rerun | `20ce4408a2b5602be478b35e4d2929ee8e163dfee2615f4a862b61e8b6f76379` |

### M2: install and cut-test the mounted snapshot admission candidate

A fresh Nix profile installed the package from `b9788312d5f1c6ee0d1203ece2cc0488050198d7`.
With that CLI (`4c205d9476b772eec368fb1383468e3e745ca48372c67a389853fb9da0c845f0`) and the pinned Linux 7.0.0 kernel with built-in
ublk, the combined fixture recovered the acknowledged mounted rename and
ublk flush after a VM cut, and recovered them again after a second cut
with torn recovery descriptors. A damaged payload returned `EIO` live and
prevented a fresh import.

The singleton `--mixed-hold-pressure filesystem-snapshot` fixture passed
on the same installation. After 21 snapshots, the next creation returned
`ENOSPC` without writing any member sectors. The previously accepted ublk
write still synced on its original descriptor. After export and a fresh
boot the selected snapshot names and retained bytes were exact, the refused
name was absent, and both FUSE and ublk matched their expected bytes.

| Artifact | SHA-256 |
| --- | --- |
| Nix outputs | `508247f04973be0875644d9545de6b982a74205b65b24bbfe88705b6cbd2f0c4` |
| Gate inputs (including pinned Linux 7.0.0) | `f0250e65acc768f731e35959ac2b0f7a3ff9bc87116811b283df9de8ba929fe2` |
| Combined gate log | `82051b85b567da1216cccb1422b127c2f886b9ee729798c63c1e98d8b485c9fc` |

The VM cuts do not constitute physical power interruption. The singleton
test does not cover the separately owned raw mirror pressure check.

### M2: repeat mounted replacement and ublk recovery on the installed package

The installed package from `25412ec7b5c12c2778336b1b771965c2821d3d42` passed the four-boot
`validation/power-cut/run.py` fixture from `a24450d9c6a34410721eefcf47ab012cbec8a639` on the
pinned Linux 7.0 kernel with built-in ublk. The fixture used separate
canonical members for the FUSE filesystem and the ublk volume. The first
VM cut followed the mounted rename and ublk flush acknowledgements. The
second cut followed a persisted 88-byte tear of the next backup descriptor
in each real writer takeover, before either recovery finished. On reboot,
FUSE returned the exact replacement and ublk returned both acknowledged
blocks and an unwritten range. An out-of-band data-frame change then
returned `EIO` on an existing FUSE handle and `DigestMismatch` on a fresh
mount.

| Artifact | SHA-256 |
| --- | --- |
| Installed CLI | `8e7edc7b4b7c807d86a19ea3dca9714c897c17e19c9ad4bf7b6372d40fd6bca3` |
| Runner log | `cbf6dfd586042e2ec72b9b008f88b292bb25d4e9f9d2c395cf13bcc98dc37664` |
| Media after acknowledgement cut | `ff089ba1dcc2f8773666ae9a9e5a70e65c0f5609b2825e13d91d314384988149` |
| Media after interrupted recovery | `49cab7fbfa522cac09e39a957544a4811d47ef5f316b444adb94845c359b347d` |

A separate check from the same package source revision passed the disk
rotation and acknowledgement-floor proofs, including the Verus negative
controls. The checked producer, batch, receipt and software Join blocks
matched the Rust includes. The frame suite passed 186 RTL frame-check
cases (3,424 beats), 24 frame hashes, the 2,189-edge clock comparison, and
scheduled Kôika replay against file-backed receipts. Coq 8.20.1 checked
closed assumptions for the four audited frame and circuit theorems.
The circuit was simulated, not run on hardware.

| Artifact | SHA-256 |
| --- | --- |
| Proof and correspondence log | `b79534b0287d36dd90bfeed468529001935ead94f3091cd3a0e75dc3a0631fa5` |
| Canonical Rust frame vectors | `b61ba84234731af7103bc5d60d5ae572f69ede2f713574e3373c02aa50290afa` |

Physical power interruption and on-board FPGA acceptance remain open.

### M2/M3: interrupt native recovery before the primary descriptor reaches media

The installed package from `25412ec7b5c12c2778336b1b771965c2821d3d42` passed
both nested cuts on Ubuntu `7.0.0-44-generic` and the pinned Linux `7.0`
with the fixture in `4f9c44ab1`. After an initial cut before the original
backup, the recovery cut left only an allocator reservation frame and its
durable backup. After an initial cut before the original primary, the
recovery cut left the original backup and changed no member bytes. Neither
recovery attempt reported success before the cut. In both cases FUSE
reopened the exact generation 100 and matched both names and inode identity
without changing the member. Retrying native takeover mirrored that exact
descriptor. The next acknowledged write appended five fresh frames and
survived another VM cut; cold FUSE verified generation 101 and exact bytes
through both aliases. The prior writable FUSE handback gate still passed.

| Artifact | SHA-256 |
| --- | --- |
| Ubuntu two-cut fixture log | `9e1d5b228fcb8d492b0dec2f7bd25d5d5eacd0c12df78f83008670b33723f1e5` |
| Pinned two-cut fixture log | `3ea551cafbae3fd008f57fdbacc63a6e357f4a0d9a68be05b5d8bed0d89c7ef4` |
| Writable FUSE handback control | `05bfcb3717f4235b0919d59ccf27e78c490f5956498d7b72e7fcd98f430f178f` |

These are VM cuts on disposable file-backed media. M2 still requires
physical interruption after acknowledgement and during recovery.

### M3: native VFS recovery of interrupted append-only publication

The installed `ded9c1c777565f1a62e5cca4e78e2212e17b856f` candidate passed native recovery after cuts before
the backup and primary descriptors on pinned Linux 7.0.0 and Ubuntu.
`pool mount-native --overwrite-existing --recover-interrupted` keeps the
same member lock through verification, repair, and subsequent writes.
Without the flag, both mounts still refused with `EUCLEAN`. The recovery
mount refused a wrong digest and excluded a second writer through a hard
link to the backing inode.

The pre-backup cut selected generation 99. Native recovery preserved the
five staged frames, published generation 100 with only the allocator
changed, and published the next acknowledged write at generation 101.
The pre-primary cut selected generation 100; native recovery filled its
exact primary copy without adding a generation. The next write reached
generation 101. A second VM cut and read-only FUSE reopen confirmed the
exact acknowledged bytes and hard-link identity in both runs. The
existing writable FUSE handback remains a separate passing control.

This covers the private append-only native VFS profile, not replayable
file intents, arbitrary descriptor damage, clustered fencing, or physical
power loss.

| Artifact | SHA-256 |
| --- | --- |
| Installed CLI | `f2486ae8a5129cec1c0b2810f12bd2bf254b881404d6227fb71efbca4435c303` |
| Pinned native VFS module | `f3d1c011d442aaed08669a9189df344ec45f503428a70f24ca7be29e017156b8` |
| Pinned recovery and regression log | `48a4eefe61c1a9e64119fe454d3e7b5830d5351ecb53c1991f13f3ca9d26daa0` |
| Ubuntu recovery and regression log | `351ccb0d0b7d9b06c6a4f6a7a90df13c97f7acbd544920548d08a356720cb1f1` |
| Rocq, focused Rust and CLI check | `cba8812abcffd70c1f1a90d342644eb217129b72d3bbf2c328764b26cbe861ee` |

### M3: native VFS cuts during descriptor publication

The installed `37ecd6f0b35e04a59202a8f6090ad21c2ce706d0` package and pinned Linux 7.0.0
module passed [both descriptor cuts](../validation/fuse-to-native/README.md).
The unmodified native VFS module staged exactly five frames on a zeroed
append-only ext4 member, after handoff from FUSE and indexed ublk. A private
QEMU disk endpoint held the target write before persisting it and reported
no acknowledgment. Before the backup, both old descriptor pairs remained
intact and FUSE selected generation 99. Before the primary, only the saved
backup changed, and FUSE selected the linked generation 100. In both cases
FUSE required the exact selected digest and checked both hard links, inode
and bytes. The entire member was unchanged by cold read-only reopen.
The ordinary read-only, corruption and post-acknowledgment cuts also passed.

| Artifact | SHA-256 |
| --- | --- |
| Before-backup gate | `2a43e6a819a9fdd5234099b1b7ce38ef8b20fd3e9ca4c8a14bad1a9ded5e3a21` |
| Before-primary gate | `5bade12314c19f24581d997d5e0483e2fb5c9d33d0756e0f17bb6b6221abf88c` |
| Read-only and acknowledged overwrite controls | `10967f466187e1058305edeb249287250f9f238daefeb70fad5298fcafcc7747` |

This controls the cut before each lower descriptor write; it does not
exercise a torn copy, restore a writable owner, or qualify physical loss.

With `--handback`, this same installation exercised writable recovery.
Direct native admission returned `EUCLEAN` after both cuts. Before the
backup, `pool repair` correctly made no descriptor changes and did not
clear the abandoned suffix. Before the primary, it refused to treat valid
unequal descriptors as damage (`RootRotationInProgress`). In both cases an
exact-digest writable FUSE takeover preserved the selected bytes and inode
before handing the closed member back to native VFS. The new native mount
fsynced a distinct overwrite, the host killed the VM again, and cold FUSE
read-only verified both names and the new digest. The raw handback images
kept every retained and staged frame unchanged. The before-backup handback
appended one allocator frame and five edit frames to reach generation 101;
the before-primary handback appended only the five edit frames to reach 102.
This covers explicit operator handback with room to append; it does not
establish full-member handback or physical loss.

| Writable handback artifact | SHA-256 |
| --- | --- |
| Before-backup | `9c6fd7e62096e1f6123ba11d4fef0bc3b8a21c7b7d2c40e1dec24f90ea9b8165` |
| Before-primary | `f2cb98410f04c133024ed4852f6b0160e8eff11ccd88df0fdd4b27458539cf4e` |

### M3: bounded native VFS extending writes

The installed `c424049795ff8cc6787c773b6f0f146ab015a7e5` candidate passed `--native-extend` on
pinned Linux 7.0.0. Positioned writes preserved the seek cursor. Writes
past or across EOF preserved untouched bytes and zero-filled gaps. The
gate verified short counts at `RLIMIT_FSIZE` and the 4,032-byte format
limit, refusal at each limit, and the same inode and exact byte image
through both aliases after a VM cut and read-only FUSE reopen. The prior
installed module refused the first positioned write past EOF.

The Ubuntu run and packaged link/unlink, create, append, rename, truncate,
overwrite, and both existing overwrite cut/handback gates passed. Native
positioned write and append now share the verified byte-overlay path.
This does not extend the media format beyond one payload frame per file.

| Artifact | SHA-256 |
| --- | --- |
| Installed CLI | `3ba94582deffc746c28861196420611a515abe60205dba89ecae4a4d36102bea` |
| Pinned native VFS module | `42de7fa743de3c52a5571a5c0b38f9246982b5ece215597ca1fc66581e0a4941` |
| Pinned extend and regression log | `24aaf93f970959c8afd30e0922966dbae8084acc8a4cddb5b396ae46874b70e1` |
| Ubuntu extend and regression log | `3ebbea9467baa9ab3d7b22f8c7279d0a3aa0f0b847c68913b58a36fd36e98e7f` |
| Prior installed negative-control log | `e686337eea67d2d2791d35e92346ab80f36730e0da8c16e50f62ba380576a379` |
| Rocq, focused Rust and CLI check | `9ba192229fdaac045011c3091e0cc8802f4657a6fb1273a8afc15a7b10da2aad` |

### M3: bounded native VFS hard link and unlink

The installed `3ac46832173ed9a9031b61ef4bee4e5464b80a07` candidate passed `--native-links` on
pinned Linux 7.0.0. Hard links shared an inode and its writes. The gate
removed names while holding the inode open, linked it again by descriptor
while an alias remained, and confirmed that last unlink preserved the
open inode and bytes but prevented relinking and detached writes. Creating
at the old name produced a different inode. After a VM cut, read-only
FUSE recovered only the new inode and its two aliases with exact bytes.
The preceding installed module refused the first hard link (`EPERM`).
The Ubuntu run and packaged create, append, rename, truncate, and both
existing overwrite cut/handback gates passed. No media format change.

| Artifact | SHA-256 |
| --- | --- |
| Installed CLI | `f64f004403a52cb867a0d5097f01de50a61dfa1b32fd82a8db114a707e5d4ba5` |
| Pinned native VFS module | `29df13b403d64b5a88e967c24060dc5580b8e3ca9df58fc7794c6f075e20f687` |
| Pinned links and regression log | `57f1bdb9cc52214217ced53c0d987cbbf64d0274e8841bf067513cc737776da0` |
| Ubuntu links and regression log | `c6cc82687c3706002c57ad6017dc4552ede56400c42bee3bc556cb82ae049d1c` |
| Prior installed negative-control log | `4858a8fecdd51b7d7d1511c70c50a9ad1c4e5f1a0c93c4a937bd835b9141e398` |
| Rocq, focused Rust and CLI check | `15b3c972c63d5906629317e578058f734cd89435e4e785d3932bf49b8029172b` |

### M3: bounded native VFS regular-file creation

The installed `b6d2027a5ec8572b014fe9ac67d638fade2e57c8` candidate passed `--native-create` on
pinned Linux 7.0.0. It created a fresh empty inode and name, appended
through that inode, and reopened it for write. Exclusive collisions
returned `EEXIST`; the full flat directory refused a further birth.
Repeated replacement preserved open displaced inodes and reused their
in-memory slots after close. Cold read-only FUSE recovered the exact
reported inode numbers, contents, and empty files after a VM cut. The
predecessor refused the first vacant create. The packaged append, rename,
truncate and overwrite cut/handback gates also passed.

The initial Ubuntu build overflowed a worker's kernel stack during root
confirmation while birth staging locals were still live. The final build
runs staging separately from confirmation and passed the Ubuntu gate.
The mount still projects private `0600` files, refuses other create modes,
and supports only the bounded flat directory. No media format change.

| Artifact | SHA-256 |
| --- | --- |
| Installed CLI | `9575e7ba8c074d173f14466518b2b646e44dfcd416111b40ad6c5f3587df3d8f` |
| Pinned native VFS module | `dcd1ad81a72eadc44d6519b4fbe44ee0fff79c8188e874447f7914f907590bce` |
| Pinned create and regression log | `63c631340663ff03f3538871447aa4060d1ecd543aeb50e0eb65159e77b8dd87` |
| Ubuntu create and regression log | `ecec6fe5dc52cf43367779fa57ed333e6c36b22f98e50c2f170deeb15406e811` |
| Prior installed negative-control log | `84b65b0e160d96a6d11b9c4903402246176940f239bba67090f33bbe535df116` |
| Rocq, focused Rust and CLI check | `002b6f68943e0bee0caa4dc4facea787fe0bce5d9fe0bd7c3dedb729d59fcf34` |

### M3: bounded native VFS append

The installed `8b3b2e2a2807feaf1118a67fe0da1c0b23e7b1b4` candidate passed `--native-append` on
pinned Linux 7.0.0. Two concurrent 1,500-byte `writev` calls on separate
`O_APPEND` opens of hard links each landed at one EOF without interleaving.
The probe checked the per-open offsets, Linux positioned `O_APPEND`,
`RWF_APPEND`, and exact short counts at `RLIMIT_FSIZE`, on a user-buffer
fault, and at the 4032-byte file limit. Past the limit the write failed
without moving the file position. After `fsync` and a VM cut, read-only
FUSE recovered the exact observed write order, bytes, aliases and inode.
The predecessor refused the concurrent append with `EOPNOTSUPP`. The
candidate also passed rename, truncate and both overwrite descriptor-cut
and writable-handback gates. The Ubuntu kernel build passed append,
rename and truncate with the prior CLI. No media format change.

| Artifact | SHA-256 |
| --- | --- |
| Installed CLI | `b3fabe722d603ba61e8867be2bf7a003031e445defa2a48bdd6dd16cda54fcd1` |
| Pinned native VFS module | `fea91afc2bcd57c5a38b6bfe0ea38e2087895cd0733d106b15a8f7268d326100` |
| Pinned append and regression log | `b74723ac7c38fc903723364bd6775abdbfafe339ff1e84ad56c29b25acbfc4f7` |
| Ubuntu append and regression log | `9d0d4f99ce359627a0f3f2ea6a01dfcc891a7e5213008835d73cb454ee8608a5` |
| Prior installed negative-control log | `7308ec0de7d3b82ab3d0dca2766ae67198f8ffd82f9664cbf27251070e65c0dd` |
| Rocq, focused Rust and CLI check | `600f578e307997e06a25ea4bb014780a3a6487c1ea626fb9899bef2c25b45a47` |

### M3: bounded native VFS rename

**Interrupted native replacement recovers exactly one namespace.** With
installed package `4c37c22ac8168f8228eafe6b91cc181d6275d349` and its native
module on Linux 7.0.0, both source and destination descriptors were open
when the guest invoked replacement. The disk endpoint held a descriptor
write unanswered and the host killed QEMU. Neither syscall returned. Before
the backup write, read-only FUSE recovered both original bindings from
generation 104. Before the primary write, it recovered generation 105
from the durable backup: the destination named the source inode, and the
old source name was absent. Both runs checked all names, inode numbers,
link counts and bytes against the exact selected digest. Each member had
exactly five new frames and the expected descriptor copies, and FUSE did
not modify any member bytes. The acknowledged rename and overwrite
recovery controls also passed.

The [fixture](../validation/fuse-to-native/README.md) needs no instrumented
module. Rocq rechecked `NativeRename.v` and `PublishCopies.v`; these model
binding and acknowledgment rules, not disk persistence. This is a pair of
whole-VM cuts, not physical power loss or a directory-tree rename test.

| Artifact | SHA-256 |
| --- | --- |
| Four-row carrier log | `0badd19d92e633f9ee0f2b9ffef74d5fef0e86381b1456aeab4aa29ffa9773e1` |
| Installed binaries and fixture input manifest | `1f3cb58188a214792a533a3d4185a066f5469063c3b92f78d13e9c9a2a6d5cff` |
| Raw member and console manifest index | `f01e32554055413b38b1da5f505d0705b1fe014af4428a89843780e309a71ca4` |
| Rocq compile and check log | `bfbfbee00fbe9d994be5750da0ff6f1c36970018fad7b042b98ff021bff20ffe` |

The installed `74131ca6df5d442d023052ad1270ff39e628be06` candidate passed `--native-rename` on the
pinned Linux 7.0.0 kernel with built-in ublk. The native mount moved into
a vacant name, replaced an occupied name, and exchanged names using the
same generated rename policy as the userspace canonical editor. The test
checked both refused rename modes and a same-inode no-op. A held destination
that lost its last link retained its original identity and bytes, and
refused edits. A destination that kept another link remained writable
through its held descriptor. After file and directory `fsync` and a VM
cut, read-only FUSE recovered the exact bindings, inode identities, link
counts, and bytes on the same member. The predecessor refused the first
vacant-name move. The candidate also passed native truncate and both
existing overwrite descriptor-cut and writable-handback gates. The Ubuntu
kernel build passed the rename and truncate probes with the prior CLI.

This is the flat private append-only profile. Writes and truncate through a
last-link-displaced descriptor and directory-tree rename remain open.

| Artifact | SHA-256 |
| --- | --- |
| Installed CLI | `4a3bd1703d6a8ab3ada2401e37bc1d9fb2217f009267627f01b8552cecafebf1` |
| Pinned native VFS module | `762630bb71e2ef7afda01baee594d1b273ca427bd16a576ee2f838cad61994a5` |
| Pinned rename, truncate, cuts and handback log | `9533382248105a425f9eef9a32c2adf10fcaf0497ac9f8c68763bd720995fb11` |
| Ubuntu rename and truncate log | `e5fcf148807b013f9f17304579aa26a61da495fea7549df72f526a7231c14f5e` |
| Prior installed negative-control console | `be5db54290b8c11b940e9243afdf87a203c83b2ae8627c15d0ab4f8405546801` |
| Rocq, focused Rust and CLI check | `c71bee29a1d99bea46e3234b9cac1efd48cd3b14096886d9dee60965da6ed7c3` |

### M3: bounded native VFS truncate

The installed `16007a4eaff57ba0542c2d0e28f43d0aff23ff38` candidate passed `--native-truncate`
on the pinned Linux 7.0.0 kernel with built-in ublk. The native mount
shrunk an existing inode through `ftruncate`, extended it with zeros by
path up to 4032 bytes, refused larger growth and `fchmod` without changing
size or bytes, and then used `O_TRUNC`, extension from empty, and a
positioned overwrite. Both open hard links saw the same inode and bytes.
After `fsync` and a VM cut, read-only FUSE verified both names, inode, link
count and exact bytes on the same member. The installed predecessor failed
at the first shrink (`EOPNOTSUPP`). The pinned build also passed both
existing descriptor-cut and writable handback gates. The same source
module passed the truncate gate on Ubuntu `7.0.0-44-generic`.

| Artifact | SHA-256 |
| --- | --- |
| Installed CLI | `b9f67ed75018a85890333ba1994cc7f47a692366359a83db6740fd5cc686e226` |
| Pinned native VFS module | `429c284393c7d64da02bb13dae50803fe1281cda5e499a63c0dd64a2ccffcdd5` |
| Pinned truncate, cuts and handback log | `205ecd7a34e89a5a7c6ffa23d8ed1f357cd9e921fab275ab287d316a38771ef4` |
| Ubuntu truncate log | `3f8c11d8ab88215a064b7459ed6cc47fecbf83493d47ff5cacc8e1a73d9539d0` |
| Prior installed negative control | `6c5a6087a60369728142b94aca8efce0566af02206ae1e948b70fc02a2831b06` |
| Rocq, focused Rust and CLI check | `fdc9ce221cf54f488bb587a568379902d7c8f6039b06c5c3df9b3052af64f29c` |

The existing replayable intent encodes volume dataset plus aligned block
offset. The cold local importer validates the target as a volume; a file
mutation cannot borrow that record or its acknowledgment. Native truncate
will not change that authority or the append-only publication barriers.

### M3: durable mutations through the canonical native VFS

The Nix install from `9e8aeb8a83e76fdb04acae5296a5295530a11a03` on the pinned Linux 7.0.0
kernel mounted the existing FUSE-created inode with
`pool mount-native --overwrite-existing`. A positioned write through one
hard link was visible on the existing descriptor through the other. The
native owner excluded a second TideFS writer through a hard link to its
backing file. The VM was killed after the native `fsync`; FUSE opened the
same member on the next boot and recovered the exact bytes, inode and link
count. The default read-only handoff, selected and neighboring corruption
refusals, native block/ublk regressions, Rocq and focused Rust checks passed.

That initial installation only overwrote existing bytes on a clean private
append-only ext4 file member. The later native recovery gate above covers
the two descriptor cuts on that profile, not physical power loss.

| Artifact | SHA-256 |
| --- | --- |
| Installed CLI | `a956c8b3e07c6ea9cfe9c4e27b8a710dfbaa6691f1694029ab0e73a25f23e12c` |
| Native VFS module | `96ef0a38b8218d61c98308aca727f8645287950295fdcf6f73c780c2ab603c9f` |
| Native block module | `2cbb579294b8443f850e50ebff82e25bfe181b5f092837d13db58c5bb42d2b5b` |
| Guest kernel | `6c04feae855c3fa0178b228545f287fa21800ce3cf6eef6e4d83e9cba3c378b9` |
| Native VFS profiles | `b3246a657b3f6f0655620edb3b0be256b06fe2036f14447d2e9b500d5bc5a84d` |
| Native block scenarios | `98877b0351e5710644984265545c5c3bbfda575784349dbf59a6a72a52d6f3de` |
| Proofs and Rust | `c1d1cdd97706d3fc55eac08b789cd203ce15a253b2ff406972afb735a4e30693` |

Installed control `eb010a3c1a06fb6566a790b405dc6a146ca3666a` on the pinned Linux 7.0.0
kernel completed the FUSE-to-native readback with hard links and indexed
volume neighbor, but `open(O_WRONLY)` on the native alias returned
`EROFS`. The kernel module and CLI were built from the same source. The
probe also retained the stale-root and corruption refusals. This is
positive read-only behavior, but a negative control for the writable
reference profile in `mounted-profiles.md`.

| Artifact | SHA-256 |
| --- | --- |
| Packaged CLI | `491c5a01c5ef7ae59c869ffaebe77e815af28908a1bedc7f9977801ad6b9a255` |
| Native VFS module | `7a465644913ce36039361c35294f817aa9ded14265312ab3f8325876eb772112` |
| Guest kernel | `6c04feae855c3fa0178b228545f287fa21800ce3cf6eef6e4d83e9cba3c378b9` |
| Control log | `15e691aad5778acdf4a2f93eacaec0f06dd6b0500cb7360e0cabcfccbe5900ac` |

### M3: FUSE-to-native VFS on the same canonical member

**Taken — release integration agent:** deliver the bounded canonical
read-only handoff from an installable Linux package. This covers the direct
CLI mount, VFS kmod packaging/source closure and same-member admission test.
This does not claim native block, wider native semantics or clustered mounts.

The installed `5670024d0` CLI wrote and synced a replacement and a hard link
in a Linux `7.0.0-44-generic` VM; the old descriptor still read the old bytes
before the FUSE session shut down. The VFS module built from the same commit
registered `tidefs` but refused the same member's label with `ENODEV`. The
native block module separately refused to register the canonical volume as
a raw member alias. Keep that refusal: a raw export would expose metadata,
not the named volume. Both M3 carrier handoffs are still open. Earlier
working-branch experiments are implementation inputs, not evidence on
`master`; bring over only the native path that verifies the current format.

The native read-only correction now passes the same-member FUSE handoff in
Linux `7.0.0-44-generic`. `validation/fuse-to-native/run.py` uses a real
FUSE writer and native VFS mount, with the original backing inode pinned
against writes. It checks rename publication, the old FUSE descriptor,
identical native inode numbers for both hard links, writer exclusion and
release, and exact `ESTALE`, `ETXTBSY`, and `EIO` refusals. Corruption in
an unselected but reachable filesystem also refuses admission. The run
passed with the installed `5670024d0` writer and with CLI and module built
from the same current source; same-source serial SHA-256:
`30eaa864bf129b3b108ca5218e68ddf70201d11f9984dc29bf872aa1cb4aa6cb`.
Same-source FUSE/ublk crash and torn-root regressions also passed.

`tidefsctl pool mount-native` now performs that handoff directly. It needs
the expected root digest and passes the original file to one read-only
Linux mount call, with no loop device or FUSE fallback. The VM regression
now invokes the CLI and also checks `ENOENT` for an absent dataset. The
same-source Ubuntu `7.0.0-44-generic` CLI and module passed; serial SHA-256:
`7a9066eb24b470e315c59fe67478571fee30a94c2303f199e552462df029abed`.

The Nix VFS derivation excluded the shared canonical crate, including the
retained-graph parser and generated Rust fragments referenced by Kbuild.
The corrected filtered source compiles on its own with the Ubuntu build
toolchain. The module built from that Nix source input passed the same
Linux CLI handoff (serial SHA-256
`c77a88ef55b5f6b28c5edd1f4d7cf8114fd70cc64d55fcc43c7836726c673e33`).
This checks source completeness, not a Nix kernel or package install.

This fixes the read-only, append-only, filesystem-only handoff, not full M3.
The original profile refused mixed volume catalogs as well as snapshots.
The mixed-catalog read-only fix below does not add snapshot admission. Packaging both
artifacts into one install, wider native semantics, native block mapping,
and matched performance acceptance remain open. The pinned Nix VFS module
build plan needs 5,843 MiB of unpacked uncached dependencies before kernel
compilation; the development guest has 2.2 GiB free. No benchmark or
exact-package release pass is claimed by this Ubuntu handoff.

### M3: native VFS read-only handoff with a neighboring volume

Native VFS now opens the closed canonical FUSE dataset even when the member
also contains a named volume. Before publishing the mount it verifies the
entire retained graph with the same bounded map traversal as native block.
The prior module refused the mixed catalog with `EOPNOTSUPP`.

Linux KVM passed with a flat volume and with an indexed volume populated and
verified through ublk. The test read the original FUSE bytes and hard-link
identity and then observed `EIO` for damage reachable only through the
unselected volume. Both native block indexed readback and native-write
recovery through ublk after QEMU SIGKILL still passed. Run
`validation/fuse-to-native/run.py --help` for the indexed option. Indexed
console SHA-256: `aa970b37baadba8ada90c3b146c1490abb7cb7b66d0c843e38fec69e780c66b3`.
The checked profile remains read-only, append-only and snapshot-free. No
pinned-package, performance or wider lifecycle acceptance is implied.

### M3: ublk-to-native block on the same canonical member

**Taken — release integration agent:** reopen a closed canonical ublk
volume through native Linux block, with the exact logical volume ID, size,
root digest and acknowledged bytes. Start with a read-only handoff. This
covers the native block admission and queue read path, not host ublk writes,
clustered transport, ordinary Pool space use, or existing VFS VMs.

The native module currently refuses the canonical member as a raw backing
export. Keep that refusal for unbound requests: the underlying member
contains metadata and may carry several datasets. The verification target
is the named volume, including holes and bounds, never the member bytes.

Linux `7.0.0-44-generic` reproduced the gap after real ublk writes, a
consumer flush and exact readback on the 128 KiB named volume, followed by
a clean detach. The native module explicitly refused the canonical member
and did not publish `/dev/tidefs`. Serial SHA-256:
`6719d7f1207e84e2162b76511dbb9c83e975dccde533a1d3dabab5bebddbaa15`.

Shared canonical volume geometry and range decoding now serve the existing
userspace reader and are available without `std` for native admission. With
that refactor, Linux ublk wrote 80 aligned 4 KiB blocks at 16 KiB strides on
a 2 MiB sparse volume, flushed, detached, then read all patterns and their
neighboring holes correctly through a fresh attachment. This exercises the
indexed map rather than only a single leaf. Serial SHA-256:
`b64c381c7ea0150e4c0da2266f8ff8f341e0e26639ae8850fa0d36186e8bca1f`.
The native block module now uses that decoder and the shared retained-root
verifier to expose the named volume, not the member. It attaches only a
pinned, read-only append-only member with no snapshots and at most 8,192
retained placements. It does not activate a writer or recover a different
profile. `validation/ublk-to-native/run.py` exercises flat and indexed maps on
Linux `7.0.0-44-generic`: exact writes and holes after ublk flush and detach,
stale digest and live-writer refusal, hard-link writer exclusion until unload,
no successful block writes, and EIO on reachable indexed-data damage. The
module built from the evaluated Nix source closure using matching Ubuntu
headers. Serial SHA-256: flat
`9046019778a96af8d0491374a51fe5f5529d3144935673418a26db5d9597a645`, indexed
`b3b14f60eae58d45ca88b9d810e308f6a1b8f475bc12370bfb87bc23aa2bc882`.
The FUSE-to-native regression also passed. This is development evidence, not
an exact Nix release build or a performance result. M3 still requires writes
and flush through the native controller, then ublk reopen of the same volume.

### M3: native block write and canonical publication

**Taken — release integration agent:** make the native block controller
write and flush one named canonical volume, then recover the same bytes via
ublk. Start with the shared append-only publication seam (frame encoding,
allocator suffix, descriptor pair, and sync order); retain the existing
userspace writer and exact recovery gates as regression checks. Scope: the
portable canonical-frame library, local-member publication call sites,
native block write/flush, and the same-member Linux test. Do not fork the
allocator, switch to the legacy raw member exporter, or cover clustered,
ordinary Pool, or FPGA writers in this slice.

The bounded clean native writer now publishes the same append-only format.
Linux KVM tested two direct 4 KiB writes and a real flush from `/dev/tidefs`,
then exact ublk readback and a neighboring zero hole from the original
member. This passed after both module unload and QEMU SIGKILL at the flush
acknowledgment, with a fresh ublk boot and no format or recreation. The VM
also verified stale-root refusal, a live ublk owner excluding native takeover,
and native ownership excluding a userspace opener via a hard link. Existing
flat and indexed ublk-to-native read-only handoffs still pass. The reusable
check is `validation/ublk-to-native/run.py`. The scoped stack fix shares the
same BLAKE3 algorithm and reduces its temporary subtree stack for inputs no
larger than a sector; userspace-generated and native-generated frames were
mutually readable.

This is not cumulative M3 acceptance: the native writer admits only a
private ext4-backed, append-only, clean single-member profile (64 MiB member
and flat volume map). It serializes each write, verifies retained and
prospective graphs, and performs three backing barriers for a mutation;
there is no matched OpenZFS result. Wider writes, writable recovery and
larger/indexed maps must not be inferred. Verify the exact pinned package
and the remaining native and interoperable lifecycle paths before advancing
the acceptance ledger.

### M3: native block writing on an existing indexed volume

The Linux gate reproduced the prior `EOPNOTSUPP` on the installed package
from `e9ded7241`: ublk had flushed a populated 2 MiB sparse volume, and
native read-only admission worked, but the native writer refused the volume.
Refusal console SHA-256:
`ee131ca9d547365f2747a20088da0fc6cc86e2c9062a4fd8f984506b62d9240f`.

The native writer now overwrites already allocated chunks of an indexed
canonical map without changing its shape. It authenticates and copies the
edited map paths, then uses the existing root publication. A write that
would add or remove a chunk fails before placement and does not fence the
attachment. `validation/ublk-to-native/run.py --profile native-indexed-cut`
exercises a refused shape change followed by a direct, aligned overwrite
spanning two index leaves. Linux flushed the write, QEMU was killed, and a
fresh ublk attachment recovered the exact replacement and untouched data
and holes. Both runs passed using the installed Nix CLI and Linux 7.0.0
module built from `598f44a66aed401b7448a39c0ced547045ece345`:

| Artifact | SHA-256 |
| --- | --- |
| Installed `tidefsctl` | `dd4e4aed6c10f0f87166bba806cc210c668907681733183a4b68028b37b9c770` |
| `tidefs_block_kmod.ko` | `38091adfddb05014e175e8a1a13c1e2267dfbe5098ce21b8575e942b548e8d7e` |
| Indexed overwrite and cut console | `ca1ce49da8e7cd9d86ce40bfb7a0f89eefdbc2334426ba7c65fb806dd1562158` |
| Indexed ublk recovery console | `db13de91a992e50dc3383669b36d1efc328f5252a106988ce5e598078631050b` |
| FUSE-to-native VFS with indexed neighbor console | `8e41b1ea8f711dd7d38b857d0f941d4e46d086a43c978502658ffd428749097e` |

Flat native writes, exact recovery after a VM cut, and indexed read-only
corruption refusal passed on the same package. `VolumeMap` overwrite,
unaffected-range and reservation claims passed `check-flush.py` with Coq
8.20.1 (temporary import-prefix translation). Native admission remains
limited to the clean single-member append-only profile. This is not a
physical cut, native clustered I/O, or representative performance evidence.

### M3: durable indexed native block write cost

Run `validation/ublk-to-native/run.py --accel kvm --measure-indexed` with
matching installed CLI, Linux 7.0.0 kernel and block module (built-in
ublk). It alternates three runs on each of two fresh 8 MiB volumes with
48 MiB ext4-backed members. ublk seeds 80 or 240 spaced pages and the same
4 KiB page spanning logical chunks 31 and 32. The timed workload is 48
queue-depth-one overwrites of that single page through native block with
`O_DIRECT|O_DSYNC`, including the final `fdatasync`, not setup or readback.
The harness then kills QEMU, and a fresh ublk attachment
compares all 2,048 blocks byte-for-byte, including the holes.

| Seed pages | Trial | MiB/s | p95 ms | Lower sectors written | Lower flushes |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 80 | 1 | 0.2834 | 15.085 | 6,992 | 309 |
| 80 | 2 | 0.2890 | 14.607 | 6,968 | 308 |
| 80 | 3 | 0.2935 | 14.436 | 6,872 | 304 |
| 240 | 1 | 0.1266 | 31.421 | 8,224 | 361 |
| 240 | 2 | 0.1272 | 31.199 | 8,176 | 359 |
| 240 | 3 | 0.1267 | 31.469 | 8,224 | 361 |

Median p95 grew from 14.607 to 31.421 ms; median throughput fell from
0.2890 to 0.1267 MiB/s. The lower device reported zero sectors read in all
six timed intervals (warm cache). This rules out extra media reads in this
fixture, not cached reads or their verification cost. The next comparison
should separate retained-graph verification from backing barriers: each
write currently inspects both the proposed graph before publication and
the observed graph after it. The measurements do not apportion their cost.
Both flat and indexed read-only admission and the existing flat native
write and VM-cut regressions passed on the same package.

Package source `b6d01398e831e3f14d5d2a440374257521c7bd64`:
`tidefsctl` SHA-256 `e2268fc521c3127ba48e330e8b0b18ad23a72c276630135b3065802a9ae92d44`,
block module SHA-256 `38091adfddb05014e175e8a1a13c1e2267dfbe5098ce21b8575e942b548e8d7e`,
measurement log SHA-256 `fded389d6e9fc995fbccb1d434bb4873281c57423ca4bca3e2f4951875b83af8`.
The package predates the measurement runner. This is a targeted diagnosis,
not a matched OpenZFS result, a representative benchmark, or physical-power evidence.

### M3: separate native publication verification from media barriers

Timed both retained-graph walks, every lower `vfs_fsync`, and native
write execution in a private diagnostic module. Used the installed CLI
from `8652e3279871dd22e063bad5deb1c4200a10beb0` for both the unmodified
and diagnostic modules. Each arm ran the 48-write workload with three
alternating trials at each index size. The diagnostic took timestamps
immediately around `inspect_member` (prospective), `inspect` (observed),
and lower `vfs_fsync` using the guest monotonic raw clock. Counters were
sampled at idle, outside the timed interval. No check or write changed.

| Seed pages | Prospective ms/op | Observed ms/op | All lower fsync ms/op | Caller ms/op | Share spent in graph walks |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 80 | 4.619 | 4.628 | 3.905 | 13.595 | 68.3% |
| 240 | 13.423 | 13.407 | 4.168 | 31.412 | 85.3% |

Times are medians of the three per-run means; percentages are medians of
per-run fractions. Both sizes made 193 lower `vfs_fsync` calls per 48
writes (including the final consumer sync); those calls are not the same
as the device-level flush counter. Unmodified-module p95 was 14.523 and
31.588 ms; diagnostic p95 was 14.626 and 32.108 ms. All twelve cuts
recovered every block. This isolates graph validation as the main source
of the warm-cache scaling cost; it does not time hashing separately or
compare TideFS with OpenZFS.

SHA-256: installed CLI `ccd788f788a818ab079f62dd945982385821341b031730ba54d5ec8452e586b6`,
clean module `38091adfddb05014e175e8a1a13c1e2267dfbe5098ce21b8575e942b548e8d7e`,
diagnostic module `4ddf9bbfaed62fe0becaad2995e5e5d58e6e96db7692dda003ebacb910c2926e`,
clean run log `1f0205cafcab4d5e804e0d5c4cba3e771b9663c0e8eb3266011c681cba5c2e76`,
diagnostic run log `44fc25b44b4e046c1bbc1362d510f7ae7e90d05e96dc39d7a8b0ac0eb286c767`.
The diagnostic module is not a release artifact.

The native inspection now authenticates unchanged data once per retained
graph walk. It reuses only complete binding equality at the same offset
in the preceding authenticated root of this walk. Every edge is still
marked for the range, lifetime, unique-placement and identity checks.
Metadata is still read and decoded. The prospective and observed walks
start independently, and nothing is reused across requests. The
`SharedFrame.retained_data_exact` and `new_walk_requires_authentication`
proofs and generated verifier branch audit passed.

The same installed candidate CLI seeded and recovered both arms. With
fresh media per run and the old and new modules alternating, the median
of three trials per arm was:

| Seed pages | Previous MiB/s | Candidate MiB/s | Previous p95 ms | Candidate p95 ms |
| ---: | ---: | ---: | ---: | ---: |
| 80 | 0.2916 | 0.4348 | 14.532 | 9.462 |
| 240 | 0.1270 | 0.2106 | 31.188 | 19.127 |

All twelve VM cuts recovered every byte and hole through ublk. Corrupting
an unchanged reachable data sector after native attach caused `EIO` on
both the next write and the following flush, with no change to either
descriptor copy on either module. All flat and indexed block admission,
write and VM-cut regressions and the FUSE-to-native VFS check with a live
ublk neighbor passed on the candidate. This compares two TideFS modules;
it does not establish OpenZFS parity or a physical power-loss result.

Candidate package source `f172b6914aaad6e335d3b414daef0cfe176aa89e`.
SHA-256: installed CLI `4e67dda26471f4d8b575b00b9e31c9c8f67f69da16dfc676243e06fee221818a`,
block module `0d3af9f2415c74a2794cb270be3b25da0d978f86eb40f98eeaee711522781eaf`,
VFS module `da27909c03687fb1e91df107ffa6ad2e6fe5f3c881bb382ac18725b03f028619`,
run log `4e938c3d86caaace230da905672077f8bfa89b83be462abfc1fa1e8a5e7c1c6f`.

### M3/M7: native block versus OpenZFS on the same Linux kernel

Native block missed the OpenZFS target on a same-kernel QD1 direct,
flush-acknowledged overwrite of an 8 MiB indexed volume. Both arms used
Ubuntu `7.0.0-44-generic` in the same nested KVM guest configuration and
fresh 64 MiB regular member files on ext4. Each seeded 240 spaced 4 KiB
pages and the same page crossing TideFS chunks 31 and 32. The timed
interval included 48 `O_DIRECT|O_DSYNC` writes to that page and the final
`fdatasync`, not seeding or boot. OpenZFS used a single file vdev with 4 KiB
`ashift` and a sparse 4 KiB zvol (`sync=standard`, compression and dedup off).
The [runner](../validation/ublk-to-native/README.md) alternated the arms
and cold booted after every QEMU cut. The zvol import and TideFS ublk
reopen both checked every byte of the volume, including holes, in all six
runs. Flat and indexed native block and injected-corruption regressions
also passed on this distro build.

| Arm | MiB/s by run | p95 ms by run | Median MiB/s | Median p95 ms |
| --- | --- | --- | ---: | ---: |
| TideFS native | 0.2599 / 0.2633 / 0.2682 | 15.324 / 15.355 / 14.984 | 0.2633 | 15.324 |
| OpenZFS zvol | 5.6487 / 5.7428 / 5.5882 | 0.734 / 0.878 / 0.750 | 5.6487 | 0.750 |

TideFS delivered 1/21.5 of the median throughput; median p95 was 20.4×
higher. Throughput spreads (range divided by median) were 3.16% and
2.74%; OpenZFS p95 spread was 19.15%, above the 5% noise limit. Even the
fastest TideFS run missed both targets by a wide margin. During the timed
interval the lower virtio disk reported no read sectors on either arm;
TideFS issued 8,840 sectors written and 385 flushes per run, versus
1,240–1,280 sectors and 51–52 flushes on the zvol. These counters do not
include OpenZFS TXG work after the interval. The next comparison needs to
account for that deferred work separately; don't reduce required barriers
or carry authentication across publication just to improve the timed row.

TideFS archive/install source `be462c9345111adb8027bff8e797db5a611a1017`.
The native module used the distro headers, GCC 13 and Rust 1.91.1, not the
pinned release kernel. OpenZFS userspace `2.2.2-0ubuntu9.5`, module
`2.4.1-1ubuntu5.1`. SHA-256: installed CLI `4e67dda26471f4d8b575b00b9e31c9c8f67f69da16dfc676243e06fee221818a`,
Ubuntu boot image `b9bf9d1463a63a53512e473f3589e66097eb6d40981d6059af231b6ef251a3b9`,
native module `15fa8cf1250e3894afe41e777ab6b6f029f8727ce16dc58ad945f399471d87d9`,
OpenZFS module `7a5c7cd83080df26a7a32f78d850286234ba58ff1e63c7483583b1fb406043ee`,
run log `1b14222166374eee81d853fd75bb2ad2c6b654843ce3fefc95aea2eed02ae43d`.
This is a demonstrated diagnostic failure, not representative release
performance, pinned-kernel qualification, or physical-power evidence.

### M3/M7: account for native block flushes and deferred zvol work

The native-block/zvol runner now measures a clean checkpoint in separate
trials, without changing the timed batch or the VM-cut trial. Three runs
per arm verified all 2,048 blocks after the checkpoint. TideFS wrote
32 additional backing sectors and issued one additional flush per run;
OpenZFS wrote 80 additional sectors and issued two additional flushes per
run. Median checkpoint duration was 1.22 ms for TideFS and 7.78 ms for
OpenZFS. Counting both phases, TideFS still wrote 8,872 sectors and issued
386 flushes per run, versus 1,320–1,360 sectors and 53–54 flushes on
OpenZFS. No backing-device reads occurred in either phase. This short
warm workload does not establish steady-state wear or release performance.
The binaries and configuration match the comparison above; combined run
log SHA-256 `12f0f008ab18786b8785108f6a4ff86012d0cf3558041f157b7772f26701327b`.

The follow-on cut rerun stopped on the third native trial, before the
native device was registered or any consumer write was acknowledged. The
first two alternating pairs had recovered exactly. Linux reported
`corrupted stack end detected inside scheduler` while the native clean
writer waited in `ext4_sync_file` during descriptor confirmation on the
module load path. Failing serial SHA-256
`09b6f8af004bf9a0e65728497874a3b42e0d3ad6434cc36385f9dac6637551cd`.
Don't count that rerun as a pass or change the flush contract to avoid it.

Native block now opens and locks the lower file in the calling task, then
joins a one-shot admission worker. The worker uses the caller's held
credentials and a fresh kernel stack. It runs both graph checks and both
descriptor barriers before the caller can register a disk. A failure
returns no disk; the final reference on the calling task handles failed
admission cleanup. The format, write/flush ordering, and retention checks
are unchanged. Coq 8.20.1 checked `NativeGraphAdmission.native_open_exact`
and `native_worker_returns_only_confirmed` without added axioms; the
scheduler join is a Linux assumption, not a theorem about the kernel.

Archived candidate `bd1c6bdf3656dc5c2bf1a96a3c621d0541c586dd` installed and
passed flat and indexed handoff, stale/live-writer refusal, hard-link
exclusion, ordinary and indexed write cuts and ublk recovery, and
post-attachment corruption refusal on the pinned Linux `7.0.0` module.
The pinned run included eight VM cuts and the corruption trial verified
that neither descriptor changed. CLI SHA-256
`5c6fe616a38248fc25bfafbf3fe313405be35674d782e26e48f77eff4f612d41`,
module `925767fec86a91314380b4a81d48d0dbe0ca28f8184384e64edb75ddec73df2b`,
log `b12a9d266815844acf0bcafca965391a1e87e297d511d9396dec5abbf180edbd`.
The same candidate's Ubuntu module also passed all carrier rows with the
previously installed fixture CLI, including the alternating zvol cuts.
Eight additional fresh Ubuntu boots each exercised failed admission,
successful retry, corruption refusal, and unload without a warning or panic.
Ubuntu module SHA-256 `5e7c5af37621868a628f2e3ff2edc7c0b5ef9cfba5befd96fd8b891954ff8038`,
carrier log `d88283e1ff4658ac1fe1ccbe3bf3a9fa1af26eae8647323f34ee4bad18e40a97`,
repeat log `f28875c54011d5a638305e3590401bec3f7ce60e3480676bc04085cd1aa45612`.

The stack fix did not address the persistence cost. Revisit standalone
flush attribution separately from commit barriers, without hiding a
fenced-writer or lower writeback error. Native block is still below the
OpenZFS target; these VM cuts do not qualify physical power loss.

### M3/M7: attribute native block publication and standalone flush cost

Landed native block data-only lower sync (`8f6a2c3dd`) and its mounted
trace/fault gate (`051aeee93`). The former still calls full-file `vfs_fsync`
and propagates its result for every original barrier. It requires data and
retrieval metadata, not incidental timestamps. It does not change the on-disk
format, descriptor ordering, graph readback, or FLUSH/FUA routing. Coq 8.20.1
rechecked `RootPublication.no_acknowledged_rollback`,
`NativeGraphAdmission.native_write_receipt_exact`,
`NativeGraphAdmission.native_fenced_cannot_ack` and `HeldBarrier.failed_sync`
without added axioms. The lower filesystem and media must implement the
barrier; VM cuts do not prove physical durability.

The archived candidate `84e8b4ad4b9adc3505b4c238cabaf0b84852b2d4` installed and passed eight
pinned-kernel VM cuts with exact ublk recovery, stale/live-writer and alias
refusal, and retained-corruption refusal with both descriptors unchanged.
CLI SHA-256 `f8c914a395ab97a63b646e48ebc90dc88be72c6b67a5b3d6fb7fa2d72d66c28c`,
pinned module `aa77cb19bfd681aaf9a119d9b5baebc84ae573c3888f06950c49f83aff270334`,
pinned log `dae458e8391f9509c47218099ac6ba41dd19ec4f8d825aaeb1ed39ce17cb80d8`.
The separately built Ubuntu module
`16b964dc7c8803c30ec0e2a7f16c632dc768d5450c9faac2f64f5ddce21c74c5`
returned `EIO` on a standalone lower flush error, then continued to refuse
reads and flushes after restoring the backing device; a fresh ublk handle
verified the acknowledged volume. Fault console
`e299c40cb8093e8e060e7ec9990db2e41cab36dd0596113f6f876a3f15a7b721`.

The 48 aligned writes each dispatched three publication syncs (dependencies,
backup then primary) and one standalone sync via `blkdev_fsync`. The explicit
final `fdatasync` added one standalone sync. Both modules made all **193**
lower calls. The old module committed 192 journal transactions and issued
**385** backing flushes; data-only sync used 48 journal transactions and
**241** backing flushes. Traces reconcile with diskstats and both verified
the exact volume. Old/new console SHA-256:
`e757effc7b457a419a674fc6d1687f37d5814cdf87da182be098865cd3dcb56d` /
`4a16ae0ef21e1c89a90517f5ad16b6ea5f6b4beb5a41d6c6898c7b7f3206f3c4`.

Three alternating matched Ubuntu cuts per arm verified every byte and hole.
The timed cut arms measured median 0.3327 vs 5.8136 MiB/s, p95 12.145 vs
0.731 ms (native/zvol). The independently verified clean checkpoint arms
measured 0.3336 vs 5.6706 MiB/s and p95 11.894 vs 0.764 ms, with the checkpoint
time excluded from those figures. Including that checkpoint, lower writes
were 5,440 vs 1,320–1,360 sectors and flushes **243 vs 53–54**. Native p95
spread was 14.71% in the cut arms and 7.57% in the checkpoint arms. The
full Ubuntu run SHA-256 is
`5cbee3d9a678887a1f8a7e789bc2ce0ae45650344ec012b795c830bf8aace5d0`.

Native block still fails the performance target. Standalone flush is one real
backing operation and still detects lower errors, so hiding it is not the
next optimization. The remaining serialization is per-sector root publication
and authentication; use the existing bounded canonical intent and replay work
to remove per-sector publication from the fast path only if every carrier
can recover or refuse an outstanding intent without serving stale state.

### M3/M7: share replayable member admission with native block

**Taken — release integration agent:** make the existing local replayable
root and intent wire checks available to native admission without a second
format or storage owner. Start with the shared observation and refusal
boundary. A clean replayable member may become eligible only after its
actual selector and retained graph are authenticated; a pending intent or
redo-dependent root must not return a stale root-only disk. Do not enable a
native redo writer before native admission and real same-member recovery
can be tested. Scope: native block, the portable codec it needs, and
same-member handoff; not further Pool ublk intake, FUSE, or reclaim work.

The portable codec landed in `ccd25fcaf`. It moves the existing wire format
and its checked placement rules into `tidefs-canonical-frame`; `LocalPool`
still owns all intent writing, barriers and recovery. No label, slot or
receipt format changed. Coq 8.20.1 checked the intent/redo models and the
full flush artifact check. Both focused crate suites and the volume pool
suite passed. Source `ccd25fcaf06a33e7ca121c891de90e4e9dec85ab` passed the five
`validation/pack-power/run.py --replayable` KVM cuts on Ubuntu
`7.0.0-44-generic`: before publication, partial intent, after write receipt,
and both interrupted checkpoint shapes. Every cold boot checked the exact
root, live bytes and snapshot bytes and performed another ublk write.
Development CLI SHA-256
`0702c0a12a7c8c072d0143e78801ad110eec5874117513e4d2e48ac111bb1161`;
run log `865a871694b0beee660e26efd5ffcec745aab99842cb82720be46bbdf15ad806`.

This does not enable native replayable attach. Replayable members select
using the three-slot redo envelope, not the alternating plain descriptors.
Native must authenticate that selector and its retained roots; a root-only
native open must refuse if replay is pending or the required arena bytes
cannot be authenticated. Next: share the redo selector observation under
that guard, and exercise refusal followed by userspace recovery and native
reopen on the same member. Do not bend the format to use both selectors.

`58881320b` also shares the redo envelope codec. Userspace publication
and cold recovery now validate the same wire contract that native admission
will use; a header alone is still not authority. Coq 8.20.1 checked
`RedoSeal.exact_successor`, `partial_copies_keep_prior`, `confirmed_survives`
and `next_slot_disjoint`. Source `b4be35a0d9d1039cdf5d2446604d0499a8171b34` passed the same five
replayable ublk KVM cuts with exact roots, live and snapshot bytes and a
subsequent write (log SHA-256
`ebf15e78dc6b5dd9f22fa37db539470890b772725e2befb84bf680d4c4189872`).

The native read-only graph currently requires virgin allocation generations.
Replayable placements bind allocation generation to frame version, so merely
allowing the label would not give valid admission. The replayable verifier
must check the proper placement invariant under the existing pinned-reader
custody, and refuse rather than repair or publish. Native writes and native
VFS remain outside this handoff.

`6b919d0bb` enables read-only native block attachment for clean,
snapshot-free replayable members. It never uses the plain descriptor offsets
for this profile. It observes both mirrors of all three slots, requires
matching headers and complete primary arena data for the newest root and
its retained predecessor, validates the retained graph with replayable
allocation generations, and refuses a nonempty or invalid intent window.
Native VFS and native write admission still require append-only members.

An exact source archive (`66e6ba281d71d28baa5da13d7595a5304db18f3f`) passed the native handoff and
five userspace replayable cuts plus the append-only flat read and write
regressions on Ubuntu `7.0.0-44-generic`. The live ublk request returned
before the VM cut. Before replay, native returned `EUCLEAN` for the pending
base without publishing a disk or changing the member. After ublk replay
and detach, native refused a stale digest and writable admission, then
returned the recovered bytes and a hole from `/dev/tidefs` at the new
digest. A whole-member hash was unchanged across the native attempts.
Outer log SHA-256
`49d0b9ef449f479bea66e2465be9de31f8d25dffc2b938510a631b1c6d3174e7`.
Coq 8.20.1 checked the three `NativeGraphAdmission.native_replayable_*`
properties and the full local-root flush checker.

The same archived revision built with the locked Nix package and installed
into a fresh profile (CLI SHA-256
`3eb4e6b52bc5e7861e368e9990b7cff009678b74a2318999db991fb6d76093e9`).
The installed CLI repeated the replayable handoff with a same-source Ubuntu
module (log SHA-256
`75f09a81d78580649c25c9ea6bc42a31da9c2b394add8678d70a44416368b086`).
The installed CLI and packaged native block module also passed the two
append-only checks on pinned Linux 7.0.0 (log SHA-256
`29ed1bc001b97d1cdb1165545bbc763fa49bb25c01a2c3b86f77dd0496c3fc49`).

Next: scope native replayable writes to the still-failing matched sync
workload. Model and verify ordered intent receipts, bounded checkpoint
capacity, error fencing, and restart on the same member before enabling
writes. This handoff is neither a performance result nor release acceptance.

### M3/M7: share the replayable block intent receipt before native writes

Landed in `176f90eef`. The live replayable ublk writer uses
the shared backup store, primary store, stability barrier, and exact
readback of both images before advancing its acknowledged prefix. No
wire format or native write permission changed.

Archived candidate `3afa10776` passed six ublk VM cuts, the
same-member native refusal/recovery/read handoff, and both append-only
native profiles on Linux 7.0.0-44-generic. Only unrelated POSIX changes
landed between the tested candidate and integration. In the new case the
primary store returned EIO after the exact backup became durable. The live
export rejected the next write; cold ublk replay recovered the surviving
intent, preserved the hole and snapshot, and wrote again. The failed write
was not acknowledged; recovery of its durable copy is allowed. Outer log
SHA-256 `0cad8ef825670b7b9ced8b423704d2f98347cfe58a39b17b3b8fb4f8cdb449ed`.
The local-root proof suite passed with Coq 8.20.1 via the guest's Stdlib
namespace shim (not the pinned Rocq run); log SHA-256
`ab2b0a9baa3f0252b49ad841a43883f5ba31b207de7b6e10d8ffb570b8d123db`.

Next: verify checkpoint capacity and ordered data projection under native
writer custody before enabling writes. One intent currently writes two
8 KiB copies per 4 KiB request before checkpointing. Sharing the receipt
removes no standalone flush and is not evidence of OpenZFS parity.

### M3/M7: reserve the indexed native block checkpoint footprint

Landed in `6e4f25a03`. A shape-preserving overwrite reserves its
changed data frames, distinct index pages and three new metadata frames
before storing anything. The reservation does not extend into a retained
root or backup label. Append-only flat behavior and the replayable write
refusal are unchanged.

The native Linux block test left exactly six append frames. A direct
write spanning two leaves needed seven frames, returned `ENOSPC` and
left the entire member unchanged. The same open writer published a
six-frame overwrite with a shared leaf. After SIGKILL of the guest,
userspace recovery and a fresh native block attach verified all 256
logical sectors, including holes, at the exact acknowledged root. The
Linux 7.0.0-44 KVM run also passed six replayable ublk cuts, the
replayable native read handoff, and both flat/native append-only cases.
The local-root verifier passed under Coq 8.20.1 with the `Stdlib`
namespace translated in scratch (not the pinned release verifier).

The matched OpenZFS rerun on `d362f1e79` used 48 synchronized 4 KiB
writes, with all logical sectors verified in both arms. Clean medians
were 0.323 vs 5.830 MiB/s and 12.284 vs 0.743 ms p95. Cut medians were
0.324 vs 5.516 MiB/s and 12.265 vs 0.725 ms p95. The timed interval
wrote 5,384 sectors and issued 241 backing flushes on TideFS, versus
1,240–1,280 sectors and 51–52 flushes on the zvol. The later clean
checkpoint added 56/2 and 80/2 sectors/flushes respectively. Some trial
spreads exceeded 5%; this is a confirmed bottleneck, not an accepted
performance row or an installed release test.

Next: bind the reservation to the pending replayable batch, implement
same-member checkpoint publication and recovery, and remeasure the
write and checkpoint intervals. Do not elide the standalone flush that
reports backing-device errors.

### M3/M7: share replayable checkpoint sealing under held member custody

Landed in `80ad1b411`. The live replayable writer and root-only
publisher now use one bounded seal receipt: store the whole backup redo
package, store the exact primary header, stabilize the member, and read
back both. Kernel callers can supply scratch without an on-stack package.
The on-disk selector, allocator, and native write refusal are unchanged.

With Linux 7.0.0-44 KVM, a real ublk write returned `EIO` when the primary
store failed after the full backup was durable. A second write failed
without trying the primary again. After SIGKILL, cold recovery selected
the exact successor from its sole complete backup, verified both new
sectors, preserved the snapshot and untouched hole, and accepted new
writes. Both incomplete-backup variants still selected the prior root
and replayed only its pending intents. All seven replayable ublk cuts,
the native read handoff, the native tight-suffix cut, and both append-only
smokes passed on archived `aa150f90b`. `RedoSeal` and the local-root
check passed with Coq 8.20.1 (scratch namespace translation).

Native writeback still needs a custody-bound ordered batch and a real
checkpoint path using this receipt; no new performance claim follows
from sharing the publication code.

### M3/M7: run bounded native replayable overwrites on the same member

Landed in `ffb10a5bb`. A clean, snapshot-free indexed replayable
volume on a root-owned ext4 member (up to 64 MiB) can now accept native
aligned 4 KiB shape-preserving overwrites. Each receipt reserves the full
pending checkpoint footprint, publishes both intent mirrors, stabilizes,
and independently reads them back. Native reads overlay the pending
writes in order. Window rotation verifies the pending mirror pairs,
rewrites only the affected index paths, and seals the same format as
userspace. Standalone flush still reaches the lower member. Native does
not recover a dirty member or reclaim space; use userspace for recovery.

Linux 7.0.0-44 KVM, archive `c3afbc07e`: two real cuts, one just after
the first native intent and one after a full 24-intent rotation and next
acknowledgment. Native writable and read-only admission refused the
pending member without modifying it. ublk reopened that exact member,
verified all 128 sectors including holes, wrote to another sector, and
handed the recovered member back to native read-only admission. The seven
existing replayable cuts, tight native append budget, and append-only
smokes passed. The local-root proof check and strict canonical-frame
Clippy passed on the same archive.

The matched OpenZFS cut fixture (`591b78a12`, archived
`b7d14a8cc`, same development CLI and module from the recovery run)
verified every sector after all six cuts. For the same 48 aligned
`O_DIRECT|O_DSYNC` writes and final `fdatasync`, the median was
2.319 versus 5.855 MiB/s, with p95 2.276 versus 0.710 ms. The timed
interval issued 2,872 versus 1,216–1,240 backing sectors and 123 versus
51 flushes. Throughput/p95 spread was 6.58%/13.57% for native and
7.91%/10.46% for zvol. These cuts are not a clean-checkpoint comparison;
a lower-filesystem sync does not fold the outstanding native window.
The performance gate remains unmet. Attribute the remaining backing
traffic before changing sync/error semantics, and measure a separate
end-to-end clean checkpoint that actually folds the last window.


### M3/M7: attribute native replayable backing flushes

Landed the `native-replay-trace` fixture in `144ea15ad`. On the
same 48 synchronized indexed overwrites, ftrace recorded 48 intent-pair
barriers, one window seal, 48 block flushes during the writes, and the final
block `fdatasync`. The 98 ext4 sync calls produced 123 backing flushes,
matching diskstats: 72 in intent intervals (24 journal commits), two in the
seal interval (one commit), and one per block flush with no journal commit.
The append-only control also reconciled (241 backing flushes). Both arms
verified all sectors and holes. This uses the tested development binaries
on Linux 7.0.0-44 KVM, archive `834f21808`; traced time is not throughput.

The standalone barrier is not redundant by contract: it must still surface
lower errors. Check whether intent intervals can avoid journal transactions
without removing a barrier or changing selection. Keep the final window's
real clean checkpoint distinct from a lower filesystem sync.

### M3/M7: initialize file-backed replayable intent windows at create

Landed in `11aa0f9c8`. New replayable singleton file members
materialize the two intent banks per mirror as zero bytes before publishing
labels. This allocates 768 KiB of data at creation instead of on first use.
There is no wire change, in-place migration, or relaxation of a barrier.

Linux 7.0.0-44 KVM, archive `241528783`: two native replay cut cases,
seven ublk replay/uncertainty cuts, tight append budget and append-only
smokes passed. The local-root proof suite and touched library tests passed.
The trace found zero intent-related ext4 commits (was 24) and one seal
commit, with every TideFS barrier still present. All six matched cut runs
verified every sector. Native now issued 1,720 backing sectors and 99
flushes versus OpenZFS at 1,240–1,280 sectors and 51–52 flushes per run.
Median native throughput and p95 were 4.172 MiB/s and 0.839 ms versus
5.696 MiB/s and 0.716 ms. Native throughput/p95 spread was 3.50%/25.92%;
zvol spread was 8.74%/9.89%. Matched log SHA-256:
`3d6fc7221de1a095334e2a6ee04d9cd6e28e127aa8e50d9df8df735626e46aa5`.

Still below the performance gate; this is neither a packaged result nor
physical-power evidence. The matched clean run still needs to fold and
verify the final outstanding window without redefining a block flush.

### M3/M7: measure clean handoff of the final native intent window

Landed in `4082e2e22`. `--compare-zvol --replayable --checkpoint-after-ack`
requires the pending-window refusal after native unload, times the existing
ublk handoff, graceful stop and ext4 sync, then checks the exact clean root
and every sector from a new boot through native read-only admission. The
zvol arm times `zpool sync` plus ext4 sync, then exports and cold imports.
The elapsed times describe these workflows, not isolated seal costs. No
service, format or flush semantics changed.

Linux 7.0.0-44 KVM archive `9267421ca`: three matched clean pairs and
three VM-loss pairs all verified the full volume. Native clean write
throughput/p95 were 4.156 MiB/s and 0.811 ms versus 5.847 MiB/s and
0.691 ms. The separately timed handoff took 180.772 ms median and wrote
280 backing sectors with 6 flushes; zvol took 7.514 ms and wrote 80
sectors with 2 flushes. In the cut arms, native throughput/p95 were
4.269 MiB/s and 0.752 ms versus 5.796 MiB/s and 0.767 ms. Combined log
SHA-256 `a706c0f5e582d555bd90e5063315bb1ccabe93452744a7a2fac7c128e8f6d5e2`.
The throughput gate still fails. This is not physical-power evidence.

### M3/M7: run the bounded native replay workload from the installed package

Locked archive `b7d24338f` built the default Nix package and both native
modules, and installed `tidefsctl` into a fresh profile. With the pinned
Linux 7.0.0 kernel and packaged block module, the installed CLI passed
both directions of basic ublk/native handoff and two native replay cuts,
after the first acknowledgment and after window rotation. The cold boots
refused native admission before ublk replay and verified the exact data
and holes afterward. The built-in ublk fixture support is in
`da3d00d3d`; it changes no product behavior.

The matched benchmark used that same installed CLI, with both arms on
Ubuntu 7.0.0-44 KVM and the TideFS module built from the same archive for
that kernel. All twelve clean/cut arms verified the full volume. Cut
throughput/p95 were 4.218 MiB/s / 0.758 ms for TideFS versus 5.760 MiB/s /
0.751 ms for zvol. Clean handoff and sync were 145.315 ms and 8.073 ms
median, respectively. TideFS still used 1,720 backing sectors and 99
flushes per write interval. Log SHA-256:
`95aa04e90bedac61494f221b9e4c879a2518386e88c38a55fc08c054ba7a154f`.
The throughput gate still fails. This package check does not exercise all
carriers and is not physical-power evidence.

### M3/M7: fold the replayable window under the quiesced native owner

`tidefsctl block checkpoint-native` folds the verified window under its
native owner. Stop writers and keep them stopped until unload. The
privileged exclusive open is not a fence against a new raw writer. A
normal flush still does not fold the window. An unclean unload still uses
ublk for recovery.

The archived `c2ccf06c0` product build used Ubuntu `7.0.0-44-generic`,
KVM, and the same 48 aligned durable 4 KiB writes on each side. All six
clean arms reopened with all 2,048 blocks exact; native reopens also
required the exact returned clean root. The final checkpoint plus lower
filesystem sync took **22.583 ms, 256 sectors, 4 flushes** median, versus
the earlier **180.772 ms, 280 sectors, 6 flushes** through ublk. The older
path includes ublk startup and shutdown; this measures the clean workflow,
not isolated seal latency. OpenZFS took **7.972 ms, 80 sectors, 2 flushes**
in the new comparison. All six cut arms also recovered every block.
Matched throughput and p95: clean native **4.1856 MiB/s, 0.756 ms** versus
zvol **5.3665 MiB/s, 0.773 ms**; cut native **4.2885 MiB/s, 0.759 ms**
versus zvol **5.7450 MiB/s, 0.753 ms**. Throughput still fails the gate.
This run is not installed-package, physical-power or FPGA acceptance.

A nonexclusive checkpoint was refused. Failing lower virtual-device
writes during the checkpoint returned `EIO` and fenced the native writer.
After SIGKILL and a fresh boot, read-only status required intent replay,
and ublk replayed the same media with all 2,048 blocks exact. The separate
standalone flush fault failed and remained fenced after lower service was
restored. Both fault profiles passed with the final fixture; it preserves
kernel errors in dmesg so they cannot split exact console markers. The
local-root proof and 15 CLI authorization checks passed. Matched log
SHA-256 `e008baedad14861ec5d07b76e1cc541b769f87dd462cc49041903f7c97b01485`
(includes the original standalone fault marker splice); final fault log
SHA-256 `65034b659868f4e7335670c8e048ca437843ce323d521bf05772e80da16c2727`.

### M3/M7: isolate Linux direct-write post-FUA flush cost

On Ubuntu `7.0.0-44-generic` in KVM, both `pwrite` and serialized Linux
AIO on `O_DIRECT | O_DSYNC` submitted 48 writes with FUA to the native
export. Both traced 48 intent-pair barriers and one window seal. Only
`pwrite` also submitted 48 post-write flushes. In both paths the explicit
final `fdatasync` submitted one standalone flush that reached the backing
block device. Counts reconciled with diskstats: 99 total backing flushes
for `pwrite`, 51 for AIO. This reproduces the redundant flush addressed
upstream by Linux commit `bec7d36a6514153ded6ffe1323ab14912ced42df`;
this commit neither backports that change nor changes TideFS durability.

The untraced run used the same archived product binaries (`a2afc547f`)
for both submitters. Three fresh images per arm and submitter all recovered
all 2,048 blocks after a VM cut:

| Submitter | Native median MiB/s / p95 ms | OpenZFS median MiB/s / p95 ms |
| --- | ---: | ---: |
| `pwrite` | 4.1969 / 0.771 | 5.8817 / 0.739 |
| Linux AIO, one request in flight | 4.6782 / 0.658 | 6.0523 / 0.745 |

AIO removed the flush-count gap (51 each), not the throughput gap. Both
submitters recorded 1,720 native backing sectors versus 1,240 for zvol.
AIO throughput spread was 3.22% for native and 13.29% for zvol; the short
trials do not support a parity or durable-tail performance claim. Preserve
standalone flush error handling, and target the remaining publication work
rather than treating a kernel-only fix as sufficient. This is not a
physical power cut or installed-release benchmark.

Trace log SHA-256 `6d3550ae0b0725f8bb0f822ed1b4fdcb72859f709c89424d36b451351c90cf9b`.
Untraced log SHA-256 `4b842b8440b94787328aaf5a8b9058ec57fa4d9a37e4ba017307c35a3a630b33`.

### M3/M7: separate native intent I/O from verification cost

With the same 48 serialized AIO writes on Linux `7.0.0-44-generic`, a
scratch instrumented native module spent 38.329 ms in the write worker:
19.691 ms in pair publication (18.893 ms in the lower sync calls),
14.207 ms in the one window rotation (2.181 ms in its lower sync),
3.901 ms in shape validation and 0.422 ms encoding receipts. Rotation
issued 1,593 lower-file reads (1.335 ms in the lower read calls), including
two graph inspections. These are inclusive, traced times, not throughput.
All 5,197 trace entries were retained, 51 backing flushes reconciled,
and the real native export returned all 2,048 expected blocks. The normal
trace parser rejected the instrumented symbol naming; attribution used
balanced worker/phase spans and separately counted lower flush events.
Scratch console SHA-256 `af6036a7c97b7a1a942a0c5b1eefa7152077ed2edd5ea529ac6a15c0b408b863`.

Do not ship the rotation digest cache. A prototype retained full 4 KiB
inputs and reused a BLAKE3 result only after comparing freshly read bytes;
it left both graph inspections, both intent copies and all barriers in
place. The closed `SharedFrame` prototype lemmas and the focused byte
comparison test passed. Clean reopen, VM cuts, checkpoint `EIO`/fencing
with ublk replay, and standalone flush `EIO`/fencing all passed.

Six interleaved clean pairs (control `f09672019`, prototype `5c05dcd44`,
same CLI and kernel) recovered the same digest and all 2,048 blocks every
time. Median foreground throughput moved from 4.688 to 4.952 MiB/s and
end-to-end native checkpoint from 23.093 to 21.465 ms. The prototype cost
about 2 MiB per replayable writer and still missed OpenZFS: 5.066 versus
6.138 MiB/s in the cut arms, and 22.034 versus 7.925 ms for clean
checkpoint. It did not reduce backing sectors or flushes. Preserve the
existing validation and spend the memory budget elsewhere; separate the
predicted graph work from post-publication readback before replacing it.
These are short nested-VM samples, not release acceptance.

Paired log SHA-256 `4cfb7c73070bb391e167c6df6656a1402cc860ab3241e5424ab171a7eea54858`.
Clean, cut and fault log SHA-256 `9254367108ffb151594a3e38e09b8b0686859f22bc247924bd93de51c707c8f5`.

### M3/M7: reduce scalar kernel digest work during verification

Do not land the fixed-round scalar BLAKE3 prototype. The proof checked
that each round receives the same ordered words as the previous shuffle;
the build checked those schedules against Rust and matched the pinned
userspace digest for boundary lengths, streaming and key derivation.
Linux `7.0.0-44-generic` KVM reopened the FUSE member in native VFS and
refused selected and unselected corruption. Native block refused retained
corruption, fenced on injected checkpoint and standalone flush failures,
and recovered acknowledged bytes via ublk. All six matched OpenZFS cut
arms recovered all 2,048 blocks.

Six interleaved clean pairs (`f41b8594f` control; `035330305` prototype,
same CLI and kernel) reopened at the same digest and verified every block.
Median throughput was 4.825 vs. 4.890 MiB/s, p95 was 0.657 vs. 0.691 ms,
and final checkpoint was 22.988 vs. 22.099 ms (control vs. prototype).
Native block module `.text` grew by 2,384 bytes. The cut comparison still
missed OpenZFS at 4.851 vs. 6.092 MiB/s, with the same 51 backing flushes
and 1,720 vs. 1,240 backing sectors. The measured gain does not justify
expanding the shared compressor. These short development runs do not
qualify the packaged kernel or the release.

Paired log SHA-256 `f80edceae808d198d5c92d44184fc9cf1c4d33b369d79023a2dfdce8c9b91389`.
Carrier log SHA-256 `d4b7364f6fdd9bc36ceac01503d3e5ca5c751df26310b57208f97618604ec667`.

### M5: integrate clustered vhost-user-blk on master

`block cluster-guest` uses the canonical voter-owned Pool and the same
receipt-backed write queue as clustered ublk; the holder opens no Pool media.
The default Nix package built from `edc730a28cb74cad5148dd9e64277bb905db05cb`
installed into a fresh profile (CLI SHA-256
`f2975cdca74eb474367f44c8d65d04d151dfdd039d8225a88b800af3127b0866`).
`validation/guest-block/cluster.py` exercised three real loopback voter
processes, each with its own member, and two Linux 6.8.0-31 ARM64 VMMs.
A real guest wrote and flushed before and after the elected voter was killed.
The guest recovered both exact 4 KiB blocks and an unwritten hole after driver
unbind/rebind. A second holder and clean VMM recovered the same bytes after
committed return (indices 7 and 10). With confirmation withheld, no successor
socket appeared and the old grant stayed live. Rocq checked all 29 queue
assumption reports, including settled flush, fault retention and fencing.

This is scoped to one aligned 4 KiB operation at a time and requires trusted
supervisor confirmation that the old VM and all consumers are fenced. It does
not cover a guest write lost between quorum commit and reply, a minority cut,
independent voter kernels, another carrier receiving the guest's data, or
matched performance. The packaged revision predates the landing rebase; the
carrier and runner were unchanged by that rebase, but this is not one
cumulative release candidate.

### M5: clustered guest block on independent voter kernels

`validation/guest-block/cluster-nodes.py` passed twice on the installed
`b64d642273798fe33a21bc8dfb96762ba6d2b2f9` Nix package (CLI SHA-256
`340394b2335067ef0f4f4ff6b7751cc78e0a88f363a46d088cd1974d4cd4d735`).
The fixture ran three independent Linux 7.0.0 voter kernels, each with its
own journal and canonical member, and Linux 6.8.0-31 ARM64 guest kernels.
The first guest flushed on either side of the elected voter's whole-VM
kill, then read the exact two pages and hole after driver rebind. A fresh
holder and guest verified those bytes after the failed voter reopened.

With only one voter reachable, a direct write returned `EIO` without a
successful data completion. The faulted holder removed its socket and did
not return the grant. After all three voters restarted on their original
media, a confirmed majority refused a new authenticated writer with
`writer grant busy`; a transport failure or stale activation cannot pass
that assertion. Run-log SHA-256:
`86f3e7e82de0a469004aaca95303bdf09077ccb4817f4529ea85701c7e322958`,
`80cac91b097ba7f01e3780d96a75ea35c891cb34318c71367f3a6aba241ec890`.
The same package also passed after rebasing the runner to include the
independent ublk fixture changes at `1347ff46e`:
`0817477e0f4a0df2d3164e36146b065a47c9e58b58e047bbf87ef1fe1caa347d`.

This covers VM cuts and the minority's observable failure, not a physical
power cut. Lost reply after commit and recovering the unresolved guest
writer's grant for a new attachment remain open. No ublk or storage behavior
changed. The minority drill does not inspect the failed range after recovery.

### M5: recover a lost clustered guest block write reply

On the installed `3deb3c589` package identified in the handoff run below,
`cluster-nodes.py --receipt-cut --cut-receipt-leader --host-ublk` passed
twice. The fixture waited for the full second write reply, killed the
serving voter's VM, and only then released the reply loss to the holder.
Its trace recorded a completed receipt exchange with a surviving voter.
The original guest completed the write and flush with exactly two data
submissions across both guest writes. After the other voters were cut
and all three reopened on the original media, a separate ublk host read
both pages and the hole, wrote and synced a third page, and returned its
grant. A fresh guest verified all three pages and the hole. The lost-reply
control without an early leader kill also passed.

The fixture checks the history covered by
`CommittedWrite.saved_result_survives_retry` and
`ClusterWriter.flush_requires_settled`; it does not change product code.
This cut is after the complete reply reaches the relay, not before the
voter forms its reply, and does not resolve a faulted minority grant.

Combined run-log SHA-256:
`fdf07078210c3e299a69263ca97055e42287415a958b161ee6295f81cac47e53`,
`fce97191c48aae4553fd7120a57b1233f77b033d762e85e23968e7d419d2c84d`.
Control run-log SHA-256:
`a0dcc8439167653768640759b79e2cc079f21769f73c7cebddeff67e8885e066`.

**Earlier lost-reply run.**

`validation/guest-block/cluster-nodes.py --receipt-cut` passed twice using the
installed Nix package from `57d2f544dc00c94ee8e364d41990e5743b9894c7`
(CLI SHA-256 `43b4499b4fc6963bededb78b5e084dbd07109c7eb5c783108b98f824e581b989`).
The relay withheld the 245-byte encrypted reply after sending the second
write to the elected voter. The Linux guest completed the write and flush
via an authenticated receipt lookup, with exactly two write submissions
across the two guest writes. The old guest exited and its grant return
committed before all three voter VMs were cut. On their original media the
newly booted majority served both exact 4 KiB pages and the hole to a fresh
guest. The default leader-cut and minority gate also passed with this package.
Receipt run-log SHA-256:
`f0e10ae6873a3b540a1dde4b0688f403a82085f3c50b3844910f6deca22c240f`,
`ab0d32a4505e0f6ce82b7220ca1e0709d3aed6716698f7437f046738b3b54d40`.

This checks losing a reply from a still-running leader, not the combined
cut during an ambiguous request. It does not show that an already faulted
holder's unresolved grant can be recovered. The package source predates the
runner and is not cumulative M1–M7 evidence.

### M5: installed snapshot-admission candidate on clustered guest block

The installed `b9788312d5f1c6ee0d1203ece2cc0488050198d7` candidate passed two histories
with the fixture from `02b4d4a6948e5cae3f95979b5d67596e304a7ea9`, three Linux 7.0.0 voter VMs,
and an ARM64 guest:

- The relay withheld the complete second write reply and killed its
  voter before exposing the loss. The guest completed the write and
  flush after a receipt lookup, with exactly two write submissions total.
  After all voters reopened their original media, a separate host read
  both guest pages and the hole through ublk, wrote and synced a third
  page, then detached after committed grant return. A fresh guest read
  all three pages and the unchanged hole.
- A separate run synced writes across a leader cut and reread both pages
  and the hole after driver rebind and from a fresh guest. A direct write
  with one reachable voter returned `EIO`. The healed majority retained
  the faulted grant and refused a replacement writer.

| Artifact | SHA-256 |
| --- | --- |
| Input manifest | `96181c9ffd761ee7140b9082bfda83992b05b8f74327c57109c36968d426cebc` |
| Leader cut and handback log | `c02d8a95b6a30ea8dfa2d3b4e73fec0ec05062fa567aa457da08076dbd28ac8c` |
| Minority refusal log | `ff82334294ee26c0904b84a4725dde7f431604985a153700d87d82e1b1fd40bf` |

The first cut follows reply formation at the voter. The minority run
checks refusal and retained custody, not return of the faulted grant or
readback of its failed range. The VMs share a physical host; this does
not cover physical fencing or sustained clustered ublk load.

### M5: clustered guest block on the installed host-handoff package

Installed `598684abd0773b4a650c16e15181009df7646042` passed both rows in
`validation/guest-block/cluster-nodes.py`. The ARM64 Linux guest used
vhost-user-blk. Three separate Linux 7.0.0 voter VMs held the volume.

The first row acknowledged a write and flush on either side of the leader
VM kill. A driver rebind and a fresh guest read both exact pages and the
zero hole. The harness then isolated two voter links before a direct
write. The write returned `EIO`; after all voters rebooted, the new holder
was refused because the original grant was still busy. The row did not
resolve that grant or inspect the failed range after the partition.

The second row withheld the entire second write reply and killed its
leader VM before reporting the lost reply. The holder completed the
write and flush through a receipt lookup. The relay counted exactly two
write submissions total. After the grant returned and all voters cold
booted, a separate Linux ublk VM read both pages and the hole, wrote and
synced a third page, and detached after committed grant return. A fresh
ARM64 guest read all three exact pages and the hole. The voter VMs shared
one physical host; this is not physical failure-domain or performance
acceptance.

| Artifact (`clustered-guest-block-packaged.1oXScY`) | SHA-256 |
| --- | --- |
| Installed `tidefsctl` | `2e2da143f8042a4f769956e56ecdba926670cffbdaf5ee33c89fc6c47e172c33` |
| Two-row gate log | `14607d7ec34ef45b456579718f079bc045ecd4f0cf3cfcd9ec19d064e6801aca` |
| Gate input list | `1ae6c948ff87a09cb00ae3c9fa66feb156dc5b975eb32f8d671350d025d86dc3` |
| Console and trace manifest | `87b7ee1970e40b2f4e4148c348b45b273eb887518b1bbbc4f4c34fd2cb794c07` |

### M5: clustered guest block and host ublk handoff

The locked Nix package at `3deb3c5895418bd8cd444bdca9d01c9ef92d3c72`
installed into a fresh profile and passed the selected M2–M4 recovery and
handback histories listed above on Linux 7.0.0. The very same installed CLI
then passed these two M5 histories on three independent Linux 7.0.0 voter
kernels, each with its own journal and copy of the canonical member:

- **Lost reply and handback:** `cluster-nodes.py --receipt-cut --host-ublk`
  withheld the complete 245-byte reply to the second guest write. The
  guest completed write and flush after a receipt lookup; the relay saw
  two write submissions total. After the grant returned, all three voter
  VMs were killed and reopened on their original media. A disjoint Linux
  host with no member disks read both pages and the hole through ublk,
  wrote and synced a third page, and returned its grant at index 10. A
  fresh ARM64 guest verified all three pages and the unchanged hole before
  returning at index 13. The history passed twice with fresh media.
- **Leader loss and minority:** the guest flushed on each side of the
  elected voter's VM kill and verified both pages and the hole after driver
  rebind. A new guest verified those bytes. When only one voter remained
  reachable, a direct write returned `EIO`. The healed majority still
  retained that faulted grant and refused to attach another writer.

The local-root, guest queue, block transport and cluster delegation
checks passed on the same source. The minority run establishes refusal
and retained custody, not recovery of that faulted grant or readback of
its failed range. The lost-reply and leader-kill tests were separate,
not an ambiguous write interrupted by killing the leader. This is not
clustered POSIX or native carrier qualification, matched performance,
physical power, or board acceptance.

| Tested artifact or output | SHA-256 |
| --- | --- |
| Installed `tidefsctl` | `b48f8674188abc7a940f569a3de4901f693638c2da1ed58f38437d37dddc8e57` |
| Nix build output JSON | `1815e20bb8df2fdcbaf57c97c195d09f61cecc59c47c224fa9483f023e28d7b6` |
| M2–M4 main VM log | `9e6aee2b7df91a7e01dfcfc4099d6b1070091435f95001aea82a3504e86ac9b3` |
| M2–M4 follow-up log | `40fdbab9418b72044b94b4de18f8709d6da070eea9210f048d49205e4e0f649b` |
| M5 handback log | `0124753ee327df9704758b1454b5bf548b3adfee575fbc6a4d93e3a868ff8012` |
| M5 minority log | `030148134275d8dbde88e73ecff3c769241b026469af01c3326a4c9fe422efea` |
| Shared M5 input checksums | `54df2cbe9bda0403f61204e4a83910c14ee908434daf1c8515add4df9f031e34` |
| M5 proof log | `0d1332e41165248fcc21d99ccba04a5102ed820ba0cef055e484cf6f9ca77dfc` |

**Earlier installed round trip.**

`validation/guest-block/cluster-nodes.py --receipt-cut --host-ublk` passed
twice on the installed Nix package from
`7a3d82c79e826b5c2cdefcb8fa30c2590b03fc33` (CLI SHA-256
`012a035ea8222e04dd4419d244da923921e961fb56043d9271efc153c5cca99a`).
The first ARM64 guest flushed two exact pages, including the write with a
lost reply, and returned its grant. All three Linux 7.0.0 voter VMs were
killed and rebooted on their original media. A separate Linux 7.0.0 host
with no member disks read both pages and the hole through `/dev/ublkb0`.
The host used direct I/O to write a third page and successfully called
`fsync` on the write-through ublk device. It removed the Linux device and
returned the grant at committed index 10. A new ARM64 guest read all three
pages and the unchanged hole before its return at index 13.

Run-log SHA-256:
`8b3b386725c04983032462dceffef1283860010fa2ee01e1cbbfe3b03d9ba3b0`,
`c9843755a19df3b8fa38e806166e67620a1b4e74374cc7ed8b39c400417bbb1a`.
The round trip also passed after rebasing the runner to include `9e77dade0`:
`dc4eabdb2ffc3b1e0fc942c215bfa9e07697086b536a99a356e14dc9f3b5741b`.
The default leader-cut and minority gate also passed with this package.
The fixture does not test a ublk host cut during the third write, a native
block handoff, or matched performance. Product code is unchanged and the
package source predates the runner; this is not cumulative M1–M7 evidence.

### Clustered block: durable recovery and write cost

The voter now owns the labelled Pool in data mode. Its journal and authenticated
peer stream bind the seed and volume geometry; control-only peers cannot join
that domain. Reopen verifies the selected Pool data and compares the applied
records against the committed log before starting Raft. Over TLS, two voters
recovered the same 64 MiB volume and exact historical write result from opposite
Pool publication cuts. A third, with identical data and a different operation
digest in the same slot, was refused without changing its journal. The Linux
CLI likewise refused both corrupt data and a Pool record ahead of its journal.
These checks use private file members. Replay scans the retained history.
The installed voter can serve holder RPC with a dedicated pinned certificate
and an explicit writer roster. A canonical writer acquisition checks the
exact genesis and capacity before it can request a grant. The 64 MiB TLS
readback covers an applied block above 8 MiB, the final hole and refusal past
end of volume. The installed CLI test also checks that a mismatched holder
service key cannot create a journal.

The full CLI now routes the clustered attach to the voter quorum and refuses
local devices or the owner-lease path. A disposable Linux kernel ran the two
holder processes through the managed socket and real ublk. A competing holder
was refused with one disk already present. The old writer wrote eight blocks
and flushed, stopped cleanly, and returned its grant. After all three voter
processes restarted, the successor read exact data including the last block
of the 64 MiB volume, read an untouched hole, and refused an out-of-range
request. This is a process restart on private file members, not a cut of three
voter machines. Use the full default package for the clustered gate, not
`tidefsUblkRuntime`, the inline fixture or Pool lease.

The [machine-cut test](../validation/clustered-ublk-cut/README.md) passed on
Linux `7.0.0-44-generic` with the Cargo-built `342e74e92` CLI (SHA-256
`6946f793291829e85b1b4ea5621dc85e4e50909c1fe32b88020e4999b6b5971a`).
The holder wrote 1,024 distinct 4 KiB blocks and flushed in 146.691 s, read
all 1,024 in 15.869 s, and returned its grant. All three live QEMU voters
were killed without guest shutdown. The first voter reopened its retained
journal and Pool but could not serve a new writer alone. After all voters
reopened, a separately enrolled holder on a fresh VM checked every byte in
15.236 s, the final hole and the bounds refusal, then returned its grant.
This run used one 1,536 MiB member per voter for a 64 MiB volume. With
192 MiB members, the CLI failed the 184th write before the cut and each
member had allocated roughly 186 MiB. The append path stores a full 1 MiB
chunk per write; the larger test members do not fix that amplification.
The matched OpenZFS performance comparison remains open.

The default Nix package from `5670024d061b0f50c433de0ce17cd55b0b819aea`
installed into a clean profile as `tidefsctl 0.421.0`. The CLI SHA-256 was
`0258242dd2b3da693764acde178f9b389cdddf47e8bce0bda03d0bd67739e059`.
The same 1,024-block machine-cut test passed with the installed binary:
47.761 s to write and flush, 5.903 s to verify before the cut and 5.953 s to
verify after all three voters reopened. The single returning voter could
not grant an attachment. The [local cut](../validation/power-cut/README.md)
also passed with that executable: FUSE rename and ublk flush recovered after
abrupt stops and torn root writes, and the corrupt frame was refused.
Console SHA-256: clustered
`36c19e8824921bc2b631f9cf4175c283c0c617c74f78f03adaee13dac3eb10aa`;
local `37b27963c1be9ebca8187eace9b85eec63914b9859a8a5f584868c8b8377c89f`.
On the same clean source revision, Verus checked the production rotation
predicate; Coq checked the production write, batch, receipt and software
Join correspondence. The Kôika/Rust/RTL frame tests passed, including 24
clocked complete-frame hashes and the file-backed receipt replay. Proof log
SHA-256: `14d2d6f177f181ba4d97ab5423ebf428979be0c4057ff60991e9bea0ba514e0b`.
These checks cover this package and the named VM histories only. They do
not qualify lost replies with this installed CLI, the remaining carrier
matrix, physical power loss or the board.

A voter can now check an existing ordinary Pool volume before opening its
journal. The CLI test accepted a populated 64 MiB volume at the expected
root, refused a wrong root before creating a journal, then refused restart
after corruption of a reachable chunk without rewriting the voter image.
This is local seed verification, not replication. Next, bind acknowledged
write operands and ordered apply to that same durable volume map, then route
the installed holder through the resulting quorum.

The default Nix install at `d1bc40f6d` created an ordinary 64 MiB volume on a
disposable loop member. `block attach --cluster` still required the separate
Pool-lease authority address, node credential and trusted identity; it had no
route to the installed voters. This is the first missing product step, before
the 1,024-block clustered workload can run. When implementing apply, publish
the canonical volume root and the exact applied-log binding together. On
reopen, reject a binding that does not match the retained committed prefix;
never advance the root a second time for an already-applied write. Test cuts
before and after publication and an exact retry before qualifying readback.

**Taken — session nine:** reduce durable clustered 4 KiB write cost in the
canonical voter journal. On the existing `--state-dir` ext4 carrier, put the
checksummed boundary and entries on one file descriptor. Check the exact
named prefix on open; a torn boundary or mismatched prefix must fence, not
fall back to an older vote. Retain the separate durable commit cut and the
named control-only CLI, with no reader for the replaced development format.
Own only the voter journal, its tests, and its operator description; do not
change Pool publication, holder RPCs, or network timing. `991f4cd1` already
declares the delegated Linux queue write-through. The Linux ublk test saw
no redundant kernel flush and still verified exact handoff and refusal to
release while a consumer could expose old data.

The one-file ext4 prototype `47c097548cbc` passed focused storage and
quorum tests, then four installed Linux rows: all 1,024 blocks recovered
over RXE after the three voter kernels were killed; the leader killed
before its write reply left two total submissions and one receipt lookup;
lost return replies and lost issuance still gave the exact data to the
successor. Console archive SHA-256
`c14bbf3ae503113580eb0a031c36276654abc6630f2439160b904ec7e39f5edc`.
All six matched trials verified exact bytes. Median TideFS throughput and
trial p95 were 0.086351 MiB/s and 57.669 ms versus 2.214538 MiB/s and
2.432 ms for OpenZFS. Comparison SHA-256
`1973bdbaab4a36ce001644fe075dec3b196e4bd5b4211f7391b8efd2d2b91a46`.
Do not ship this format as tested: one sync makes both writes durable
only after it returns. A cut before then can leave a torn boundary or a
valid boundary over absent records. The prototype correctly fences in
both cases, but cannot always reopen the voter after an ordinary kernel
interruption. The installed cuts did not exercise that storage ordering.

**Taken — session nine, clustered canonical apply:** measure and reduce
per-object persistence on the installed 4 KiB voter apply path by preparing
the changed immutable volume graph, its root and the exact Raft apply receipt
together before selecting the new root and receipt head. Preserve Data
admission, content and receipt formats, and the final acknowledgement barrier.
Own only the replicated volume caller in `tidefs-pool-runtime` and its
clustered tests. Reuse the shared Pool prepare API; do not change raw member
checkpoint or selector machinery, ordinary named-volume publication, or
the voter journal in this slice. Compare against its exact installed parent.

The installed diagnostic pin `cac737faa9ad` changes only that caller and its
regression test on `5cb39a769`. The package verified all six matched trials.
Median TideFS throughput improved from 0.044815 to 0.110731 MiB/s and
median trial p95 from 130.022 to 50.795 ms. OpenZFS in the candidate run
reached 1.115433 MiB/s and 6.306 ms; the gap remains about 10× in throughput
and 8× in latency. Comparison log SHA-256
`a237a9c69dba4c5ee18afdf80d8646151b5407eeec4c8aafda7956643eb17cfa`.

That executable recovered all 1,024 blocks over RXE after the three voter
kernels were killed, passed the interrupted write-reply case with two
submissions and one receipt lookup, and passed separate 800-block orderly
handoff and lost-issuance rows with exact I/O from the distinct successor.
The focused tests refused a conflicting immutable key and recovered one
exact apply receipt after an uncertain final publication. The 800-block
rows did not reproduce or explain the earlier healthy EIO. Kernel console
archive SHA-256
`7dba2e5a516a6578a0476b49b7ab2fce53484feea465b6c59a1c01efc698f4cd`.

A separate instrumented 128-block ublk pair recorded 14,610 → 1,938 Pool
member sync calls across three voters, including startup and drain (about
38 → 5 per write per voter). The journal stayed at 400 entry syncs plus
1,603 boundary file/directory syncs across the three voters. Leader sync
time in the candidate was 0.874 s on the Pool member and 1.278 s on the
journal. Successful allocation and resize requests across the writer and
voters fell from 636,163 to 546,112 and from 218.5 to 198.4 MB requested.
This diagnostic does not count all copies or qualify other write shapes
and failure paths. Profile summary SHA-256
`ccb9c63d004e1ffb0df19d9e80f9a1778e232c3e66457b4501a85f3276c783a6`.

The ordinary canonical Pool apply path at `30f660e5` adds a larger cost than
the journal alone. A release-profile test drove serial 4 KiB writes through
three authenticated voters in one Linux process, with each voter on its own
96 MiB sparse ext4 member backing a 64 MiB volume. With no syscall tracing,
the 16- and 32-write runs took 166 and 169 ms at the median. In the traced
32-write run, the leader averaged 40.3 sync calls on the member and five on
its journal per acknowledgement. The respective syscall durations summed to
109 and 19 ms per write on that leader; this is not aggregate device service
time. Each write stores a full 1 MiB volume chunk before publishing the root
and receipt. After 32 writes (128 KiB of payload), each member had about
32.4 MiB allocated and each voter journal was 268 KiB. After a clean voter
reopen, all members independently verified every written block and the same
root. The original fixture's dense file copy hit ENOSPC on the QA host; the
profile used sparse copies without changing the product path. This measures
the TLS holder and Pool apply path, not installed ublk, a kernel-stop test,
or the matched OpenZFS gate. Journal-only tuning cannot remove the chunk
rewrite or most of these syncs. Retained `pool-publish-profile-evidence.tgz`
SHA-256 `24e72eeafcf9253e1d70a7bbbe9e3ba5b105494009e9efff47f12652f574f953`.

Candidate `fcfa7a5d` used a 64 MiB volume on five separate Linux guest
kernels. The writer returned cleanly after 1,024 distinct direct, synchronous
4 KiB writes. All three voter kernels were then killed without shutdown. A
successor on a fresh kernel checked all 1,024 blocks after the voters reopened
the same durable members. Separate runs verified cold reads over software RDMA
(RXE), refusal without a payload when the peer link was cut, and a successor
read after both readers returned. No physical RNIC was available. These are
candidate results, not release acceptance.

The installed release build (`84553b40`) passed the same write and readback
before the crash, but the successor received `EIO` on read 154 after all
three voter kernels restarted. Offline inspection recovered ext4 on copies
of all three disks and verified the committed journal and all 1,024 write
operands, including that block. A second run reproduced the read failure:
the leader could not confirm a majority and both followers deferred to it.
The old read check opened fresh authenticated voter connections within the
heartbeat deadline. A separate candidate reused connections and split log
traffic from control traffic. It still returned `EIO` on a healthy run.
After restart, a trace of that candidate showed both control lanes refusing
before sending the read's confirmation RPCs because their slots were full.
Connection reuse alone did not fix recovery. In the shorter real ublk
handoff regression, confirmation tasks targeting a stopped voter exhausted
shared credits and refused probes to the healthy follower. Credits are now
per remote voter and traffic class, and each server bounds and serializes
fresh majority checks. Healthy heartbeat and replication streams can be
reused, but no prior confirmation authorizes a new read. Voter wire protocol
`/2` requires a coordinated restart, not a rolling mixed-version upgrade.

Three four-guest development runs each verified 256 direct reads of a
committed 4 KiB block and adjacent hole on the original device after losing
the leader and before the next write. All three verified write/flush and
handoff, then refused a cold read from a lone voter. A separate disk-backed
run stopped all three voters, reopened the same disks, refused a fresh
queue with one voter and verified the committed block after restoring the
majority.

An optimized canonical candidate (`666b5c29`) reused the original failing
build's writer, journal, and 64 MiB workload, and switched to the bounded
transport from `ace68697`. It retained the distinction between an RPC
deadline and an unreachable peer (`407d3023` on `master`). A writer verified
all 1,024 blocks before returning. After killing all three voter kernels
without shutdown, a successor on a fresh kernel verified all 1,024 blocks
over Linux ublk from the same ext4-backed members. No read failed in that
run. This validates the transport changes together on the old canonical
candidate; it does not isolate a single fix or qualify the installed build.
Repeat on the integrated canonical carrier.

On Linux `7.0.0-44-generic`, installed release candidate `84553b40` and an
OpenZFS three-way mirror each verified all 1,024 blocks in three alternating
64 MiB tests. Both used the same host, ext4-backed local member files, direct
4 KiB synchronous writes at queue depth one, and a final sync. TideFS used
three voter processes and TLS over loopback; OpenZFS used a local zvol, not a
distributed reference. Throughput was 0.144/0.137/0.133 MiB/s on TideFS and
0.811/0.740/0.745 MiB/s on OpenZFS. Median-run p95 write latency was 39.2 ms
versus 17.3 ms. This misses the OpenZFS target; it does not qualify higher
queue depth. A separate diagnostic counted about three persistence calls per
write on each voter. Reduce serial persistence work without acknowledging
before quorum durability, then repeat the same test and qualify sustained
overwrites through checkpoint and space reuse.

Repeating that workload with the restart-passing transport candidate and
the shipped write-through flag (`4436f75a`, candidate) verified exact bytes
in three runs per build and three alternating OpenZFS runs. Linux completed
2,049 cache flushes per run without the flag and zero with it. Median TideFS
throughput moved from 0.208 to 0.211 MiB/s and median p95 from 27.8 to 27.2 ms,
within the spread of the write-through runs (0.198–0.213 MiB/s, 25.7–31.6 ms).
OpenZFS reached 0.918 MiB/s and 15.2 ms. The queue change removes redundant
kernel work, not the persistence bottleneck. This still misses parity and
uses the local mirror comparison above, not a distributed OpenZFS topology.

A separate canonical-journal candidate bound the boundary to an exact chain
and synced the new entries and that boundary together on one member descriptor.
The applied commit cut still requires its own sync. Linux member tests rejected
both a missing suffix and well-formed old bytes at the selected offset. In
three same-host pairs using the workload above, both sides verified all 1,024
blocks. TideFS reached 0.267/0.274/0.271 MiB/s versus OpenZFS at
1.136/1.160/1.172 MiB/s. Median-run p95 was 20.6 ms versus 9.1 ms. The candidate
still misses parity and has not landed. With the earlier voter transport on
five Linux kernels it acknowledged all 1,024 writes, then returned `EIO` on
healthy readback before the planned reboot. With the bounded transport and
write-through queue (`1ffd187d`, candidate), the successor verified all 1,024
blocks over Linux ublk after all three voter kernels were killed and reopened
the same members. Three new same-host pairs verified exact bytes; TideFS
reached 0.389/0.406/0.366 MiB/s versus OpenZFS at 1.203/1.174/1.396 MiB/s.
Median p95 was 14.4 versus 10.1 ms. The candidate still misses parity. The
kernel cut followed a clean holder return, not an interrupted append. In the
storage test, a boundary that persisted ahead of its bytes fenced the voter
instead of reopening a shorter history.

A separate five-kernel run on `1ffd187d` injected that ordering on one
voter: it withheld one 8 KiB journal record, synced the selector, and killed
the voter kernel before the sync could return to Raft. The other two voters
acknowledged the writer's original 4 KiB write. After restarting on the same
members, the damaged voter refused before listening and a successor on Linux
ublk verified the new block and an older guard. Offline inspection found the
record zeroed only on the damaged voter, whose selector still named it.
This shows one damaged voter need not stop service. It does not show that a
majority can reopen after simultaneous damage, or qualify the installed
carrier. Do not recover a damaged voter by selecting an older vote.

On the same `1ffd187d` candidate, timing the member descriptor showed about
one log-tail sync and one commit-marker sync per write on each voter. A
diagnostic substituted `fdatasync` only on that descriptor, without changing
the number or order of writes. All blocks verified in three alternating
64 MiB runs per variant, with the same local OpenZFS mirror as above:

| Variant | Throughput, MiB/s (three runs) | Median p95 write latency |
| --- | --- | --- |
| TideFS with `fsync` | 0.375 / 0.393 / 0.389 | 14.6 ms |
| TideFS with `fdatasync` | 0.483 / 0.479 / 0.493 | 11.5 ms |
| OpenZFS | 1.131 / 1.210 / 1.258 | 10.0 ms |

The commit-marker sync fell from 2.22 to 0.87 ms on average, while the
log-tail sync fell from 2.46 to 2.29 ms. The faster variant is still 2.5×
behind OpenZFS in throughput. This was an interposed syscall diagnostic,
not a product change. In a separate five-kernel run with the same
substitution, all three voters recorded at least 1,024 completed commit
syncs. After the writer returned, all three voter kernels were killed and
reopened on the same members. A fresh Linux ublk successor verified all
1,024 blocks. This did not cut an in-progress sync or interrupt host power.
Keep the commit marker durable until the canonical Pool apply path can
recover its exact committed position without it.

## xfstests formal verification

The [zero-truncate companion](../proofs/xfstests/README.md#acl-inheritance-and-zero-truncate-generic077)
found and fixed the removal of ACLs and user xattrs on zero truncate. Both
FUSE profiles preserve those attributes after sync and owner loss. The
repeat-copy space-reuse failure remains open. In a separate diagnostic on
exact default package `tidefs/tidefs@81c79e99` (Linux `7.0.0-44-generic`),
file and directory syncs separated fill, truncate-all and refill on a
256 MiB member with an independent 1 MiB guard. Strict FUSE rewrote 53 of
its 59 previously synced 4 MiB files, and `--enable-reclaim` also rewrote
53 of 59. Ext4 rewrote all 54 of its initial full files. These three arms
kept the same mount through refill and verified all accepted bytes and
file lengths after a clean export or unmount and a fresh read-only mount.
This differs from the earlier immediate-rewrite test that failed each
replacement; it does not pass pinned `generic/077`.

With `--writeback-cache`, every write to file 60 returned success (4 MiB
in total), but its first `fsync` returned `ENOSPC`, before any truncate.
After killing the owner, a fresh read-only mount recovered all 59 synced
files and the guard exactly. File 60 was absent, and the read-only mount
and export did not change the member. This was an explicit sync refusal,
not loss of acknowledged data and not a writeback refill result. Refill
and cold writeback log SHA-256, respectively:
`c4c81ed9245e0df3e93cee868e771371adfd94f26b65130edd81ff49924add77`,
`abb4ef23c8f5f649c454939024bccd6924e8f2a31f2b88e2ade5f7bbbf3bf746`.

**Taken — session five, xfstests formal verification:** inventory the pinned
upstream corpus and the actual FUSE and native row selectors. Track applicable,
conditional and foreign-filesystem rows without treating skips as passes. Map
observable success, refusal and recovery obligations to checked models; keep
carrier conformance separate. Start with the existing
[observation models](../proofs/xfstests/). This does not claim the timed
comparison, the source-tree workload, or other sessions' runtime fixes.

The pinned inventory has 1,890 registered rows, including 727 generic. The
42 current model mappings cover selected observations; the remaining rows
are unmapped, not passed or declared unsupported. See the
[whole-suite inventory](../proofs/xfstests/README.md#whole-suite-inventory).
The [working-directory model](../proofs/xfstests/README.md#working-directory-stability-generic028)
adds `generic/028`. The pinned row and a separate 129-round companion
passed on strict FUSE at `63bf9a7`; the companion requires successful
child renames and verifies that the working-directory path does not change.
It does not cover renaming the working directory or its ancestors.

The [mapped write and truncate model](../proofs/xfstests/README.md#mapped-writes-and-truncate-generic029-and-generic030)
adds `generic/029` and `030`. The extracted images matched all twelve
pinned before/after hexdumps. The exact I/O histories also matched on
writeback FUSE at `63bf9a7`, using clean export and fresh import between
the two observations in each history. Strict FUSE rejected the shared
mapping; the full scratch harness, crash recovery, and native K7 are not
qualified by the companion.

The [byte-range model](../proofs/xfstests/README.md#byte-range-histories-generic031-and-generic033)
adds `generic/031` and `033`. The extracted images matched the pin. Strict
and writeback FUSE at `63bf9a7` matched the `033` images, including every
intermediate step and clean reopen. Both refused the `031` collapses
with `EOPNOTSUPP`, leaving exact bytes and EOF unchanged. The inventory
now marks direct collapse and insert prerequisites as FUSE gaps. Full
scratch-harness and native K7 conformance stay open.

The [directory replay and held rename models](../proofs/xfstests/README.md#directory-replay-and-held-rename-targets-generic034-and-generic035)
add `generic/034` and `035`. Strict and writeback FUSE at `63bf9a7`
recovered exact names and contents after killing the owner following
acknowledged directory and file fsync, then removed the emptied directory.
The pinned `035` also passed on strict FUSE, with a stronger held-inode
and exact byte companion on both profiles. The pinned device-mapper
write-drop and native K7 tests remain open.

The [xattr replacement](../proofs/xfstests/README.md#concurrent-xattr-replacement-generic037)
and [hard-link replay](../proofs/xfstests/README.md#hard-link-deletion-replay-generic039)
models add `generic/037` and `039`. Strict and writeback FUSE at `63bf9a7`
matched 1,000 complete get/list observations per profile, and recovered
exact bytes, identity and link count after unlink, survivor-only `fsync`
and owner kill. These are companions, not the full scratch-harness or
native K7 tests.

The [many-hard-link replay model](../proofs/xfstests/README.md#replay-of-many-hard-links-generic040-and-generic041)
adds `generic/040` and `041`. Strict and writeback FUSE at `63bf9a7`
recovered exact sets of 3,002 and 3,003 names after a file-only `fsync`
and owner kill. All aliases reported the original inode and correct link
count; removing them left the original file and its bytes intact. The
pinned device-mapper write drop and native K7 remain unverified.

The [recovered range and dense file models](../proofs/xfstests/README.md#recovered-ranges-and-dense-files-generic042-through-generic045)
add `generic/042`–`045`. Mounted FUSE owner-loss companions verified no
foreign bytes in the preexisting sparse targets, exact acknowledged range
images, and 999 dense file images per row on writeback. The pinned forced
shutdown, scratch filesystem checks, and native K7 remain open. `SEEK_DATA`
and `SEEK_HOLE` observations do not qualify FIEMAP.

The [sparse growth and sync model](../proofs/xfstests/README.md#sparse-growth-and-durable-sync-generic046-through-generic049)
adds `generic/046`–`049`. Writeback FUSE recovered the exact sparse-growth
images and the 999 file-only `fsync` images. The mounted FUSE owner now
requests `FUSE_HAS_SYNCFS` when offered. On Linux `7.4.0-070400rc6-generic`,
mounted `syncfs` and global `sync` reached the owner and the exact batch
survived owner loss. Linux `7.0.0-44-generic` still returned zero without
forwarding the barrier; this fallback is not a durable `syncfs` carrier.
The full pinned `048` workload, forced shutdown, and native K7 stay open.

The [metadata and ACL recovery models](../proofs/xfstests/README.md#metadata-and-acl-recovery-generic050-through-generic055)
add `generic/050`–`055`. Strict and writeback FUSE at `acb808a` preserved
the exact 100-file manifests, all eight ACLs, and the recursive metadata
tree after acknowledged barriers and owner loss. Both profiles also
returned `EROFS` on a protected member without changing its bytes.
This covers explicit no-replay read-only import, not replay into a
read-only mount. The pinned shutdown, log inspection, repair, and native
K7 checks remain open.

The [durable data model](../proofs/xfstests/README.md#durable-bytes-after-hard-link-and-punch-edits-generic056-generic057-and-generic059)
adds `generic/056`, `057`, and `059`. On strict and writeback FUSE at
`acb808a`, the first file's acknowledged bytes and EOF survived adding a
hard link, syncing a second file, and killing the owner. Both profiles
also preserved the exact two punched ranges, EOF, and updated mutation
times after file fsync and owner loss. The pinned device-mapper fault
and native K7 checks remain open.

The [insert-range model](../proofs/xfstests/README.md#insert-range-images-and-refusals-generic058-generic060-generic061-and-generic063)
checks the logical images of `generic/058`, `060`, `061`, and `063`.
Ext4 matched all 60 success images. Strict and writeback TideFS FUSE at
`tidefs@acb808a` refused all 60 requests per profile without changing
bytes, size, inode identity, or mutation times. TideFS insert success,
FIEMAP, and the native K7 checks are not qualified by these results.

The [xattr restore model](../proofs/xfstests/README.md#extended-attribute-backup-and-restore-generic062)
for `generic/062` checks exact `user.*` and `trusted.*` values and refusals
on six inode types. The strict and writeback FUSE companion verified all
108 edits, both traversal views, and exact restore to a rebuilt tree.
The optional `security.*` variant, full pinned row, and native K7 remain
unqualified.

The [range-shift round-trip model](../proofs/xfstests/README.md#alternating-insert-and-collapse-generic064)
for `generic/064` proves the logical bytes and EOF return to their starting
values. The ext4 reference matched all 100 intermediate images and the
pinned FIEMAP count checks. Both TideFS FUSE profiles instead refused each
shift without mutation. TideFS shift success and native K7 remain open.

The [nested replay model](../proofs/xfstests/README.md#nested-hardlink-and-xattr-replay-generic065-and-generic066)
for `generic/065` and `066` checks exact hardlink graphs, payloads, and
surviving xattrs. Both FUSE profiles recovered the modeled states after
owner `SIGKILL`, including correct link counts after unlink and no
resurrection of deleted attributes. The pinned `dm-flakey` and native K7
checks remain open.

The [mount-control models](../proofs/xfstests/README.md#mount-and-freeze-controls-generic067-and-generic068)
for `generic/067` and `068` cover mount refusals and freeze transitions.
The FUSE lookup fix preserves `ENAMETOOLONG` rather than returning `EIO`.
The mounted companions distinguish that fix from deliberate freeze
refusal. TideFS block-source mount checks and native K7 freeze are not
qualified by the ext4 reference.

The `generic/014` sparse write/truncate model covers live bytes, EOF, zero
fill and refused resize. On the `4666d277` FUSE build, the 104-step extracted
companion and the pinned `truncfile` helper (10,000 iterations, seed 74185)
passed separately. The pinned upstream `check generic/014` also reported
one passing attempt on a fresh writable mount of the same build. Native K7
conformance, crash/reopen coverage for the sparse family, and the remaining
rows stay open.

`generic/016`, `021`, and `022` share the [collapse model](../proofs/xfstests/README.md#collapse-range-bytes-and-maps-generic012-016-021-022)
with `012`. Their logical maps match the pinned expectations in the model.
Ordinary FUSE on `c6debc5` skipped the three added rows at the FIEMAP probe
(`EOPNOTSUPP`); no native K7 result is claimed.

The [extended-attribute model](../proofs/xfstests/README.md#extended-attributes-generic020)
for `generic/020` checks that changes stay on the selected key, including
through batch removal and invalid-name refusal. The pinned row passed on
strict FUSE at `c6debc5`; a separate mount verified every value in the
1,000-name batch and all 65,536 bytes of the long value. The model assumes
admission and does not establish native capacity or persistence.

**Session five, xattr refusal:** on strict FUSE at `f2024c3`, replacing an
absent key returned `ENODATA` but made a newly created open inode stale.
Creating an existing key returned `EEXIST` but discarded its previously
acknowledged value. The set path now checks those preconditions, invalid
flags, and the attribute-count limit without rolling back earlier work.
The focused regression checks preservation of pending data, inode identity,
and the earlier attribute, including after a clean sync and reopen. The
`generic/486` model and mounted companion also distinguish successful
flagged replacement from unchanged refusals. The pinned C helper passed
on strict FUSE; the full `generic/486` scratch harness and native K7 were
not run.

The [rename model](../proofs/xfstests/README.md#rename-results-and-identity-generic023025)
reproduces the pinned output for `generic/023`–`025` and checks refusal
preservation and inode movement. All three rows passed on strict FUSE
at `c6debc5`. A separate mount of the same build matched 60 successful and
90 refused operations against the extracted model, including identities
and contents. Native K7 and interrupted rename recovery remain unverified.

**Taken — session five, mounted fill admission:** `generic/015` models
prefix preservation at ENOSPC and capacity recovery separately. The pinned
sized-scratch helper excludes `fuse` and `tidefs`, so a separate mounted
regression is required. On `4ede515`, a writable FUSE mount on a private
256 MiB single-member pool acknowledged 268,304,384 bytes of nonzero writes
before ENOSPC, while `statvfs` still reported 56,872,960 available bytes. The
open file then returned ESTALE on `fstat`, and clean export refused with
ENOSPC. With an `fsync` every 16 MiB, the first failure moved to `fsync` and
export still refused.

After `cabf3c3` added shared Pool reservations for dirty files, independent
builds of `818e148` and `c6debc5` refused the next write after 257,687,552
bytes, with 102,400 bytes available. The entire acknowledged prefix and EOF
matched; file sync, unlink, and directory sync succeeded. A new 1 MiB file
synced and read back, and a separate read-only reopen verified its exact
bytes and the deleted name's absence. Both exports completed on each build.
The 1% recovery check still failed: at 120 seconds both builds reported
205,537,280 bytes available versus 259,510,272 initially. The mounted
reclaim turn (`60b6b40`, including `6d74d10`) and singleton checkpoint
retirement (`f2024c3`) independently reproduced the same 120-second result.
A separate run of `60b6b40` still reported 205,537,280 at 300 seconds.
Each preserved the acknowledged prefix and passed the replacement write,
read-only reopen, and export checks. Keep space recovery open under the
raw Pool space-reuse work below. This does not establish permanently lost
space, a crash-recovery pass, or an upstream `generic/015` pass.

The proof gate now compares extracted OCaml using token boundaries, so line
wrapping no longer masks whether the downstream oracle checks run. The full
gate passed on Rocq 9.3 with OCaml 4.14 host controls; this is not a mounted
carrier result.

## Work carried forward

Each row names a concrete concern to check against current `master` before doing it again. Some source branches already contain a candidate or part of the fix; no row asserts a current failure solely from historical reports.

### Local filesystem: data, durability and speed

The installed `fbb129d4` default package passed the fixed Linux 7.0 selftests
slice on the replacement QA guest. All 5,198 paths and 25,128,021 file bytes
matched the archive oracle after a clean export and reopen on TideFS and both
OpenZFS runs. All cases used fresh, thick two-member mirrors, no atime updates,
and the same per-file and deepest-first directory `fsync` after extraction.

| Order | Filesystem | Extract + sync | First export | Reopen | First exact content read | Warm exact content read |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| 1 | OpenZFS | 1.582 s | 0.130 s | 0.171 s | 2.594 s | 1.630 s |
| 2 | TideFS | 35.575 s | 2.789 s | 5.939 s | 5.351 s | 5.463 s |
| 3 | OpenZFS | 1.504 s | 0.145 s | 0.180 s | 2.640 s | 1.669 s |

TideFS sustained 0.674 MiB/s versus 15.151–15.938 MiB/s for OpenZFS. This
three-case comparison is diagnostic, not the matched release series or the
full 99,132-path tree. It does not compare revisions across guests. Retest a
combined revision once local write, sync, and close fixes are ready. Keep the
full-tree run gated. Session four owns the installed comparison.


The same 5,198-path slice was run three times per backend, alternating
OpenZFS and TideFS on the same host, with the exact default package from
`tidefs/tidefs@acec9007`. Each trial used fresh 2 × 1 GiB loop members and
explicit file and directory `fsync`. Both read passes matched every name,
mode, link target and all 25,128,021 file bytes after clean reopen. Linux,
OpenZFS, and the archive and oracle were the same as in the bracket above.

| Phase (seconds) | TideFS, in run order | OpenZFS, in run order |
| --- | ---: | ---: |
| Extract | 67.415 / 44.039 / 31.517 | 2.063 / 1.074 / 1.072 |
| Explicit sync | 6.261 / 6.475 / 6.104 | 1.404 / 0.600 / 0.575 |
| Extract + sync | 73.675 / 50.514 / 37.621 | 3.467 / 1.674 / 1.647 |
| First clean export | 3.915 / 4.140 / 2.795 | 0.457 / 0.144 / 0.121 |
| Reopen | 6.630 / 6.715 / 6.065 | 0.380 / 0.196 / 0.166 |
| First exact verify | 6.993 / 5.525 / 5.969 | 4.412 / 2.807 / 2.697 |
| Warm exact verify | 7.480 / 5.573 / 5.266 | 2.390 / 1.721 / 1.718 |
| Final clean export | 3.770 / 2.843 / 2.691 | 0.316 / 0.146 / 0.117 |

Median extract and sync took 50.51 s versus
1.674 s (30.2× as long, or
0.474 versus 14.32 MiB/s).
The elapsed ranges were 71.4% and 108.7% of the medians,
above the 5% noise limit. Even the fastest TideFS arm took more than ten
times as long as the slowest OpenZFS arm. This is a fixed-slice diagnosis,
not a causal estimate of the raw read change or a full-tree result. Keep
the full archive gated; the exact package here predates the new raw
checkpoint selector. CLI SHA-256 `f58ab6a98fee1246c17c973e95f601f39519e44a8d8745bce6db84bd434e7d13`.

The exact installed `tidefs/tidefs@21d0b772` repeated the 5,198-path
selftests slice on Linux `7.0.0-44-generic`. Three alternating pairs used fresh
mirrors of two thick 1 GiB loop members and explicit file and directory
`fsync`. Both passes recovered the exact path, metadata, link and byte oracle
after clean reopen in all six runs.

| Phase (seconds) | TideFS, in run order | OpenZFS, in run order |
| --- | ---: | ---: |
| Extract | 69.403 / 31.517 / 30.960 | 1.534 / 1.574 / 1.047 |
| Explicit sync | 9.532 / 6.310 / 6.357 | 0.992 / 0.994 / 0.589 |
| Extract + sync | 78.935 / 37.827 / 37.318 | 2.526 / 2.568 / 1.636 |
| First clean export | 4.056 / 3.543 / 3.081 | 0.284 / 0.393 / 0.126 |
| Reopen | 9.564 / 5.853 / 5.978 | 0.325 / 0.418 / 0.184 |
| First exact verify | 8.063 / 5.847 / 5.964 | 3.975 / 3.932 / 2.768 |
| Warm exact verify | 8.727 / 5.507 / 5.622 | 2.293 / 2.778 / 1.880 |
| Final clean export | 3.825 / 2.604 / 3.400 | 0.213 / 0.222 / 0.135 |

Median extract and sync took 37.827 s versus 2.526 s (15.0× as long; 0.634
versus 9.486 MiB/s). Ranges were 110.0% and 36.9% of the medians, above
5%; even the fastest TideFS arm took 14.5× as long as the slowest OpenZFS
arm. This is diagnostic, not a causal speedup, workload p95 comparison,
release pass, or reason to retry the full archive.

The patch-equivalent root-format candidate `tidefs/tidefs@55b680cb` repeated
the same 5,198-path, two-member comparison. After clean reopen, both passes
matched all paths, metadata, links and 25,128,021 bytes in all six runs.
Extraction and explicit sync took 36.005 / 37.010 / 34.554 s on TideFS and
1.630 / 1.717 / 1.615 s on OpenZFS, or **22.1× by the medians**. On TideFS,
median extract took 30.651 s and explicit sync took 5.357 s. Focus on the
work already incurred during extraction, not just the final sync. This
compares different builds from the older series; it does not attribute a
regression to the format change. The OpenZFS sample spread exceeded 5%,
and the result is neither a representative workload acceptance run nor a
full-archive result. Comparison log SHA-256:
`9a200ad3cfc5598ebf9e214866d9ef2752205159a431ea6bbcc5c7db5ac4ebd7`.

On `7201beb`, the installed Linux FUSE CLI recovered four changed pages
byte for byte after `MAP_SHARED` plus `MS_SYNC` and `SIGKILL` of the FUSE
owner, before either mapping or descriptor closed. An independently mapped
`MAP_PRIVATE` page and the untouched guards retained their original bytes.
After taking one mirror member offline, the same `MS_SYNC` returned `EIO`
and fresh read-only reopen recovered the entire prior file. Both cases
passed with default caching and explicit writeback cache on a two-member
file-backed mirror. The mounted test now covers this path; this is not a
power-loss or full mmap coherency qualification.

| Origin | Carry-forward work |
| --- | --- |
| #2644 | Batch durable content receipts; verify the ordinary mounted sparse writeback path and unchanged generic/074 deadline. |
| #2646 | Missing CLI in mounted crash tests must fail setup, never report a pass. |
| #2647 | Ordinary Linux FUSE on `70438129` opened an unnamed file and published it with `linkat`. The mounted crash regression verifies that a separate, fsynced unnamed file returns its inode charge after owner loss without publishing a name, and that previously committed data remains readable. |
| #2686 | **Taken — session four, operator verification:** repeat the fixed Linux 7.0 selftests slice on an installed default package and the same-host OpenZFS mirror. Measure extract and explicit sync, then separately measure reopen and first/warm exact readback. Do not retry the full tree until slice results make the 600-second limit credible. This does not claim healthy close batching or independent read-path implementation. Make source-tree extraction, listing and warm reads usable on the ordinary local pool mount. Extract, list and read a Linux source tree, export, reimport and verify hashes; compare against the same-host OpenZFS workload. The `fbb129d4` replacement-guest bracket above is diagnostic, not a release pass. |
| #2693 | Use the documented FUSE capability boundary and per-file or directory fsync as appropriate; a Linux syncfs return alone does not establish a barrier without negotiation. |
| #2695 | Preserve warm data pages across read-only opens on the exclusive local noatime mount |
| #2697 | Remove per-file close serialization without losing mounted write errors or durability |
| #2703 | Ordinary mounted `getattr` now resolves the inode once before projecting live allocation. The Linux FUSE check preserved sparse block counts, a beyond-EOF reservation, hard-link identity, rename and bytes across clean export and reopen. No throughput gain is claimed. |
| #2716 | Commit and reopen mounted trees whose authenticated transaction manifest exceeds one object |
| #2720 | Raise the default mounted inode limit above a Linux source tree |
| #2721 | Restore writable FUSE recovery and fsync after losing an unsynced symlink. Crash/reopen and new durable symlink verified on f90087c6; retain those checks in the combined run. |
| #2722 | Avoid whole-tree logical capacity projection on every write to an uncapped local pool |
| #2732 | Avoid whole-namespace quota lineage walks when no directory quotas exist |
| Empty directory-quota table | Tested but not shipped. An exact strict reread let the prototype skip republishing an already-durable empty table on three file-backed `2+1` members. The matched `6031f261` release-profile FUSE pair issued 383 instead of 428 member syncs during four 1 MiB writes and their barriers. Both read back exactly after reopen. In three untraced 16 MiB pairs, the prototype was faster twice and slower once; it also lost the separate smoke pair. That does not justify adding a mounted-owner receipt cache. Quota publication and the recovery path are unchanged. |
| #2733 | Bounded mounted raw intent retirement and publication landed through `5b35d902`. On the preceding installed `131bc1fc` candidate, FUSE refused a damaged selected checkpoint and recovered 12 acknowledged MiB plus the fsynced tail without the superseded descriptor. A whole-guest cut before a replacement Pool-root receipt recovered both prior files, accepted a new file fsync, passed scrub and reopened all three read-only; the previous `8d82c3ad` build returned `EIO` at the first new file fsync under the same cut. That previous build separately reused an online 64 MiB member across 192 MiB of writes and recovered exact live and pinned-snapshot bytes after owner `SIGKILL`. Checked models cover retirement order and replay publication under their stated barrier assumptions. The default Nix package from `5b35d902` independently passed both VM crash suites, clean named ublk ext4 reopen, and the mounted checkpoint and 192 MiB reuse cases. See the [package evidence](#installed-raw-recovery). Mixed-carrier pressure, sustained reuse and release performance are not established by these checks. |
| #2736 | Mounted name lookup no longer copies the selected directory's resident children into the inode cache. On Linux FUSE, three alternating runs on the same fixture compared `9741ad70b14e` with its patched child `edb2397a41ad`. For the first `stat` after each fresh mount, the median of run medians was 363 → 84 µs across eight directories with about 1,024 children each, and 84 → 84 µs for one-child directories. The independent `eab1bb97e645` rebuild verified name and hard-link identity, rename, removal and exact readback after export. See [the lookup validation](../validation/single-name-lookup/). The comparison does not measure source-tree extraction, listing throughput, or OpenZFS parity. |
| #2738 | Stop rebuilding mounted dirty-page indexes for each inode at export |
| #2739 | `2bc1992` indexed committed extent-map ownership once per inode during recovery. On the independently built `d0b812efe00f`, the focused ownership and checksum rejection test passed. The installed Linux FUSE CLI recovered 24 sparse files after owner `SIGKILL`: every current byte and retained byte, including holes, matched after writable reopen, and another clean export and read-only reopen preserved current inode IDs, bytes and snapshot scrub. See [the sparse recovery validation](../validation/sparse-extent-reopen/). This does not measure mount speed or simulate hardware power loss. |
| #2744 | The adapter test lane no longer hangs on its own page guard (`2cc5c3caa`), and the shared fixture keeps its backing store through adapter drop (`7b7ab205d`). The affected test passes without the false teardown error. The wider adapter library run reached its summary: 2,485 passed, 40 failed, one ignored, with the same 40 failures seen before the timeout. The regression gate stays open. `fca1a0aa9` replaces two false exchange expectations with exact name and inode checks. Six mounted and 14 focused library tests pass, including pre-exchange open descriptors and mixed file/nonempty-directory exchange across parents after directory sync and remount. The other failures are not resolved. See the [explicit mounted writeback check](#explicit-mounted-writeback-after-owner-loss). |
| #2746 | Clean cache eviction now checks the candidate's flags and dirty index without rebuilding indexes for other pages. Bounded eviction and source-tree readback passed; measure other index rebuilds before changing them. |
| #2755 | Receipt-verified immutable root batch landed in `170a6804`/`ac12689d`; the final Pool-wide prepublication sync stays. On `37750462`, ordinary mounted recovery passed with both writeback settings, and named ublk recovered two same-size pools without crossing their disk identities. |
| #2759 | Deleted the obsolete mounted journal cleaner in `6acefbb2`. On `425ae9b9`, all seven FUSE lifecycle tests passed; the capacity run preserved 108 MiB of acknowledged files through export and read-only reopen. A separate run on two 64 MiB Linux loop members refused a file fsync with `ENOSPC` after 88 MiB; every acknowledged byte and live integrity passed, and both exports succeeded. At 80 MiB, `statvfs` still reported 47,529,984 available bytes. The existing append bound (`286b64ba`) did not reproduce that overstatement on the installed `290339e25` package. The ordinary FUSE gate (`3336b40cb`) now samples availability immediately before refusal. On Linux `7.0.0-44-generic`, 64+64 MiB members synced 115 MiB and reported 602,112 bytes before a 1 MiB write returned `ENOSPC`; 64+96 MiB members synced 143 MiB and reported 716,800 bytes. Both passed live integrity, clean export and exact fresh read-only reopen. This verifies safe refusal and the nearby upper bound, not a byte-for-byte allocation promise or sustained reclaim. |
| #2760 | Buffered shrink followed by sparse extension landed in `1ade72f4`/`37750462`. Ordinary FUSE with writeback cache off and on passed exact readback after file and directory fsync, owner kill, and clean export/reopen. This is not a result for every copy/resize combination. |
| #2762 | Resident inode lookup uses an index and promotes by slot links rather than scanning and moving inode records (`a8949ba`). An independent build of landed `55eba11` passed 11 cache tests and Linux FUSE mode change, rename/removal, hard-link identity and payload verification after read-only reopen. Six alternating strict-FUSE runs with the client and owner pinned to separate CPUs compared `acd5d1d` with the same base plus this change: warm `fstat` at 960 inodes went from 30.3 to 26.0 µs (median of run medians), with 32 inodes at 25.8 µs on both. In the two allocation-count runs, populating 960 entries used 39,862 → 39,861 heap requests and 3,093,801 → 2,713,833 requested bytes; warm counts and bytes were unchanged. Ghost history still uses the previous bounded arrays. See [the mounted regression](../validation/inode-arc/); this does not establish source-tree or OpenZFS parity. |
| #2767 | Limit FUSE release dirty-page ownership queries to the requested inode |

### Local pool lifecycle, retention and jobs

The installed `25412ec7b` CLI passed both
[missing-mirror rebuild cuts](../validation/missing-mirror-rebuild/) on Linux
`7.0.0-44-generic`. Neither interrupted command acknowledged completion.
The recovery FUSE mount reported `Degraded` and `ReadOnly`, returned the
exact live file, and refused a different blank candidate without changing
any of the three supplied files. Retry used the persisted replacement GUID
and verified all 36 receipts. A normal mount reported `Online` and
`ReadWrite`, extracted the exact retained snapshot, passed scrub, and
preserved a new write after export and reopen.

| Artifact | SHA-256 |
| --- | --- |
| Input manifest | `276fe1413f00949575297855b80b8c653d5df9896e30df2661cdda1730ee1fde` |
| Before first candidate write | `96e5fe19c26bfa84100af39d3652eb336450be7c4fe7194fb2cde80566b587ef` |
| During receipt rebuild | `e10bbc5a1d79ae6030102a8bcb467b5c7615bc64fcb0f83ca4e9471e79d08b81` |

These are owner cuts against the same CLI as the M2–M4 VM handoffs, on the
Ubuntu test kernel. They do not qualify physical power loss or clustered
or erasure-coded rebuild.

`0858221f` checks local erasure support before automatic pool creation.
On Linux, ordinary creation and `--zero` both refused `erasure=3+1` in a
build without `distributed-repair`. Full digests of all four 48 MiB members
were unchanged, and no mountpoint was created. With `--no-mount`, the same
CLI formatted all four members and reported an exported pool with no owner.
This verifies safe creation refusal, not erasure reads, writes or rebuilds.

Healthy local single-parity FUSE misses the OpenZFS target. On Linux
`6.8.0-155-generic`, release-profile `tidefsctl` at `2f61a239` with
`tidefs-local-object-store/distributed-repair` and OpenZFS `2.2.2-0ubuntu9.5`
used the same guest and fresh sets of three 512 MiB ext4-backed files.
TideFS used `erasure=2+1`; OpenZFS used RAIDZ1 with `ashift=12`, BLAKE3,
and compression, dedup and atime disabled. Three alternating runs each
wrote 16 × 1 MiB to one file, synced after each write and synced the parent
directory. Both filesystems exported, reopened read-only and verified every
byte twice. The first read after reopen did not flush host storage caches.

| Workload | TideFS runs (MiB/s) | OpenZFS runs (MiB/s) | Median run p95 (TideFS / OpenZFS) |
| --- | --- | --- | --- |
| Write + fsync | 0.692 / 0.622 / 0.603 | 13.884 / 9.050 / 8.064 | 2,340 / 294 ms |
| First read after reopen | 25.758 / 19.987 / 14.812 | 186.021 / 92.892 / 145.435 | 169 / 74 ms |
| Warm read | 24.785 / 16.539 / 8.011 | 1,435.122 / 163.392 / 406.212 | 121 / 8 ms |

The p95 is the slowest of 16 operations per run; these small samples do not
characterize production tails. This compares the same POSIX calls in healthy
mode, not equal degraded availability, power-loss survival, or timed xfstests.
Neither the read nor the write result qualifies extending this carrier. Split
sync and receipt costs before changing the healthy path. Do not remove strict
receipt validation to make a degraded open or benchmark succeed.

Immediate EC placement no longer appends off-target tombstones for keys
already absent on standalone, Pool-bound raw members. In a release-profile
pair from `d242f50a`, ordinary Linux FUSE on three regular-file members
issued 436 instead of 616 member sync calls and 1,397 instead of 2,117 member
write calls across four 1 MiB writes, each with file fsync, plus directory
fsync. Both builds exported and reopened read-only and returned exact bytes
on both read passes. These are traced calls, not elapsed-time or physical
I/O estimates. A focused raw-member test also deleted a real stale shard,
verified no write for an absent shard, and reopened the same receipt and
payload. The change does not relax receipt publication or degraded reads.
The four-member file and ublk crash test passed on the `24521279` code
and harness in both sync orders. The shard cut recovered the predecessor;
the first-selector cut recovered the new edit. The damaged-prepare case
refused without changing any member. This does not qualify degraded EC.

In three untraced alternating runs of the 16 MiB comparison above, the
patched TideFS build reached 0.831 / 0.798 / 0.715 MiB/s for write plus fsync
versus 13.331 / 14.198 / 7.488 MiB/s for OpenZFS (median-run p95 2,028 ms
versus 255 ms). First-read throughput after reopen was 48.057 / 39.313 /
27.973 MiB/s versus 715.953 / 662.460 / 686.089 MiB/s; the warm run was
48.099 / 40.141 / 39.384 versus 1,502.494 / 1,259.267 / 1,623.500 MiB/s.
Every byte verified. OpenZFS varied between runs; the gap still misses the
target. The first-read phase did not flush host storage caches, and the
comparison does not qualify degraded availability or power-loss recovery.

After the parity workers landed, the same healthy 16 MiB comparison on
release build `tidefs/tidefs@1741db363` reached median 0.573 MiB/s for
TideFS and 7.674 MiB/s for OpenZFS RAIDZ1. Median-run p95 was 2,830 ms
versus 395 ms. All six alternating trials returned exact bytes after clean
reopen. The local gate still fails. This comparison does not isolate the
parity workers or qualify degraded import.

The same healthy comparison on integrated release build
`tidefs/tidefs@ce8e8047c` still misses the gate. Across three alternating
trials, median durable-write throughput was 0.773 MiB/s on TideFS and
9.890 MiB/s on OpenZFS RAIDZ1, with median run p95 of 2.04 and 0.36 s.
Median first-read throughput after reopen was 39.8 and 737.5 MiB/s; it did
not flush host caches. Both read passes in all six runs returned exact
bytes. This does not isolate the receipt-read changes, qualify independent
member failure or power-loss recovery, or replace timed xfstests.

On `tidefs/tidefs@c9563fc79`, eight independent files with writes staged
before concurrent `fsync` shortened TideFS's median 8 MiB checkpoint from
33.52 to 9.15 s. Matched OpenZFS RAIDZ1 went from 2.44 to 0.40 s. Median
run p95 for TideFS `fsync` rose from 1.55 to 2.22 s; OpenZFS fell from
0.159 to 0.115 s. Three runs per configuration used 32 file syncs and a
final directory sync; all 12 returned exact bytes after clean reopen.
Use the existing ready-write drain rather than adding a waiter queue for
this workload. This healthy file-backed result does not isolate publication
counts, qualify fault recovery, or pass the OpenZFS gate.

Two ordinary `2+1` FUSE runs on instrumented `tidefs/tidefs@171beb242`
held a file sync after verifying its canonical prepare and before selecting
it. A disjoint write entered during the hold. The daemon did not receive
that request until the first sync callback returned; write dispatch then
took under 0.4 ms. Both files returned exact bytes after clean reopen.
This locates the wait for one mount with an injected hold; it does not
measure a production latency or qualify a new ingress path.

A local two-member mirror can export and reimport with one member
administratively offline. On `b4f7fb1`, the installed CLI and Linux FUSE
kept the excluded member `Present` and `Offline` in live status, refused
underwidth writes, and read the fsynced data after export and reimport.
The lifecycle test also removed and directory-fsynced a file before taking
the member offline. Reimport left orphan cleanup pending; it did not
recreate the deleted name. Verified member readmission restored `Online`
and ordinary mirrored writes. Final read-only reopen verified both 8 KiB
files byte for byte. This does not qualify replacement of missing media,
actual power loss, or writable degraded operation.

On `0c6863c`, the installed CLI rebuilt a file-backed two-member mirror
from one surviving member through the recovery-only Linux FUSE mount.
A request naming the survivor instead of the missing member was refused;
the survivor and blank replacement were unchanged by that request. The
namespace stayed read-only even after the correct rebuild verified 37
receipts and committed the successor topology. A normal writable mount
using the survivor and replacement recovered the current file, extracted
the retained snapshot byte for byte, and passed scrub. A final export and
read-only reopen verified the current file and a new mirrored write. This
run used clean owner transitions; it did not interrupt the rebuild or test
physical power loss, erasure coding, or clustered rebuild.

The installed build at `7d34f2b5045c` also passed two owner-loss cuts on Linux
FUSE: after the survivor recorded the replacement identity but before the
first candidate write, and during placement receipt rebuild. Before retry,
the fresh recovery-only mount served the exact committed file; the previous
build returned `EIO` at the second cut. The read still requires the exact
survivor receipt and payload, and accepts an advanced generation only when
the authenticated manifest's generation has a predecessor receipt for the
same payload and the new receipt names the recorded replacement. The fresh
owner refused a different blank candidate without changing either member or
that candidate, then retried with the persisted GUID and verified all 37
receipts. Ordinary writable reopen recovered the exact live and retained
snapshot bytes, passed scrub, and preserved a new mirrored write. The
[reusable owner-cut test](../validation/missing-mirror-rebuild/) does not test
physical power loss, every possible rebuild cut, erasure coding, or clustered
recovery.

The default Nix package from `0c780270` passed both rebuild cut points with
the unmodified installed CLI (SHA-256
`417bcaba72c4754b42cb3c957b4695d63a36c12532938b5a50f9e572e7dbb3bc`).
The recovery-only mount served exact bytes before retry, the wrong replacement
was refused without mutation, and writable reimport recovered the live file,
retained snapshot and a new mirrored write. The same package passed the
ordinary FUSE and explicit-member FUSE/ublk VM suites and the clean named
ublk ext4 reopen. The rebuild checks cut only the owner, not the whole guest.

**M3 — missing-mirror rebuild across Linux VM loss.** The previous
installed build (`34f2c5f44`) resumed the correct rebuild and recovered its
files, but a fresh read-only mount reported `replacement: null`. The status
fix projects stable, completed label evidence only when the exact successor
roster is attached. It does not restore replacement replay state or enable
writes. Rocq checked `ReadOnlyReplacementStatus.v`; the focused Pool tests
also passed with the read-only devices supplied in reverse order.

The locked Nix package from `4c37c22ac8168f8228eafe6b91cc181d6275d349` passed both
[whole-guest rebuild cuts](../validation/power-cut/README.md#missing-mirror-member-cut-during-rebuild).
QEMU stopped before the first candidate write and, separately, after the
16th successful candidate `fsync`. Neither rebuild replied before the cut.
In both rows, the next boot reported degraded read-only status and returned
the live bytes before retry. The wrong target was refused without changing
any disk bytes. The retry kept the recorded replacement GUID and verified
all 49 receipts. After a writable sync, scrub and export, a separate
read-only boot reported the same completed GUID, refused a create with
`EROFS`, and recovered both live files and the retained snapshot without
changing the member images.

The same package passed the two native VFS descriptor cuts, writable native
takeover and cold FUSE handback. Native block read the flat and indexed ublk
volumes, refused stale authority and reachable corruption, and returned
both flushed writes to ublk after VM loss. Pending FUSE sync and ublk write
failed after owner loss; the preceding acknowledged data reopened exactly.
The local guest block and virtiofs reset cases drained before handback, and
fresh guest or host attachments read the expected bytes. This is local
carrier evidence, not the full clustered matrix, physical power loss or
FPGA acceptance.

| Artifact | SHA-256 |
| --- | --- |
| Installed CLI | `df8ae254afb6ba9cb725c6b712c74b96633625a4ee0207d404188cfe813ae9f0` |
| Missing-mirror cut log | `a5e2971bcfc27dbfe9f6a5ff997681ee97b6f2631bdef68fe475014ad0c1d614` |
| Native and guest carrier log | `71d37231231540e1d7b22c56d36b4a9cd15abd068ac1eb380dd0f03519af8d6d` |
| Native and guest inputs | `74311c0ed95ee18325af873b957d779b0f2f8ded4e06a8f1f5730650a0506aed` |

The default Nix install from `tidefs/tidefs@81d8159e` passed both rebuild
owner cuts again with the new raw checkpoint selector. Both retries used
the recorded replacement GUID, verified all 37 receipts, and preserved the
current file, retained snapshot and a new mirrored write. The separate
[retained snapshot scrub](../validation/snapshot-scrub/) also passed: damage
to the old snapshot alone made its scrub fail without changing media;
current data, the child filesystem's same-name snapshot, and known Pool
identity and physical capacity remained available.

The `bf2a417ca2` build, installed on `snajpadev`, exposes `rm` on existing
removal commands and single/all property inspection for local pools,
filesystems, volumes, devices, and committed snapshots. `list-props` uses
the same effective values as `get all`. Linux FUSE verified exact member
and snapshot lookup, per-filesystem attribution, unavailable values,
read-only property refusal, and the removal alias. The installed CLI repeated
property reads and volume removal on the fresh disposable `tank`.
Compression values are existing write observations, not current occupancy
or durable lifetime totals. No counters or persistent fields were added.

`tidefsctl dataset defrag` routes a filesystem name to its exact writable
mounted owner, including a child mounted alongside the root. It merges
compatible extent-map entries, not physical blocks. The existing path-based
command and CLI families are unchanged. `dataset create filesystem` and
`dataset create volume` reuse typed creation; `fs`, `vol`, `ds`, `snap`,
`ls`, and `mk` are parser aliases visible in help. Linux QA verified mounted
root and child routing, refusals and byte preservation, offline typed
creation, and shorthand consistency in default and full builds. This is not
a physical relocation or performance result.

Ordinary local filesystem rollback can now run after clean Pool export.
On `15e3e04`, the installed CLI refused rollback while FUSE writeback was
active, even with explicit members. After export it restored the saved file
bytes, filename and hard-link identity on a fresh read-only mount. A missing
snapshot and missing root authentication key refused without changing file
state. This is a local clean-reopen check, not a power-loss qualification.

`718cb93d8` aligns human dataset inventory using the same column widths
for the headers and all rows. Live FUSE verified long names in binary,
decimal, and raw modes without changing the JSON report.

`a9d4c4130` unifies operator byte-size input across TideFS CLI arguments
and local dataset properties. Live FUSE verified `vol mk` and `vol resize`
with binary, decimal, and explicit suffixes, and refusal of a short suffix in
raw mode. Commands continue to admit exact byte counts under their existing
geometry and alignment rules.

`d2e700ae` defaults human byte sizes to binary units and accepts global
`--units raw|binary|decimal`. A live FUSE check exercised prefix, middle and
trailing options, last-option precedence and unchanged JSON byte counts.

`2b073f37` mounts local FUSE children under their mounted parent and reports
capacity for every attached filesystem. The FUSE test verified nested paths,
zero used bytes on a fresh dataset, availability matching `statvfs`, refusal
at an occupied mountpoint, and nested readback after export and reopen.

The ordinary local FUSE dataset slice landed in `3a233c68` and `82ad5ef3`.
On `c7319957`, the CLI listed the root under the bare pool name and kept
`<pool>/abc` and `<pool>/root/abc` distinct. Child creation mounted by default;
`--no-mount` left the child offline until an explicit mount. FUSE readback
passed after export and reopen, including automatic reattachment on a root
mount. This check did not qualify power-loss recovery or pool-wide repair
with multiple filesystems mounted.

Dataset commands now take one operand per dataset: `<pool>` for the root
filesystem, `<pool>/<name>` for a named filesystem or volume, and
`<dataset>@<snapshot>` where the command selects a snapshot by source dataset.
The Linux CLI tests read distinct root and nested filesystem properties live
and after export, refuse cross-pool rename, and check fully qualified mounts
and volume clone operations. Offline `volume list-props` still needs an
initialized filesystem root; the selector change does not remove that dependency.

| Origin | Carry-forward work |
| --- | --- |
| #2701 | `9df56593d` reports the locked member without guessing who holds the lock; other lock errors retain their OS cause. The installed default `290339e25` CLI on Linux `6.8.0-147-generic` refused normal and `--zero` creates held by an independent lock, on regular-file members and on Linux loop block devices. Full member digests were unchanged, the earlier lock was released, and retry after release created an exported mirror. Loop run SHA-256: `fb9899195aed15165066aa502f0dead5eb0cd5e8dd3703d7e96a250ea5eeb4b8`. Exclusive open and imported-owner takeover policy are unchanged. |
| #2734 | Diagnose mirrored directory-store preflight refusing the replica before marker comparison |
| #2740 | Avoid separate per-root slot sets during canonical retained verification |
| #2745 | Keep protected local reclaim entries in place during foreground commit |
| #2749 | Coalesced header and tail reads for small placement receipts on bound raw members. Both strict observations, the existing record verifier, and split read fallback for short or failed windows stay in place. The raw-member regression refused independent damage to the header, payload, footer and integrity trailer. In a release-profile pair from `ce920cb4`, read-only Linux FUSE on a `2+1` pool issued 2,598 instead of 3,246 member reads at open, and 1,152 instead of 1,920 for each 4 MiB read pass. Member bytes were unchanged and both builds returned exact bytes. In three untraced 16 MiB pairs against OpenZFS, first-read throughput was 6.828 / 20.913 / 12.852 vs. 266.051 / 44.669 / 121.860 MiB/s; warm throughput was 9.353 / 38.245 / 19.134 vs. 255.251 / 35.813 / 795.472 MiB/s. The timings varied; this establishes fewer calls but not a speedup or parity. No change to volume geometry or caching. |
| #2751 | Avoid rebuilding an entire retained-object union for each foreground reclaim batch |
| Strict EC payload hash | Strict reads now hash the reconstructed logical bytes once against the same receipt. They still check length, each shard, and both receipt observations. The raw-member regression refused identical receipts with a wrong logical digest even though all shards matched, then read the exact payload after restoration. Linux `2+1` FUSE returned exact bytes on both 4 MiB read passes after export and read-only reopen. It still issued 768 member reads per pass. This removes CPU work; it does not establish a throughput gain or OpenZFS parity. |
| Read-only EC receipt scans | Complete read-only EC imports reuse each direct raw target's sole receipt-slot read within each observation. Both independent observations and refusal of missing or conflicting target evidence remain. In a release-profile pair from `1991baf2`, ordinary Linux FUSE on a `2+1` pool issued 768 instead of 1,152 member reads per exact 4 MiB read pass, and 2,388 instead of 2,598 at read-only open. The raw-member regression refused a missing target receipt and reopened with exact bytes after restoration. Three untraced 16 MiB pairs still missed the OpenZFS target: median first-read throughput was 30.760 vs. 306.359 MiB/s and warm throughput was 19.752 vs. 1,143.372 MiB/s. The trace establishes less work, not an isolated throughput gain. No change to publication, volume geometry, or degraded EC. |
| Writable 2+1 EC receipt scans | A complete writable Pool with three direct raw members now reuses each exact sole-slot read within each strict receipt observation. Both observations and shard validation remain independent. On matched release builds from `tidefs/tidefs@99b80a38e`, writable FUSE used 768 instead of 1,152 member reads per exact 4 MiB read pass. In three alternating 64 MiB warm-read trials, median throughput rose from 19.2 to 27.7 MiB/s and median run p95 fell from 146 to 109 ms, with one slower pair. Missing or malformed receipt copies still refuse. No write speedup, degraded-read support, or OpenZFS parity is claimed. |
| Identical strict EC receipt copies | Complete `2+1` FUSE reads decode a direct raw member's receipt once per observation and compare the other copies byte for byte. The Pool still reads each member independently before and after the payload and validates differing copies normally. On matched release builds from `tidefs/tidefs@2fa67f340`, each 4 MiB read still issued 768 member reads. In three alternating 192 MiB warm-read trials, median throughput rose from 43.1 to 47.4 MiB/s, and median mounted-process CPU time fell from 3.54 to 3.41 s. Median run p95 fell from 53.4 to 39.0 ms, with one worse pair. The read still refuses a conflicting copy. No write speedup or OpenZFS parity is claimed. |
| Local 2+1 dependency seal | Keep the full barrier. In two ordinary raw FUSE runs on instrumented `tidefs/tidefs@d67f43672`, four of five dependency barriers still found pending commit-group and intent work on every member after the immutable batch seal. Three also had a pending reclaim entry on every member. The full barrier cleared that work and advanced each member’s record sequence. A single-member control also had pending intent work on its four full barriers. All runs returned exact bytes after clean reopen. No barrier or recovery behavior changed. |
| Immediate raw EC receipt barriers | On instrumented `tidefs/tidefs@5ade1903c`, two ordinary file-backed `2+1` FUSE runs wrote four 1 MiB blocks, synced after each write, and synced the directory. In each run the existing store predicate found coverage for 12 of 48 non-root immediate receipt appends, or four of 16 receipts on all three members. Both runs cleanly reopened and returned exact bytes. Keep all barriers for now: the trace measured coverage, not recovery with a skipped barrier or a speedup. |
| Reuse immediate raw EC receipt flushes | Keep the strict barriers. In three alternating file-backed `2+1` FUSE pairs on one instrumented build from `tidefs/tidefs@fae31df50`, skipping the extra barrier only when all three immediate non-root appends qualified changed median throughput from 0.721 to 0.749 MiB/s and median run p95 from 2.01 to 2.21 s. All six 16 MiB runs reopened with exact bytes. The pre-reply owner-loss fixture did not reach the intended cut and did not verify recovery with the skip. The candidate did not ship. |
| Healthy EC write readback | Keep the current verifier. A single instrumented `tidefs/tidefs@aebff2bda` release reused all 63 exact staged payload checks on ordinary `2+1` FUSE, without changing receipt or shard checks. In three alternating 16 MiB pairs without logging, mounted-process CPU time fell in every pair (median 10.25 to 9.21 s) and median throughput rose from 0.578 to 0.636 MiB/s. Median run p95 rose from 2.46 to 2.90 s. All runs returned exact bytes after clean reopen. The candidate did not ship; failure recovery and representative tail latency remain unqualified. |
| Mounted final sync error | A failed final Pool sync after a scoped commit fences the mounted owner until reopen. In instrumented Linux FUSE on file-backed `2+1`, the unfenced control returned success on retry after an injected final sync `EIO`; the fixed owner refused retries for file `fsync`, `fdatasync`, and directory `fsync`. Both paths reopened with exact data after owner kill. This tested the error return, not physical power loss. |
| Mounted post-publication commit error | If mounted commit completion returns an error after the new root is verified, keep the selected root and require reopen. With an injected error after dirty tracking cleared, file `fsync`, `fdatasync`, and directory `fsync` returned `EIO` on retry instead of the unfenced control’s success. All six file-backed `2+1` FUSE runs reopened with exact bytes after owner kill. A release build without the fault hook also recovered exact short `O_DSYNC` and `O_SYNC` writes. This is error-path and process-loss coverage, not power-loss evidence. |
| Mounted selected-root readback failure | A successful Pool selection ends mounted rollback authority before the filesystem reads the root back. An injected readback error on file-backed `2+1` FUSE made the old path return `EIO` and show the old name live, even though reopen recovered the new name. The fixed path returned `EIO`, kept the new name, and refused further mutation until reopen. Both runs recovered exact bytes after owner kill. A build without the fault hook also passed both short synchronous write checks. |
| Mounted short synchronous write | On the release build from `84ddfc05c`, Linux `6.8.0-155-generic` clipped a 64 KiB extending write to 32 KiB at the process file-size limit. Ordinary file-backed `2+1` FUSE returned that short count with both `O_DSYNC` and `O_SYNC`. After the mount owner was killed before the writer closed, read-only reimport returned the exact 96 KiB file and EOF. This checks the existing scoped sync path, not TideFS-side partial admission, replay-only ingest, or power loss. |
| FUSE syncfs forwarding probe | Do not count `syncfs` timing on Linux `6.8.0-155-generic` as a durable drain. A mounted two-member mirror on the `066ad7bdd` scoped-sync candidate returned zero with no `FUSE_SYNCFS` frame on `/dev/fuse`. File `fsync` immediately afterward produced one `FUSE_FSYNC` frame on the same connection. No runtime change; testing a mount-wide error still requires a carrier that forwards the request. |
| Raw 2+1 immutable-batch barriers | Keep the serial path on shared backing. Two ordinary `2+1` FUSE runs on instrumented `tidefs/tidefs@bb8175e82` each wrote four 1 MiB blocks with file syncs and a final directory sync. All 42 observed immutable-batch member barriers per run were plain data flushes: none needed selector repair or an append-range transition. Both runs returned exact bytes after clean reopen. This identifies a candidate boundary but does not measure overlap or qualify independent queues. |
| Local Pool failure domains | Creation and write-capable import refuse node, rack, and datacenter policy before touching storage. Local members provide device identities, not an independent topology for those levels. On Linux, the old API accepted a node-level create; the fixed API left both raw member images unchanged on refusal. Device-level writes and read-only inspection returned the original bytes and receipt. Cluster placement and receipt replay are unchanged. |
| Raw Pool creation aliases | Direct `Pool::create` checks backing identities from open raw member handles before initializing any Store or creating the metadata directory. On Linux, a hard-linked member caused the old path to change earlier images before refusal. The fixed path refused a hard link and a repeated path without changing either image. Three distinct images accepted a write and reopened with exact bytes. This check does not establish independent disks or controllers. |
| Linux create with overlapping members | CLI Pool creation refuses overlapping ranges exposed by the same Linux block parent, before label, zeroing, or Store writes. The old CLI accepted a whole loop device plus its partition. The fixed CLI refused both member orders, including `--zero`, without changing the backing image, and accepted two adjacent partitions. This does not certify separate drives or detect aliases across different device stacks. |
| Linux create with overlapping loop mappings | **Fixed at Pool creation.** The default package built and installed from shipped `tidefs/tidefs@a9750ce4` on Linux `7.0.0-44-generic` refused both argument orders, a whole member with its partition, a partition overlapping a separate loop, and a direct backing hard link with a loop, leaving the full image SHA-256 unchanged in each case. Disjoint adjacent ranges created and reported `EXPORTED`. The unchanged regression exposed mutation on the old binary. The same shipped package also passed [FUSE truncate recovery](../validation/fuse-truncate-recovery/) after explicit file and directory `fsync` and owner SIGKILL before the writer closed. That verifies the exact 4,096 acknowledged bytes on a fresh read-only mount, not a power cut or `syncfs`. `LoopCreateRanges.v` checks ordered half-open intervals given stable kernel geometry; this does not establish independent failure domains or resolve arbitrary stacked storage. |
| Linux mounted replacement and rebuild media ranges | **Fixed and replayed on the exact shipped package.** The default package from `tidefs/tidefs@21d0b772` on Linux `7.0.0-44-generic` matched its six installed executables byte for byte and passed [six real loop cases](../validation/loop-lifecycle-overlap/). Replacement refused overlap with either retained member; rebuild refused overlap with the survivor, including after owner loss and remapping the original candidate path. Refusals left the images and roster unchanged. Restoring the disjoint mapping resumed the same durable identity. Adjacent ranges completed both operations, and fresh mounts returned the exact acknowledged bytes. Creation refusal, acknowledged FUSE truncate, and both blank and partially initialized regular-file rebuild cuts also passed. CLI SHA-256 `23188d497c3fed155c27088f365640fde59733cabf42f43cf7aea086833d966b`. `LoopCreateRanges.v` checks range separation and admission before the drain under stable geometry; this does not cover arbitrary stacked storage or physical power loss. |
| Linux Pool import with overlapping members | **Fix and installed carrier evidence — session four.** Exact `tidefs/tidefs@21d0b772` mounted two explicit 96 MiB members with distinct, valid labels but 2 MiB of shared backing. Both were online and the synced file was readable; the backing hash changed before export. Linux import now verifies the whole byte ranges of the opened members before claiming ownership or writing labels. On the exact default package from `tidefs/tidefs@50ba29de`, [real loops](../validation/loop-import-overlap/) still reported both labels during discovery but refused writable and read-only FUSE mount and named standalone ublk without changing the image or taking ownership. The adjacent controls reopened the exact FUSE file and all 8 MiB of the synced ublk volume. The same package passed create, member lifecycle, acknowledged truncate recovery, and both interrupted missing-member rebuild controls. Two separate two-boot KVM tests refused export with both carriers live, then checked successful clean export and owner loss: the stale ublk descriptor refused I/O, and fresh owners recovered and advanced both carriers; the following boot verified the exact successor. This does not cover forced offline label administration. `LoopCreateRanges.v` proves the abstract refusal before claim or activation, assuming stable geometry. These checks cover Linux file-backed loop ranges, not arbitrary stacked block media or concurrent privileged remapping. |
| Raw accounting bookkeeping | Keep the current writer. On one instrumented release binary from `tidefs/tidefs@a94b2dea8`, both ordinary `2+1` FUSE variants wrote one accounting record and its manifest at each of four file syncs. Only the control reopened a member-local intent transaction. In three alternating 16 MiB pairs without logging, median throughput rose from 0.668 to 0.749 MiB/s, but median run p95 rose from 2.05 to 2.10 s and one pair regressed on both metrics. All runs returned exact bytes after clean reopen. The candidate did not change barriers and did not ship. |
| Linux offline label operations on overlapping members | The installed `d4b50140` package wrote member labels on validly labeled, overlapping loops: forced export returned success even though the saved image was byte-identical; both destroy modes changed it. Label administration now admits ranges on the opened handles under the existing Pool exclusion before writing. The exact default package from `tidefs/tidefs@b0867c4f` refused forced export and both destroy modes on [real loops](../validation/loop-import-overlap/), left the whole image unchanged, and left no owner claim. The adjacent ranges recovered exact FUSE data, exported, and zeroed all four requested label areas without claiming sanitization. The same installed package passed the named ublk range check, both interrupted mirror rebuilds, and the mixed FUSE/ublk KVM export and repeated owner-loss tests. The stale descriptor refused I/O, an unrelated live sibling was preserved, and a fresh boot verified the exact successor. Installed CLI SHA-256 `67ac1e4fff517ceac16938b8d38d7e8323a78dd59b0d2d02bdf3c1ef086750ae`; mixed log SHA-256 `4b7f824dbff975b6cdf8fdf4d667c2f1d361fff2fd905d59e28b70c393149d12`. Syscall tracing on the earlier installed `5ec99b8c` candidate found no writes to the overlapping members on any refusal. The model assumes stable opened media; this does not address privileged concurrent remapping. |
| #2752 | Offline export and destroy share Pool import exclusion (`6afbc182`, exercised by `9eebca61`). On the default install at `tidefs/tidefs@81d8159e`, both commands refused while a read-only FUSE snapshot with no live owner endpoint held the import lock, even with `--force`. The mount, lock inode and contents, and full member digest stayed unchanged. After normal unmount, offline export and fresh writable reopen preserved the exact current bytes. This is separate from busy export on the primary writable FUSE mount. |
| #2753 | Scrub the selected committed root of an ordinary mounted filesystem. Shipped in a9e477e2 and verified on that exact build for the root and a named filesystem; recheck the combined build, including retained snapshot verification. |
| Retained snapshot scrub | Installed Linux FUSE on `c8cb93f3c379` verified `snapshot scrub <dataset>@<snapshot>` against an authenticated retained transaction, with independently mounted sources and same-name snapshots on two filesystems mounted together. A one-byte change confined to the root snapshot's retained payload produced nonzero exits and `pass: false` in JSON. The member hash did not change during scrub; the live file, live scrub, and child snapshot still passed. See the [reusable validation](../validation/snapshot-scrub/). This verifies local filesystem snapshots, not repair, volumes, or a full Pool scan. |
| Named volume snapshot scrub | The prior installed `8bb65e59b` refused this operation under a standalone ublk owner. The exact installed `a1c3f6bf8e12f10da6777744133080635af5315b` (CLI SHA-256 `5665cabbb7d1ccb6ba7ac67c0f752fdf95a70efbc3b2d6d6623577c0aaabd85a`) verified the retained volume on Linux `7.0.0-44-generic` through standalone ublk and read-only FUSE owners. A one-byte change in retained-only data made both owners return nonzero with `pass: false`; the live block bytes and disk sequence, the filesystem snapshot, and the member hash across each scrub stayed unchanged. The same package passed mixed busy export and reopen. A PoolRuntime test deleted the snapshot during a two-leaf scan and still verified the original pinned tree. See the [installed scrub gate](../validation/power-cut/README.md#named-volume-snapshot-scrub) and [checked model](../proofs/local-root/RetainedSnapshotScrub.v). Damaged-guest console SHA-256 `6936ab5601d802edfbd5b9b6ce677e39a1b502cd423ed4239bd9c86160095e75`. This is verification, not repair, a whole-Pool scan, or a performance qualification. |
| Status after retained-data damage | On installed Linux FUSE, `8330dd6d9970` discarded live status when retained-only damage made filesystem capacity calculation return `EIO`. The independently rebuilt `653deba0fab2` still reported the known owner, topology and measured physical Pool capacity in named and inventory status; filesystem capacity was explicitly unavailable. Scrub still failed for the damaged snapshot and the member was unchanged. See [the retained snapshot validation](../validation/snapshot-scrub/). Physical-accounting failure was checked at the report formatter, not injected into the live allocator. |
| Installed scrub and status after retained-data damage | On the Nix-installed `21f0e5016ae8` CLI and Linux `7.0.0-44-generic`, the damaged snapshot refused scrub in text and JSON, with no change to the member image. The live file and same-name child snapshot still verified. The named status and inventory agreed with the live FUSE mount: `statvfs` stayed available and its counters matched the clean run. The test compares the actual carrier rather than assuming damage always causes `EIO`; it still requires status to report the Pool and physical capacity if the carrier returns `EIO`. A separate installed run reported two corrupted live chunks via the two read workers without repairing them. SHA-256: retained `dfbde1f5c425ffa746343c22e2fa19f8672b47fb25d77ef6d6cc2010a7cfff39`; workers `bc339f4041acfb19b863f905ccbbc1ab6bdcd83b487fcf468e00d1b09c4b1f24`. Not a repair or hardware-power-loss result. |
| #2757 | Healthy mounted commits now inspect at most 32 reclaim entries when the queue crosses 1,024; the same owner rotates through pending entries, and the large pressure batch remains. In a single matched FUSE pair, the longest `fdatasync` under two fixed-rate bursts fell from 4.39 s to 0.22 s. Fewer writes completed within each burst (380 vs. 439 and 393 vs. 443); both runs reopened with exact bytes. Bound admission and reclaim service under sustained load next. Logical handoff is not physical reuse. |
| #2761 | Complete mounted reclaim batches with one compact B+tree rebuild |
| #2764 | The mounted filesystem owner now handles `snapshot hold`, `holds` and `release`. The FUSE acceptance test checks two owner stops, read-only inspection, and refusal to destroy until the last hold is released. This covers the mounted filesystem catalog, not volume snapshots. |
| #2777 | Receipt-backed mounted reclaim landed in `fce0ae59`/`ad008cbc`. The landed tests removed an obsolete receipt while preserving the live and retained off-primary data; ordinary two-member FUSE also preserved live and snapshot bytes across export and read-only reopen. Keep both checks in the local filesystem journey. |

### Local block volume and shared transaction owner

**Raw Store append path lookups did not close the gap.** On Linux
`7.0.0-44-generic`, matched scratch release builds `119b79a6b` and its
parent `2ce86986b` ran three 160-write pairs each via named ublk and
OpenZFS with RAM-backed loop members. Avoiding pathname classification
on the already-open append file dropped probed member `statx` calls
from 20,380 to 5,497 per owner lifetime. Without the probe, the candidate
reached 475.33 writes/s at 2.76 ms median trial p95 versus 507.84 writes/s
at 2.24 ms on the parent. OpenZFS reached 1,381.47 writes/s at 0.95 ms
in the candidate's bracket. All arms reopened exactly. The candidate
also completed 4,096 synced overwrites and a new allocation through the
original ublk descriptor, then recovered live and snapshot data after
whole-VM loss. Each separate inventory selector cut recovered its 750
acknowledged writes. This change did not alter on-disk bytes or barriers
and was not shipped. The RAM-backed comparison isolates neither media
durability nor physical flush costs. Evidence manifest SHA-256:
`ec2fec891cbc29ec7b5386c7b825ffee428d7e8d8bed16f4f7cc83cfecaddafc`.

**Named ublk: exact reopen, below the OpenZFS performance target.** The
installed default package from `35b69f59ef529a5dd39784ced50ea682a6835280`
ran three interleaved pairs on Linux `7.0.0-44-generic` against a thin
OpenZFS zvol (`sync=standard`, 4 KiB blocks, no compression or dedup).
Each trial used a fresh 1 GiB loop member, a 64 MiB volume, and 160
aligned 4 KiB direct writes at queue depth one with `fdatasync` after each
write. All six trials verified the entire volume after clean export and
fresh attach, including an unrelated guard and unwritten zeroes.

| Carrier | Median durable writes/s | Median trial p95 | Backing flushes/trial |
| --- | ---: | ---: | ---: |
| Named TideFS ublk | 65.51 | 24.24 ms | 480 |
| OpenZFS zvol | 159.31 | 11.59 ms | 162 |

Every TideFS trial was slower than every OpenZFS trial on both measures.
Timing varied across runs; guest CPU steal averaged 4.7–14.0% over the
full trials, including setup and readback. The flush counts cover only
the timed writes, not deferred work. This is a bounded block diagnostic,
not a durability-cut or acceptance pass. Comparison log SHA-256:
`8632688dbc797c33a453e827000841c9027a145d04a51bae8a0bacf248eb2a62`.

The same six-arm test on the installed `tidefs/tidefs@0ddaf677` included
`3555b917` and still reopened every byte. TideFS reached 196.25 durable
writes/s and 7.59 ms p95 against OpenZFS at 512.79 writes/s and 3.32 ms.
The timed writes still used 480 versus 162 backing flushes per arm. This
replay missed both performance gates; changes in timing between runs are
not evidence of a regression across differently loaded guests. Comparison
log SHA-256:
`be96b1ebc65a59cc19a873374269c0bf4e2037ffdc779020fe7a0b6dcd32821e`.

**Retain a detached secondary FUSE close failure across export retries.**
`f25ed83bd` records a failed final close after the secondary carrier has
been removed. A busy mount that has not detached remains retryable. Once
shutdown can proceed, a recorded close error still prevents a clean label.

The [export retry gate](../validation/power-cut/README.md#fuse-owned-pool-retain-a-detached-secondary-close-error-across-export-retries)
reproduced a false clean export on installed `1e6ae56d4`: the first request
reported the secondary member `fsync` error, but the retry succeeded and
`pool scan` showed `EXPORTED`. The default Nix install from
`3bace35c54c4292667c1e0127738a177f4aebbe5` (CLI SHA-256
`61dc95d3ab6f525e826d5c873df95ed4d9cbcf6ce0a0ff575a1ec27ec0bcfe71`)
reported the secondary close error and busy primary, then reported the same
close error on retry and left the label `ACTIVE`. A fresh Linux
`7.0.0-44-generic` KVM guest read the synced bytes from both filesystems and
the volume and exported cleanly. The busy-export, failed ublk drain, and
signal shutdown gates passed on that same package. Combined log SHA-256:
`6efe3ba9ada4145150f8d07d16f22aecb4621a92b30ece47feb6aeda6c38e61b`.
The model checks retention and label admission, not kernel unmount semantics
or durability of unsynced writes.

**Drain ublk even if a secondary FUSE mount is busy at shutdown.**
`2b554bd22` waits for the attached block carrier to return custody before
closing the primary filesystem, even if a secondary unmount fails. The
owner reports both errors. A normal export still refuses a busy block
attachment before changing mounts.

The [dual-failure gate](../validation/power-cut/README.md#fuse-owned-pool-report-failures-from-both-carriers-during-shutdown)
reproduced the missing ublk exit error on installed `dee4ebf9b`; the block
failure was visible only in the worker log. The default Nix install from
`1e6ae56d4e0b6d847d32ff60f866116e1cd28e6d` (CLI SHA-256
`abd085866e57567291961e0272dcf1cabfae6f371f41723385be625f5f5d42f5`)
reported the busy secondary and injected failed final ublk flush in the
owner's exit error on Linux `7.0.0-44-generic`. Both ublk nodes were removed
and the label stayed `ACTIVE`. A fresh VM recovered the synced data from both
filesystems and the volume and exported cleanly. The same package passed the
failed-flush and busy-export gates. The shared checkpoint-cut gate timed out
before the first acknowledgement under TCG; it passed with only the runner's
accelerator changed to KVM. Logs SHA-256:
`f6406123e286d91e0098e906178404470d097d17d75cda0ef917d7625e869a37`
(shutdown, export, and TCG attempt) and
`9cd97898d2a9e2d0641716f067da2cf12f794545aee86eae8b618be0a3d2a920`
(KVM cut). The checked model covers drain and label admission; it does not
establish Linux shutdown mechanics or durability of unsynced data.

**Clean labels after mixed-carrier shutdown.** `91f5a1f59` requires both a
successful carrier drain and a successful mounted filesystem close before
writing clean export labels. The filesystem close is still attempted after
a carrier error. The [mixed export model](../proofs/mount-admission/MixedCarrierExport.v)
checks the label admission rule, not Linux unmount or media behavior.

On installed `4241a7880`, a one-shot member `fsync` failure during the
attached ublk device's final flush made the owner and the export command
fail, yet `pool scan` showed `EXPORTED`. The exact default Nix install from
`dee4ebf9b7862b197547c86c6804b096c7f1abad` (CLI SHA-256
`cfa2b601b9e085b011f36f1297b97d63531b3d38286aac045161a2fd477908fc`)
reported the same close failure and left the label `ACTIVE`. A fresh Linux
`7.0.0-44-generic` guest read every previously synced FUSE and ublk byte
and exported cleanly. The busy-export/refusal gate and the mixed checkpoint
cut passed on the same build. Failure and recovery log SHA-256:
`b0d7988920ed70c750351485f0b7e181b9be46d010b423cb5a1c8a0b7d0f881f`.
The injection failed the final barrier after the tested payloads had already
been explicitly synced; it does not claim durability of unsynced writes.

The [Pool writeback and reuse design](design/pool-writeback-and-reuse.md) orders changes to the common path. A narrower writeback win cannot qualify stable physical space or shared admission.

Ordinary named `tidefsctl block attach` (Linux ublk) still needs OpenZFS
throughput and p95 parity at the existing durable-write contract. The cold
checkpoint repair below does not change write acknowledgment or supply
sustained block reuse.

The separate canonical-member ublk path now reuses a checked auxiliary pack
descriptor within a single range read. The selected frame reference, pack pin,
slot bounds and frame verifier still govern every row. The next request opens
and verifies the pack again; this does not change pack publication, remote
fallback admission or the durable member. The checked model is
`PackLayout.checked_pack_read_exact`.

On Linux 7.0.0-44, the same direct 12 KiB read opened four descriptors on
the control and two on the candidate. A damaged second frame fell back to
the member, then six overwrite and refresh cycles on the same device retired
12 old packs. Removal of current auxiliary copies still fell back, and the
final write reopened exactly from the member. Three alternating optimized
Cargo pairs from `99b80a38e` used copies of the same ext4-backed member,
one warm local pack and direct fio reads (`psync`, depth one, 7 seconds):

| Request | Control IOPS by pair | Candidate IOPS by pair | Control p95 (ms) | Candidate p95 (ms) |
| --- | --- | --- | --- | --- |
| 128 KiB | 67.1 / 42.8 / 53.2 | 117.3 / 92.8 / 73.6 | 51.1 / 88.6 / 100.1 | 34.3 / 41.2 / 64.8 |
| 4 KiB | 146.7 / 161.2 / 340.5 | 156.5 / 179.0 / 171.0 | 18.5 / 20.1 / 8.0 | 21.9 / 10.2 / 20.3 |

All six runs read the same seeded bytes before timing and logged no pack
fallbacks during the timing. Wide reads improved in each pair (median
53.2 to 92.8 IOPS and 88.6 to 41.2 ms p95). The 4 KiB result was mixed,
and guest CPU steal ranged from 31% to 38%. This does not qualify small
reads, OpenZFS parity, or a cache tier.

The [warm auxiliary-pack comparison](../validation/auxiliary-pack-zvol/README.md)
did not qualify the existing cache path. Canonical ublk with and without
packs and a single-device OpenZFS zvol used the same six-vCPU Linux guest,
ext4 backing, 512 KiB seeded working set, and 256 exact aligned direct reads
per size, with a full warm-up before each batch. Each of the three pack
runs reported 9,490 frame hits including warm-up and zero fallbacks.

| Request | Median zvol IOPS / p95 | Median member IOPS / p95 | Median pack IOPS / p95 |
| --- | ---: | ---: | ---: |
| 4 KiB | 1,294 / 3.36 ms | 511 / 4.12 ms | 536 / 3.99 ms |
| 128 KiB | 670 / 3.95 ms | 417 / 4.36 ms | 365 / 4.92 ms |

CPU steal varied between 17% and 38%, and the optimized TideFS CLI was a
Cargo build, not a package. This is diagnostic evidence, not a physical
NVMe comparison or a measurement of durable write performance. Keep new
auxiliary admission policy behind the performance gate. The pack path
still verifies the member catalog and map before reading cached frames;
separate that cost from pack I/O before extending it. No runtime change.

Keep the matched redo-header decode experiment unmerged. It freshly
read both sectors and reused the decode only for byte-identical copies.
The proof and four Linux redo tests passed, including refusal of different
valid headers for one generation. The original timing fixture created
append-only members, so neither binary exercised the changed replayable
decoder. Discard that comparison as evidence for or against the patch.
Both builds subsequently returned exact bytes in a traced replayable
fixture; it measured read counts, not decode time. Candidate `0501f9923`
is on `experiment/mirrored-redo-decode`; no runtime change on master.

The [warm read trace](../validation/auxiliary-pack-zvol/README.md#count-backing-reads)
separated member root and arena reads from auxiliary pack reads on both
append-only and replayable members. At 4 KiB, a pack hit saved two member
payload reads but made three pack reads (one header, two frames). At
128 KiB, it saved 33–34 member payload reads and made 36–37 pack reads
(three headers). The four or six member root reads and three or four
member arena metadata reads remained on every hit. The replayable decode
candidate changed none of those I/O counts. This traces successful 4 KiB
`pread64` calls, not physical media I/O or time spent verifying metadata.
No runtime, retention or recovery changes.

The auxiliary reader now fetches the header and first body frame together
when opening a pack for slot zero. It still checks the pinned inode, header
and exact canonical frame independently. On append-only Linux ublk this
saved one positioned read at 4 KiB offset zero, none at the two other
sampled 4 KiB offsets, and two or three at each sampled 128 KiB offset.
Member read counts and bytes were unchanged. A bad pack header sent both
requested frames to the member; a bad first body frame sent only that frame.
The [same-host zvol comparison](../validation/auxiliary-pack-zvol/README.md#first-auxiliary-frame)
remains below the performance gate; this is a syscall reduction, not a
latency or tier qualification.

Canonical non-redo members now read both adjacent descriptor slots on
each side together, then use the same pair selection. Any incomplete
side read retries the original exact, pair-ordered path. Append-only
Linux ublk traces showed two root calls instead of four at both request
sizes with and without packs. Forced short backup reads exercised the
four-sector retry and still returned exact bytes. The [zvol comparison](../validation/auxiliary-pack-zvol/README.md#adjacent-member-root-reads)
still missed the gate. No format, authority or replayable-root change.

The [interleaved canonical read comparison](../validation/auxiliary-pack-zvol/README.md#interleaved-root-read-comparison)
did not qualify the append-only pack path or resolve the effect of
coalescing root reads. The unchanged zvol throughput deviated from its
median by up to 55% at 4 KiB and 60% at 128 KiB, well beyond the 5%
allowance. All four before/after rounds returned exact data, with 36,758
pack frame hits and zero fallbacks per packed arm. Use a quieter QA
environment for another wall-clock comparison. No runtime or policy change.

**Bounded auxiliary-pack spans on canonical ublk:** [real carrier traces](../validation/auxiliary-pack-zvol/README.md#bounded-auxiliary-pack-spans)
showed 8–9 pack calls instead of 33–35 for 128 KiB reads, with no change
at 4 KiB. Damage inside a span fell back for one frame; an injected span
I/O error retried the exact sectors through the same pack. Admission and
retention are unchanged. This measures calls, not OpenZFS parity.

**Canonical volume read binding:** [Linux ublk traces](../validation/auxiliary-pack-zvol/README.md#adjacent-catalog-and-map-root-reads)
showed one fewer member read per 4 KiB and 128 KiB request when the current
catalog and map root were adjacent, with and without packs. Each sector
still has its own verifier. Short reads retried both sectors. Damage to
either one fenced the writer before pack I/O; a fresh attachment read
the restored bytes. Replayable member traces were unchanged. This measures
calls, not OpenZFS parity.

Linux auxiliary pack preparation now writes and syncs an anonymous file
before linking its final name without replacement. In the canonical ublk
test, a second-frame write error left one named partial pack on the control
and none on the candidate. The original block device and a separate member
reopen both returned exact bytes on the candidate. Six normal refreshes
still retired twelve superseded packs. Complete files left after a link are
not adopted on restart; this is not a retained-byte quota or a power-cut test.

Clean canonical ublk detach now joins the auxiliary follow worker and
retires unpinned packs from that attachment. In the Linux test, the control
left a new file alongside earlier one-shot output. Two candidate follow
attachments read through their own packs, then each retired its pack and
left the earlier output byte-for-byte unchanged. The member reopened with
exact bytes. An uncertain unlink or directory sync stops cleanup without
counting those bytes as retired. Owner loss still leaves unknown objects
alone. This is not a cache quota or a performance result.

An auxiliary pack whose name was linked but whose directory sync failed
now keeps its create-time inode for exact retirement on clean follow
detach. It cannot supply a read receipt. With a one-shot directory sync
error on Linux ublk, the control left the new pack behind; the fix retired
it and left preexisting output unchanged. The live block device and a
separate member reopen returned exact data. This does not adopt files
after a crash, enforce a byte quota, or qualify a flash tier.

A Linux ublk fault test also checks retirement after unlink. If the first
directory sync fails, clean detach retries it and counts the pack only
after the sync succeeds. A persistent sync error stops cleanup and
credits no retirements, even though the old name is gone. Both cases kept
preexisting output intact and returned exact data on the live block
device and after reopening the member. Runtime behavior is unchanged.

The auxiliary follow worker now stops making copies if it cannot confirm
retirement of a pack. In Linux ublk tests, an old pack was displaced and
its name left missing or replaced. The control wrote another pack; the fix
did not. Neither case credits the displaced pack or removes unrelated
files. Exact foreground reads and writes continued on the existing device,
and the member reopened with the latest data. This does not impose a byte
ceiling or reconcile files left by a previous process.

Two live canonical ublk attachments shared an ext4 auxiliary filesystem
with separate project limits. With `CAP_SYS_RESOURCE` removed, a 16 KiB
project refused replacement with `EDQUOT`, while a 40 KiB project refreshed
its pack. The latter stayed charged 28 KiB after unlink while the old inode
was open, then dropped to 16 KiB on close. Both authoritative members read
back exactly on the same devices and after read-only reopen. The
[carrier test](../validation/auxiliary-project-quota/README.md) checks an
external kernel limit, not a TideFS quota option or NVMe.

After a process kill left the 16 KiB project full, a fresh canonical
ublk attachment served exact member bytes with zero pack hits and zero
retirement credit. Its worker reported `EDQUOT`; it left the old inode
and bytes unchanged. The sibling refreshed on its original device, and
both members reopened with the latest exact data. This tests owner
loss without adopting stale packs, not a filesystem or power cut.

The Linux auxiliary copy worker drops `CAP_SYS_RESOURCE` before copying;
the carrier keeps its credentials. In the two-project ublk test, the
privileged control exceeded the project limit, while the patched worker
stopped at `EDQUOT`. The sibling refreshed, and both members reopened
with exact data. Denying the worker's capability change stopped copying
without stopping authoritative block I/O. TideFS still does not provision
or attest the external quota.

The Linux auxiliary follow worker abandons a copy on `EDQUOT` during
anonymous file preparation. It does not retry the same committed view,
and only a later root can restart copying. One-shot failures and uncertain
publication or retirement remain terminal. In two Linux ublk runs, one
view stayed uncached even after the operator raised its project limit;
its successor installed on the same live device and both members read
back exactly. The unchanged worker continued to bypass the successor.
The detach report counts the bypass even after recovery. This verifies
recovery under an external ext4 limit, not a TideFS quota option, physical
NVMe performance, or cluster-wide accounting.

On anonymous `EDQUOT`, the follow worker withdraws its stale installed
copy. The ordinary retirement checks
still apply; the worker does not infer that unlink freed space. In two
live ublk runs at the same 16 KiB ext4 project limit, the old inode stayed
charged after unlink while an independent descriptor held it open. The
refused view stayed uncached after close; a newer committed root installed
on the same device without raising the limit. The previous worker left
its old pack in place. The other project and independent member reopens
returned exact bytes. This does not adopt unknown files or add native
dataset quotas.

The follow worker now handles a [commit racing quota refusal](../validation/auxiliary-project-quota/README.md#commit-during-quota-refusal).
If the head advances before `EDQUOT` returns, it still withdraws its own
stale copy and keeps only the attempted root bypassed. At the same 16 KiB
limit, the control refused both roots; the fix installed the successor.
The sibling kept its pack and both volumes reopened exact. No quota policy change.

An auxiliary pack reopen must match the inode held by the live receipt,
including when the worker is preparing a mirror upload. One metadata check
provides identity, type and length; header and frame verification are
unchanged. In the live canonical ublk test, the control used the pack after
its name was replaced with a byte-identical file. The fix counted all 16
substituted frame reads as member fallbacks, read the original pack again
after restoring its name, and retired only the original. The independent
member reopen returned exact bytes. This keeps local read authority tied
to the allocation being pinned; it is not a native dataset quota or a
physical-tier performance result.

Keep auxiliary pack range batching unmerged (`1847f7d6f`). On Linux ublk,
one exact 128 KiB dense read used 6 instead of 34 positioned pack reads
and a sparse read used 5 instead of 19. Requested bytes stayed at 139,264
and 77,824 respectively. Damaging a later frame still fell back to the
member, and a separate read-only reopen returned exact data in both builds.
In five alternating pairs of 768 warm direct reads per size and layout,
median run p95 for 128 KiB increased from 6.58 to 12.18 ms (dense) and
57.04 to 66.65 ms (sparse). The 4 KiB medians improved but the pairs were
mixed. The guest averaged 35% CPU steal across the run. The trace proves
fewer calls, not a latency benefit or a storage-tier qualification.

A local final-map batching candidate passed the two ordinary named ublk
recovery regressions but did not close the durable-write gap. On Linux
7.0.0-44, three alternating pairs of direct 4 KiB overwrite plus `fdatasync`
on matched loop-backed devices gave median 5.5 vs. 112.4 IOPS and median-run
p95 of 547 vs. 13.6 ms (TideFS vs. OpenZFS). Both read back exact bytes;
TideFS also read back the final bytes after a clean detach and fresh attach.
The TideFS owner issued about 1 MiB of backing writes per 4 KiB overwrite.

A local block-granular candidate cut that to about 40 KiB and recovered the
last acknowledged range and an unrelated guard after the 201st FLUSH returned
`ENOSPC` and the owner was killed. It still missed the matched three-pair gate:
4.4 vs. 20.0 IOPS and median-run p95 of 563 vs. 98 ms. A separate traced smoke
run saw six `fdatasync` and four `fsync` calls on the member in 31 of 32 client
flushes. The candidate is not on `master`. Retest against the new raw-span
selector, then combine barriers only where recovery can select and validate
the entire committed transition. Neither run tested guest power loss or
physical reuse.

The rebased local candidate `3d7892c6` still missed parity on the newer
raw-span selector: 28.7 vs. 179.8 IOPS and median-run p95 of 54.3 vs. 10.0 ms.
Two nested Linux 7.0.0-44 guest cuts on that exact build bracketed `fdatasync`.
Fresh `pool mount` followed by named `block attach` through that owner recovered
the expected live page, an unrelated guard, and exact snapshot bytes. A new
durable write also succeeded. A direct standalone attach after reboot refused
an `ACTIVE` label without a reachable owner before any bytes could be read.
Those cuts did not interrupt publication inside `fdatasync` or exercise reuse.
Do not add a separate block recovery mode. Keep same-boot ublk disk recovery
separate from Pool recovery; normal import must decide persistent custody and
select a verifiable commit before either carrier serves I/O.

With a delegated ublk disk held open on Linux `7.0.0-44-generic`,
`bd73b3310` unmounted the ordinary FUSE filesystem and started block shutdown
before the export client timed out. `ec25a9105` makes a mounted owner check
that all delegated attachments have returned custody before it unmounts;
it shares the attachment admission lock from that check through unmount.
This includes an attach still starting and a disk still draining. Close all
block users, stop the foreground attach process and retry. The standalone
ublk safe-stop path is unchanged.

The exact default Nix install from `694d2787181e348b85b797c7b836b9fffe2aa532`
(CLI SHA-256 `f32457ebcddedfc086a8d74f0db9df2c20c2127cf2b7146a2e182fe568c1e2a4`)
returned busy promptly without changing either carrier. FUSE and the same
ublk disk then acknowledged another write. After the block descriptor and
attach closed, export succeeded. A second boot checked both changed pages
and the untouched bytes, then exported cleanly. The same build passed the
ordinary FUSE and mixed singleton checkpoint cuts. The
[model](../proofs/mount-admission/MixedCarrierExport.v) checks the admission
order; the [guest check](../validation/power-cut/README.md#fuse-owned-pool-refuse-export-with-a-delegated-ublk-attachment)
exercises the Linux lifetime and reopen. Mixed check log SHA-256:
`0c2b9e4d8f78db71a7ea8086e618b6e263e51b4b4b7441be0fa46f13e90e69b1`.

On the installed `694d27871` build, a read on an open FUSE-owned ublk
volume waited past three seconds after the shared owner was killed. Linux
was asked to retain requests for a recovery route that only the standalone
owner provides. `f4076b55e` and `51ec79c14` stop requesting recovery/reissue
for the mounted path; they leave the standalone and quorum paths alone.

The exact default Nix install from `770da9a21d3404ac55f8770dd8c98fcee16fc5e3`
(CLI SHA-256 `06a6f3e3275c6b97f825a7d311f00a6e887affb8d6a85d97cde06afb5d53c62d`)
passed the [shared-owner loss check](../validation/power-cut/README.md#fuse-owned-ublk-recover-after-the-shared-owner-is-killed)
on a Linux `7.0.0-44-generic` KVM guest. With the descriptor held across
SIGKILL, it returned no data or success; the check required `EIO` or an EOF
confirmed by a zero-capacity query. After unmounting disconnected FUSE,
normal mount and `block attach` served a new disk incarnation on the same
boot. Both carriers recovered acknowledged data, synced another update and
exported cleanly. The next boot verified both updates and untouched bytes.
The mixed busy-export, shared checkpoint cut and standalone fence/recovery
checks also passed. Owner-loss log SHA-256:
`58fd44ebedf45da32f0d612e4657aa657320777bddfcfe9277de9b2665e07596`.

On mixed-owner restart, `770da9a21` left two ublk slots after one kill.
`3e78dec20` retires only tagged, dead mounted slots whose former owner no
longer holds the slot lock. The shared control lock excludes cooperating
TideFS allocation and numeric detach during classification and submission;
Linux retains custody of number reuse. Legacy slots lacking the mounted
tag, standalone recovery and quorum attachments are excluded.

The exact default Nix install from `73c2c4250ff3ab42af05140fb1b16ff756580a6f`
(CLI SHA-256 `8452532e3a6784a7169658dc2fea867c64e070339445822eeeefc50ac606e927`)
passed `--mixed-retire` on Linux `7.0.0-44-generic`: five same-boot owner
kills with the old descriptor checked using direct I/O, one control slot
after each reattach, a live sibling preserved during allocation, and exact
file and volume bytes after a later reboot. The mixed busy-export, shared
checkpoint cut and standalone fence/recovery checks also passed. The retire
log SHA-256 is `9c69d462ee212722057edcdda0e1a1a1f6c7e3c7fe4a22556da9a8885d2c3bc3`.
This verifies reuse after closing the old descriptor, not immediate reuse
while another process holds it or serialization with raw kernel commands.

Ordinary standalone `pool export` now refuses a busy Linux disk without
interrupting it (`adaef719b`). The old installed `f3d769d86` began shutdown
with an opener held, and the export command timed out. The default Nix CLI
from `adaef719b0ff52c57948a32636886aade1c8545c` (SHA-256
`72d536cb4c69c5066a00e94d23b7b08b4ab91f2cd134652ad463aca6c35f6ba4`)
returned `EBUSY` on Linux `7.0.0-44-generic` and `7.3.8`. The original
descriptor still read the acknowledged pages on the same disk sequence. A
new direct write and fsync succeeded; after the opener closed, normal
export and fresh attach recovered the new page and unchanged guard. Both
kernels also passed the named owner-loss, fencing and same-boot takeover
checks. The Linux `7.0.0-44-generic` run separately passed ordinary FUSE
receipt-cut recovery and exact read-only reopen.

A Linux `7.3.8` VM with the safe-stop bit deliberately masked in both the
control probe and device flags returned the unsupported error, remained
writable and closed cleanly after the opener was released and the operator
signaled the attach process. This tests the missing-feature branch, not a
stock older kernel. The [compact gate](../validation/power-cut/README.md#named-ublk-refuse-io-on-a-fenced-pool-owner)
logs have SHA-256 `792f8adfc98fe02c567cf587d8981354796d08c4f56f4b2b8053b12a444b8834`
(both busy-policy runs), `995e800fa64b52f3efe8b66bacd1b1ab60999d82084e25c56601744e26fa4723`
(masked feature), and `704144f31dacc01e70477cdf36e8d56768ec6f3d8765795c4d2b493d764347f5`
(FUSE). Five new Coq checks model refusal and successful close order; Linux
enforces opener exclusion. No media-format or matched-durability performance
change is claimed.

**Local Pool recovery after PID reuse — passed.** The installed default package
at `fba4801726d88d86153ff5cf3a0df9866acc0783` (CLI SHA-256
`fce0e19e3ce8958d33e1c8108efb2ec5b74c33d56cec80e07490c140b6f3fd51`)
recovered acknowledged bytes from ordinary FUSE and named standalone ublk
on Linux `7.0.0-44-generic`. Each guest killed the foreground after sync and
reassigned its exact PID to a sleeper that stayed alive through recovery.
FUSE reopened and exported. While ublk still owned recovery, FUSE refused;
ublk recovered the same disk sequence, verified the synced page and guard,
then closed and reopened cleanly. The baseline `e8fc61879` could not recover
with that PID occupied; a candidate that only fixed the Pool import record
reached the ublk path but wrongly refused on the kernel's diagnostic PID.

The boot-local import record binds PID to process start, boot ID and the PID
and time namespaces. Unverified scope and malformed records fail closed. A
same-tick collision conservatively remains busy. Run a development package
replacement across a clean export or reboot; there is no PID-only fallback.
The ublk adapter still pins the exact disk, checks its quiesced state and
geometry, and requires the kernel's `START_USER_RECOVERY` to accept the queue.
The [model](../proofs/host-device/PoolImportIncarnation.v) checks the projected
admission rules; it assumes the Linux queue-custody check and does not prove
procfs, kernel or carrier behavior. No on-device format changed.

The same installed package passed the interrupted-startup, standalone
siblings and mixed busy-export/reopen gates, plus the independent provider
custody gate: read-only and writable imports refused while the old provider
held its exact inode, then acknowledged bytes reopened after release. These
checks do not close the sustained space-reuse or durable-write performance
gates.

Same-boot standalone ublk custody landed in `f3d769d86`. A dead PID no
longer lets an ordinary importer or offline Pool change take a marked
carrier's lock. Recovery atomically replaces only the observed dead carrier
claim; the block adapter still verifies the exact disk before serving it.
The [custody model](../proofs/host-device/PoolUblkRecovery.v) checks the
admission and replacement rule; 126 Pool-import tests passed, including
unchanged media and lock on refused mount, export, and destroy.

The default Nix install from `f3d769d86` (CLI SHA-256
`6e86ed11c2b2c0fe4950ce315e9fe7c6130619b461710f97ae48253014ef28b2`)
passed the [installed custody gate](../validation/power-cut/README.md#named-ublk-refuse-io-on-a-fenced-pool-owner)
on Linux 7.0.0-44: after owner `SIGKILL`, FUSE refused while an opener held
the ublk disk. Named recovery preserved the disk sequence and returned both
acknowledged pages through that same descriptor. Clean close then allowed
FUSE mount and export. The earlier installed `f02fc2ebd` mounted and exported
with the opener still present. The same landed install passed direct cold
attach, error fencing, and ordinary FUSE crash recovery. This changes only
boot-local lock records, not on-disk Pool data or clustered custody.

Standalone named block recovery after reboot landed in `f02fc2ebd`. The
ordinary `block attach --devices` command can start a new disk from an
`ACTIVE` Pool when no boot-local owner or disk record remains. The existing
Pool import takes an unclaimed lock atomically; the Pool Runtime verifies
and recovers the canonical root before serving. Exact same-boot disk recovery
and live-owner routing remain separate. No new command or on-disk encoding.
The checked [attachment model](../proofs/host-device/PoolUblkRecovery.v)
separates fresh admission from orphan recovery; 125 Pool-import tests passed,
including unchanged media and lock on refusal of a live or stale record.

The exact default Nix install from `f02fc2ebd` (CLI SHA-256
`fbfa8a9856e602c2cd84d64300bba54b46ae1fcf2dbf8f7476ee6a9fe0b138a1`)
passed the three-boot [fenced-owner gate](../validation/power-cut/README.md#named-ublk-refuse-io-on-a-fenced-pool-owner)
on Linux 7.0.0-44: the failed final barrier returned `EIO` on subsequent
write and flush, then a direct attach with no FUSE recovered both pages and
persisted a replacement, which reopened with the guard unchanged. The prior
`0817174f1` package refused the same direct cold attach. The exact landed
package also passed idle close, same-boot recovery of two same-capacity
Pools without crossing disk identities, `ENOSPC` followed by owner loss,
and clean ext4 detach/fsck/reopen. The guest cut is not physical power loss.

On `8eede3ac`, a Linux 7.0.0-44 guest cut after an acknowledged `fdatasync`
recovered the exact live page, guard and snapshot through ordinary Pool import
and named ublk attach. A second cut stopped the same production binary after
the replacement Pool root payload crossed the member's `fdatasync`, before
its placement receipt was written. Fresh `pool mount` succeeded, but the live
owner refused `block attach` because the committed volume was missing from
the catalog. The older receipt could no longer read the overwritten root,
and the permissive root read treated that as an empty catalog. Keep the
receipt-selected predecessor readable while staging the replacement. Verify
this cut before combining syncs or giving any predecessor space back to the
allocator. Neither cut demonstrates live physical reuse.

The named ublk recovery fix makes ordinary import select the exact bytes
named by the current verified Pool receipt, even when a newer raw append
shadows them. A cold writable retry uses those bytes for rollback if the
indexed replacement fails its payload checksum. On `38ec2cfa` with 4 KiB
range writes and shared immutable preparation, three disposable Linux guest
cuts recovered the expected live page, guard and snapshot through normal
`pool mount` and named `block attach`. They cut before the replacement
receipt, after acknowledgment, and before the receipt with 16 bytes of the
replacement payload deliberately damaged after stopping the guest. The raw
framing was left intact. Each cold recovery could make another durable write.
Receipt-copy divergence and sustained block reuse were not exercised.

**Unequal raw member sizes.** `61d7bd262` uses actual eligible append
credit for fresh single-copy placement, regardless of original member
size. The shared receipt and publication reserve, retained placements,
and multi-copy policy are unchanged. The checked
[`RawPayloadBalance` model](../proofs/local-root/RawPayloadBalance.v)
shows that charging the more open of two tails leaves at least as much
minimum credit for the next shared receipt. Fourteen focused store tests
passed, including strict receipt and payload recovery on unequal members.

The exact default Nix install from `bf1ffb3a0bf15fe9a14fbd8ba559e7c37f55d6e5`
(CLI SHA-256 `d3792f0934e87b8a8af4f943ad56d5a2893f739f74900cc5124b0efedc753e45`)
accepted and synced 143 MiB on a 64+96 MiB raw member pair with Linux
`7.0.0-44-generic` ordinary FUSE, up from 82 MiB on `b8744374e`.
The 64+64 MiB control stayed at 115 MiB. Both landed runs refused the
next write with `ENOSPC`, removed the refused file and synced its parent,
passed live integrity, exported cleanly and reopened byte-exact in a
fresh guest. The mixed FUSE/ublk checkpoint cut also passed. Unequal-pair
log SHA-256: `9019ff93a9ca969c2260a6eff8394372ae098e221e43197679b43dfb76ed65af`.
This does not qualify whole-transaction admission or physical space reuse.

**Taken — session six:** ensure ordinary FUSE commits and exports at the
append limit. Reserve the per-member space needed to finish filesystem
publication; don't spend it on payload or retry writes. Session two owns
shared FUSE/ublk payload admission. This does not claim named volume map
staging, idle reclaim scheduling, or physical extent reuse.

The exact installed `c1804b3ff` package passed both
`--ordinary-fuse-pressure` arms on Linux `7.0.0-44-generic`. The 64+64 MiB
pair synced 115 MiB and the 64+96 MiB pair synced 143 MiB. Both refused the
next write before acceptance, passed live integrity, exported cleanly and
reopened byte-exact in fresh guests. This retest does not cover snapshot
publication, sustained refill after unlink, or a full-member crash.

**Mounted filesystem snapshot retention and raw-singleton admission.**

The installed `c1804b3ff` control refused its seventh distinct filesystem
snapshot on a healthy mount as corruption. `b4f2896ef` uses selected,
verified snapshot roots for mounted retention without changing the six
slots reserved for destroy-job traversal. Coq checked the retention rule
in `14433b663`; it assumes a complete selected-root walk and does not
model the allocator. Fourteen filesystem snapshot integration tests passed.
The three unchanged reclaim failures above remain open under session three.

On December 9, 2026, the exact `b4f2896ef` Nix package (CLI SHA-256
`e3084224a07b08ff8ca399737f9a495d923b63d0342db03dce28a586e3d3523f`)
passed `--ordinary-fuse-snapshots`, `--ordinary-ublk-prefix`, and
`--mixed-export` on Linux `7.0.0-44-generic` in KVM. The snapshot gate
recovered eight named snapshots and the latest synced live file after a
whole-guest cut, deleted one name, exported, then verified the seven
survivors and the missing name on a fresh read-only boot. Snapshot gate
log SHA-256 `5e56272cec9b8bc7153bce37d658b3c4d7bb25f4a64cca391e7a11700818492f`.
This covers retained roots and guest cuts, not physical power loss.

The `b4f2896ef` control on a 16 MiB raw member reported `ENOSPC`
after writing 88 more member sectors with an accepted ublk write held open.
The [admission model](../proofs/local-root/VolumeResizePublication.v) in
`31c7f2f72` checks that an unfunded, quiescent snapshot leaves the prior
name and append frontier unchanged. `9b45b9ae2` prices transaction metadata,
paged reclaim changes, typed roots, and selector together through the Pool.
Any dirty source still needs its separate durability barrier.

The exact installed `153cb5c9f` (CLI SHA-256
`b24bb3233dde5b9a25cf7fd94aa8d6aa39ed1ca27101e5b5584f0ed3eeb62683`)
passed the mixed filesystem snapshot pressure gate on Linux
`7.0.0-44-generic` in KVM. After 1,648 synced ublk overwrites and 68 synced
FUSE overwrites, 21 further snapshots succeeded. The first refusal wrote no
member sectors; the held ublk write synced on the original descriptor.
Both carriers, retained snapshot bytes, and exact snapshot names matched
on a fresh boot after clean export. Gate log SHA-256
`65e7158ea9101614af3cfcf4f7051a614904b28529958d4488828eb5e2ae9cff`.
The same package passed the eight-snapshot VM cut, the named ublk
preselection cut, and busy-export refusal followed by exact cold reopen.
This does not qualify mirror admission, sustained reuse, or physical
power-loss behavior.

**Mounted filesystem snapshot admission on a healthy raw mirror.**
The `153cb5c9f` control on two 12 MiB members accepted a held ublk write
and then selected 103 filesystem snapshots. The next snapshot refused
without writing, but the original ublk descriptor could no longer `fsync`
(`ENOSPC`). No durability acknowledgement for that write was observed.

`8326bfa98` charges the exact mounted snapshot append plan and preserves
held logical data credit on each member before writing either one. The
[model](../proofs/local-root/VolumeResizePublication.v) in `3a71f4ed5`
checks refusal and held-credit preservation given exact member costs;
it does not prove selector or device ordering. A raw-member regression
also checks both frontiers and the held volume on unequal members.

The exact installed `7d643db85` (CLI SHA-256
`77da8fb723511db0700b5c4547ffdfd58e7597cc8ac1135b9c4413bcb83a8b68`)
passed on Linux `7.0.0-44-generic` in KVM. After 128 synced ublk overwrites,
16 synced FUSE overwrites, and 70 successful additional snapshots, `new70`
returned `ENOSPC` without a sector write on either member. The original
ublk descriptor then synced. Clean export and a fresh boot verified both
carriers, the retained file, and the exact snapshot names. The replay used
a host timeout of 420 seconds after the original 220-second run expired
just after the held sync; no acceptance checks changed. Successful run
log SHA-256 `c0570965e726b3e91a35ae41841f37ef717618da0f76a775d7154bd27f57b5e3`.
Degraded placement, wider layouts, sustained reuse and physical power loss
are not qualified by this check.

`40ac65b5` checks the next raw reclaim-queue delta before staging it. A
refused delta leaves the prior queue syncable; all 25 raw-member tests passed
on `e10153a9`. On that same build, three ordinary FUSE runs on two 64 MiB
loop members returned `ENOSPC` and reopened with all 94–102 acknowledged MiB
intact. Two exported cleanly; one required owner termination. This fixes
queue admission, not full-pool export.

`df84a3a5` keeps an accepted buffered write and its inode together when
immutable preparation fails. The regression on `d0bab69d` checks that
retry commits the unchanged bytes of two accepted inodes. On the exact
build, two ordinary FUSE runs on two 64 MiB Linux loop members first saw
`ENOSPC` on file sync. A subsequent close either succeeded or returned
`ENOSPC`, not `EIO`. Both runs refused clean export and required owner loss
before read-only reopen; all 95 and 104 previously synced files matched,
respectively. This verifies error handling and prior-data recovery, not
successful commit at the limit.

`23ba04c2` uses remaining append bytes to place each immutable payload or
shard, after charging the entire batch's placement receipts to every authority
member. The regression fills one member until it can only take receipts: the
oversized batch refuses without advancing either member or the receipt
generation, and the feasible batch places on the sibling and reopens exactly.
Eight prepublication tests passed on the landed commit. On two ordinary FUSE
runs with two 64 MiB Linux loop members, the landed build recovered all 104 and
97 file-and-directory-synced MiB after owner loss. Both next file syncs returned
`ENOSPC`; the pending bytes were still readable and neither export succeeded.
An unloaded sibling is no substitute for space for metadata and receipts on
all required members. The gate remains refusal before accepting work that
cannot finish, clean export, and exact readback on fresh import.

`521927cc` plans immutable filesystem root objects and their canonical Pool
checkpoint together. The raw-member regression refuses oversized publication
without advancing the record frontier, reopens the predecessor, and publishes
and reopens a fitting successor inside the existing payload reserve. All 42
PoolRuntime tests passed on the landed commit. On two ordinary FUSE runs with
paired 64 MiB Linux loop members, the landed build recovered all 95 and 108
file-and-directory-synced MiB. At 108 MiB the next write returned `ENOSPC`
and both exports were clean; at 95 MiB the next write was accepted, file sync
returned `ENOSPC`, and export refused until owner loss. The commit reserve
at publication does not yet reserve the earlier file writeback.

`6e9f6e7b` stops advertising ordinary append capacity when a raw authority
member cannot fit one new placement receipt. A two-member fixture previously
advertised 1,502,478 bytes even though the next single-object batch refused;
it now reports zero, leaves both member frontiers unchanged and reopens the
prior object exactly. On the exact landed release CLI, three ordinary FUSE
runs on paired 64 MiB Linux loop members returned `ENOSPC` on the next
write after 85, 90 and 107 MiB of file-and-directory-synced data. Live
integrity, both exports and every byte after read-only reopen passed. Named
ublk refused overwrite 60 on write, recovered the last flushed page and its
guard after owner loss, and exported. The two-pool same-size recovery control
also passed. These are Linux carrier results, not power cuts.

`952b479b` balances fresh single-copy payloads across the eligible, equal-size
raw members by remaining append space. Receipt copies, the commit reserve,
and the placement of retained objects are unchanged. The raw regression
forced keys toward the smaller tail under the old hash choice; the new plan
kept the tails within 96 KiB, and all staged objects reopened through exact
receipts. All 11 prepublication tests passed at the landed revision. On that
same release build, three ordinary FUSE runs on paired 64 MiB Linux loops all
synced 108 MiB, refused the next write with `ENOSPC`, passed live integrity,
exported twice and read back every byte after read-only reopen. The two
ordinary named ublk recovery tests also passed: overwrite 60 was refused on
write, and the previous flush and its independent guard survived owner loss.
This closes the equal-size single-copy capacity regression for that workload,
not whole-transaction admission, mixed-geometry balancing, or physical reuse.

`939b3882` makes the ordinary FUSE regression require that the next write
returns `ENOSPC` before any accepted file or directory sync can fail. The
exact landed CLI passed on paired 64 MiB image members and recovered all
108 MiB. On paired Linux loop devices of the same size, an unlink and
its directory sync also succeeded after the write refusal. Read-only
reopen still omitted the deleted file and recovered the other 107 files;
live integrity and both exports passed. The test did not reclaim physical
space or simulate a power cut.

**Taken — session three:** make space reuse repeatable on ordinary raw Pool
members under the shared Pool commit. The first target is a fixed live set
with an old snapshot on a small real member: keep overwriting through several
member capacities without reopening, then recover the acknowledged live and
snapshot bytes after a power cut. This does not take over upper-layer write
admission, either carrier's performance work, or clustered quorum recovery.

The December 9, 2026 filesystem unit run on unchanged `61f09acaf` passed
53 snapshot tests and failed three: neither
`snapshot_deadlist_snapshot_delete_enqueues_candidates_and_persists_work`
nor `snapshot_deadlist_clone_delete_enqueues_last_shared_root` observed
new queue entries, and `safe_reclamation_after_releasing_either_snapshot`
reported zero tombstoned keys where its fixture expected some. The same
assertions failed on `87b251933` and the mounted snapshot retention
candidate. This does not show that live data was lost or that released
space is reusable. For the existing reclamation work, check exact released
records and the selected checkpoint to tell already-retired records from
work that was never nominated. Do not waive the protection or reuse checks.

On a canonical raw singleton, `b6c5a1c0e` puts a removed snapshot or
clone's immutable objects into the mounted reclaim queue. The earlier
receipt-bound queue held these candidates without replacement receipts, so
it could not drain them. Deletion stages the nominations with the mutation;
the checkpoint still authenticates the selected and retained roots before
omitting anything. A surviving clone does not release its source. Existing
legacy and mirrored paths are unchanged.

The `d44ba7956` regression on a 64 MiB Linux loop member found the released
chunks in the mounted queue after read-only reopen, then found neither their
raw births nor their current receipts after the worker selected an inventory.
The parent control failed because deleting the last clone did not nominate
those chunks. Separate strict and writeback FUSE runs used `tidefsctl
snapshot destroy`, issued 16 synced create/unlink cycles, killed the mount
owner and reimported read-only. The deleted snapshot stayed absent; the live
file and surviving snapshot matched byte for byte. Rocq checked the
selected-root exclusion rule, not the Rust or device-ordering implementation.
This does not establish sustained full-member reuse or performance parity.

`6d4572c48` also lets the Pool checkpoint retire obsolete filesystem
snapshot descriptors and their placement receipts. The Pool uses its
selected history for these descriptors; the mounted filesystem still owns
reclaim for source roots and file contents. The `f55a4d833` regression on
a 64 MiB Linux loop member found both removed descriptors absent after
read-only reopen and verified the retained descriptor and file bytes. The
parent control kept an obsolete descriptor. All 71 Pool runtime tests
passed; Rocq checked the exclusion rule given authenticated references
and exact, unheld pairs. It does not check the device writes.

`aa2479db` makes the raw checkpoint select a write range outside the prior
inventory, replay prefix, stop header and retained locations. Its two verified
selector writes precede successor appends; each window has its own record
epoch. The raw-member test in `3a8f5047` wrote 6,662,054 framed bytes through
29 windows on a 1,331,200-byte member, repeatedly returned to lower addresses,
and reopened with the live guard and an exact held predecessor. It also
refused an old-window frame with the expected record sequence. This test
rotated obsolete reclaim metadata, not filesystem or volume payloads.
Five ordinary FUSE lifecycle and two named ublk recovery tests passed; the
ublk exhaustion case still refused overwrite 60 and recovered the last flush.
The full object-store suite had the same four failures as its unmodified
base. No guest power cut or performance qualification was run. Connect
semantic and placement retirement and schedule checkpoint work under ordinary
load before claiming a stable-capacity operator path.

`a6747713c` lets a committed filesystem deletion retire the exact raw
payload and receipt records on supported Pool members. An ordinary DELETE
still only hides the key. An exact hold survives a retirement and reopen;
a later PUT of the same key is not retired. In `f35e8f4de`, ordinary FUSE
created and synced a file, unlinked it, and exported. An explicit member
checkpoint omitted that file's old payload. The read-only mount and snapshot
extraction both returned the guard bytes unchanged. Six mounted and two
ordinary named ublk regressions passed on the same VM build. The ublk
exhaustion test still refused overwrite 60 and recovered the last flush.
Online reuse now moves retained raw records out of the next append range
before selecting it. The predecessor keeps its inventory and every exact
record until the new selection is durable. The ordinary single-member FUSE
regression synced 192 MiB of incompressible create/unlink writes on a fixed
64 MiB image without export or remount. The raw selector advanced from epoch
1 to 20 and repeatedly returned to earlier offsets. After killing the mount
owner, read-only reimport returned the last synced file and the live guard;
snapshot extraction returned the original guard byte for byte.

A separate nested Linux guest on the same VM synced 140 MiB on a 64 MiB
member, advanced to epoch 13, then lost the whole guest at its acknowledged
boundary. A fresh boot recovered the last synced file and both guard views.
This was an abrupt stop at the virtual block boundary, not a physical-drive
power cut. Exact-address and first-selector-copy cut cases were checked on
private images. The Rocq models cover staging disjointness, retained identity,
and safe selection; they do not prove the Rust implementation or device I/O.

`556fb400` allows the ordinary singleton raw cleaner to omit superseded
Pool checkpoint payloads, receipts, and their eligible exact reclaim rows
in the same inventory selection. If the receipt needs an older payload for
recovery, it keeps that history. The `67f19975` regression raises the mounted
run to 320 MiB on the same 64 MiB image. The lease-integrated candidate passed
that FUSE run after owner loss and all three ordinary named ublk recovery
cases. A separate integrated candidate recovered the last acknowledged file
and both guard views after a whole-guest cut at 320 MiB. An earlier unpruned
build refused the 269th MiB write; the first pruned build still refused the
406th. This is not a sustainable-capacity or throughput result.

In the older build, the selected inventory after about 310 MiB held 618
versions (3.8 MB of payloads) of the orphan index: a last-link unlink with no
live handle left a marker for an inode it already removed. `507321414` now
keeps markers for retained zero-link inodes only. It also makes last close
publish the deletion even when no directory entry changes, before retiring
its marker. Closed-file unlinks still enqueue reclaim before root publication.
The 101 focused filesystem tests and both FUSE tests passed on the same
source: handle reads survived unlink, last close left only the root at
read-only reopen without recovery, and a member checkpoint omitted the deleted
payload but preserved the snapshot. The exact `67f19975` revision separately
passed the 320 MiB FUSE run, the three named ublk tests, and the 320 MiB
whole-guest cut.

The matched 512 MiB turnover attempt on a 64 MiB image did not reach the
cut. The orphan-fix image hit `ENOSPC` on write 158; its immediate parent
last reached selector epoch 40 at write 313 before also running out of space.
The failed orphan-fix checkpoint still indexed about 28 MiB of file chunks
and the filesystem reclaim queue held 312 entries. The successful 320 MiB
runs are not a reliable floor. The mounted idle path returns immediately
after each successful checkpoint, so repeated checkpoints can prevent the
bounded authenticated unlink handoff from running.

`6d74d10c` gives the unlink handoff a turn between checkpoints without
changing protection or selection. The regression catches the old scheduling
order; the integrated build passed the 320 MiB FUSE owner-loss case and all
three named ublk checks. The landed `e29b7b6e` build also passed both mounted
orphan and snapshot-retirement cases. The longer guest run still hit `ENOSPC`
after 447 synced MiB and did not reach its crash marker. Its last selected
checkpoint held 42 filesystem reclaim entries rather than 312. Replaying the
framed suffix on a read-only copy left about 2.4 MB in the append window; even
a projection dropping every explicitly retired record had no larger aligned
hole. Repeated filesystem commits had left thousands of superseded root,
manifest, inode, directory and extent-map records plus their placement state.

Session three owns filesystem transaction metadata retirement. Derive exact
candidates from authenticated predecessor/successor roots, retain root and
snapshot protection, and give the Pool checkpoint only the lifetimes it may
omit after selecting the new inventory. Do not infer death from a magic
string, a physical address, or a gap in a transaction counter. The named-volume
owner and session three are converging on one Pool API for exact pair omission;
the filesystem supplies only candidates excluded by its authenticated roots and
keeps dedup redirects on their refcount path. Replicated retry keeps its owner.

The 512 MiB guest rerun on `ea290876` explicitly acknowledged 483 MiB before
`ENOSPC`. The per-object metadata handoff was worse (85 MiB); its failure copy
had appended 1,166 delete-authority records. A separate inventory experiment
omitted the obsolete manifests (2 remained selected rather than 966) but ran
out of append credit at 203 MiB with about 22 MiB of obsolete file chunks still
in the selected inventory. Neither experiment was shipped. The next guest run
batches verified immutable file payloads as well as metadata; a snapshot, live
guard, and the final synced file must still survive a cold guest restart.

`b8f05546e` batches unreachable transaction metadata and immutable file
payloads with their verified receipts in one singleton raw checkpoint. The
filesystem walks the current and retained snapshot/clone roots before
handing off candidates. The Pool checks receipts and held record lifetimes;
the owner acknowledges the queue only after the selector is durable. Dedup
redirects still use the ordered refcount handoff. The regression in
`6849d4981` verifies an obsolete manifest is absent after reopening with
its old durable queue while live and snapshot manifests remain readable.

The VM build at `63a56347` (CLI SHA-256
`de2a9bf9b4932a96f86a58f46143be9ce5b157feccd15ae941e2d6d41bcdbd54`)
synced all 512 MiB through ordinary FUSE on a fixed 64 MiB image, without
export or remount. The selector reached epoch 57 and reused earlier
addresses. SIGKILL of the whole QEMU guest after the final acknowledgement
was followed by a separate boot, byte-exact last-file and live-guard reads,
and byte-exact snapshot extraction. Both short FUSE regressions and three
named ublk recovery tests also passed after integration through `fe97afa7`.
Rocq checked the pair-selection and queue-retry model, which assumes a complete
protected set, exact Pool evidence and durable selector I/O. It does not
prove the Rust path or physical-drive power loss. Steady-state reuse, the
1% free-space recovery check, and matched OpenZFS performance remain open.

**Taken — session three, raw append geometry after fill:** after the pair
retirement change, ordinary FUSE on a private 256 MiB member synced and
read back 255,852,544 bytes before a clean write refusal. At 120 seconds
after unlink and directory sync, only 8,671,232 of the initial 259,510,272
bytes were available. A second fill accepted 8 MiB; both exports and exact
cold readback passed. The post-unlink selected inventory contained no file
chunks, but its append window was only 17,043,456 bytes. Improve actual
member geometry after a release, not just logical free-space accounting.
Session five retains the mounted admission path; named-volume owners retain
their reachability and queue policy.

`8c829f320` makes the raw checkpoint mover try the actual remaining
staging capacity before stopping at a preset copy budget. On a 32 MiB
Linux loop member, `bc3191b80` moved a 384 KiB live record into a 508 KiB
staging gap (including checkpoint metadata), then wrote an 8 MiB record
across the old address. Read-only reopen recovered both boundary records,
the relocated record, and the replacement byte for byte. The old planner
left the record in place on the same fixture. All 25 focused checkpoint
tests passed. Rocq checked the staging bounds, not record I/O. This fixes
one missed fit; it does not establish sustained full-member reuse.

`83c70828c` stages relocated records and inventory behind one member
barrier. On a 32 MiB Linux loop member, the number of flush calls between
copy and first selector fell from two to one; each selector kept its own
flush. The relocated record and its 8 MiB replacement reopened exactly.
`60ed1f256` also damaged the staged destination: neither selector was
rewritten, and cold reopen retained the exact predecessor addresses and
bytes. All 31 focused tests passed. Rocq checked the staging and selection
predicates, not Linux flush behavior. The syscall reduction does not establish
an end-to-end speedup or sustained full-member reuse.

The subsequent `8b5438d33` Linux run of the unchanged six-copy FUSE gate
on 256 MiB loop members still wrote 257,687,552 bytes and 61 full files
on pass one, then zero bytes on pass two in both modes. The `blob-055`
metadata assertion stopped both runs before recovery. This rules out the
staging ceiling change as a mounted refill fix for this workload.

`c819b45cf` applies the import path's bounded paired PUT framing read to
live checkpoint replay. The 64 MiB Linux loop regression `418134269`
refused a torn predecessor footer at the old selector epoch, then recovered
all 4,096 records and the guard after restoring the footer and selecting.
The same fixture fell from 20,522 to 14,380 member `pread64` calls, including
reopen and byte verification. The existing Rocq proof covers slice equality,
fallback and bounds, not barrier or I/O delivery. All 28 focused tests passed.

Three alternating strict FUSE pairs on separate 64 MiB loop members each
synced 128 one-MiB overwrites, advanced both selectors from epoch 4 to 15,
and recovered the exact live file, guard and snapshot after owner kill.
Median throughput was 40.25 → 40.14 writes/s and median run p95 was
66.11 → 66.24 ms (serial → paired). This removes replay read calls and a
separate scan mode; it does not demonstrate a mounted speedup, whole-guest
power loss, or OpenZFS parity.

`837685ddf` charges the full rewritten raw store accounting manifest when new
dataset IDs join, and no manifest write when membership is unchanged.
The Pool's quote and the flush use the same listing builder. On a 64 MiB
Linux loop member, `d83e29955` refused the oversized publication before the
append frontier moved; a smaller retry reopened read-only with the selected
root, exact data, and all 513 accounting records. Restoring only the old
quote failed the refusal check. Rocq checked the modeled charge, not the
Rust path or member I/O. This does not change mounted ingress or solve
sustained full-member reuse.

`b524af395` drops older receipt-generation markers from a singleton raw
checkpoint only when the Pool verifies its converged current marker and
no exact location, snapshot pin, or reclaim obligation holds the old
birth. The 64 MiB Linux loop regression `e22e3f77f` distinguished the old
build that retained those markers. The new build kept the ceiling and
canonical root on cold reopen, allocated a receipt above the old ceiling,
and refused reopen after the newest marker was damaged. The 33 focused
checkpoint and receipt-generation tests passed. Rocq checked preservation
of selected and held births under the filter, not recovery I/O. This is
small metadata reclamation, not a full-member reuse fix.

The installed integrated release `1354b5103`, also including `bd7bbc4c8`,
reran the stock full-copy gate on separate 256 MiB Linux loop members.
Strict and writeback each wrote 257,687,552 bytes and 61 complete files
on pass one, then zero bytes on pass two before the `blob-055` metadata
assertion stopped the run. In separate `--first-write` trials both modes
returned `ENOSPC` on the first 128 KiB write to `blob-000` after a successful
truncate. Neither workload reached its cold-recovery gate. The release
CLI SHA-256 was
`b254b743f75c7a9adcdc03866bf989be6e87f88b5236fc2e45181ab4446b8e90`.

A private copy-on-write raw control inventory (`78800e5d`) staged changed
pages in predecessor-free extents and kept unchanged pages at their old
addresses. On a 64 MiB Linux loop device, the test (`1d57acd5`) changed one
of two pages. Damage before selection left the predecessor readable;
damage after selection refused reopen. Rocq checked the disjoint-extent
properties, not the allocator or I/O. The 256 MiB mounted fill–unlink–refill
fixture wrote 255,852,544 bytes per fill, returned 259,416,064 of 259,502,080
available bytes within five seconds, and passed both exports and exact
cold readback. With the live files retained, both strict and writeback
still wrote zero bytes on copy two and refused the first 128 KiB write
after a successful truncate. Keep the layout off `master`: staging fewer
inventory pages does not make the complete data and publication request
fit the existing single append range.

Session three is replacing the singleton raw allocator's one-window search
with selected, disjoint append ranges and one ordered replay frontier.
A range transition must be bound to the current epoch and exact next birth;
a torn transition must not allow replay to jump an unverified prefix. Keep
whole framed records and whole funded Pool batches in their assigned range.
The allocator owns those addresses and transitions, not mounted namespace
publication. Validate with the six-pass loop companion, selector and range
cuts, and the matched fsync benchmark. Session five retains the mounted
publication and admission path; this does not claim a new product mode.

The `16d5cfbbd` replacement check now refuses insufficient raw tail before
appending an ordinary replacement on one Pool member. The exact Pool
regression observed unchanged frontier and receipt generation and exact prior
bytes after reopen on a real Linux loop. The installed control still wrote
zero bytes on its second fill in both FUSE profiles. Neither the wider
byte-granular relocation nor a separate aggregate reserve prevented the
third-fill shorts on the workspace branch. Keep those experiments unmerged.

**Taken — session five, mounted `generic/077` space reuse:** finish both
copy passes on the full 256 MiB carrier, including the first replacement
write after truncate releases space. Preserve the inode, ACL and unrelated
files through the rewrite and owner-loss recovery. At `6cc3fcf7` both FUSE
profiles synced a successful truncate but refused the next 4 KiB write.
The zero-length rewrite queued 33 obsolete content objects on each profile.
In a disposable trace, the strict raw checkpoint could project 981 removals,
but its largest successor was 6,336,512 bytes versus a 6,776,645-byte current
tail; it refused to select the shorter window. Neither window had data
credit. Keep admission on real credit and coordinate the release/geometry
boundary with session three; this claim does not replace raw selector or
protection ownership, or session two's retained partial-chunk work.

Session five owns mounted file and directory admission for this row. Budget
publication before acknowledging new work; a clean refusal must preserve
previously accepted changes. This excludes session six's Pool catalog rename
and dataset creation, and leaves raw free-space inventory, protected locations,
and checkpoint selection with session three. Mounted admission needs the raw
planner to distinguish clean no-fit from an uncertain write, and to account
for control records separately from the space held for ordinary data writes.

A guarded foreground retry on the existing allocator settled the truncate
but still refused the first aligned 128 KiB write in both 256 MiB loop-backed
FUSE profiles. The checkpoint considered all 15 obsolete pairs. Its largest
candidate was 7,413,760 bytes, below the 7,703,734-byte predecessor tail.
Both are below the 8 MiB ordinary-write reserve, so accepting the smaller
window would not grant the write either. No checkpoint was selected or
recovery check reached. Keep this retry off `master`.

A private demand-aware handoff found an 11,632,640-byte range by relocating
retained records without lowering the reserve. Both 256 MiB loop-backed FUSE
profiles wrote the first 128 KiB after truncate without remounting and
verified the bytes, metadata, and guard file after killing the mount owner.
A follow-up settled the file's accepted prefix only after a typed raw-space
refusal, then priced an aligned append against the selected prefix. It
reduced short files on copy two from 28 to 7 in strict mode and from 25 to
14 in writeback mode. Neither profile completed copy two. Keep both
prototypes off `master`.

At the first mid-file refusal, the 3 MiB prefix committed, but the next
128 KiB write and its publication required 8,783,450 bytes of append range.
The captured projection at record 4689 had at most 8,694,041 bytes left
after subtracting retained records and checkpoint metadata, even before
alignment and the stop header. No contiguous placement can fund that
request with those retained records. A wider search over the same layout
will not help. A second projection at the same cut included all five queued
retirements. It had 8,791,520 bytes in aggregate, but none of the 63,257
aligned candidate windows could fund relocation. Even with perfect packing
across every predecessor-free staging extent outside the candidate window,
the closest cut was 38,413 bytes short. This rules out a larger contiguous
window at this cut, not an earlier release or a different layout.

The mounted request contains two large frames: a 131,340-byte data record
and a 95,652-byte filesystem transaction manifest. Including both matters:
a data-only placement can admit a write that cannot publish. Charge the
remaining manifest, metadata, receipts and barriers as well as independently
funded next-checkpoint workspace. Do not waive the data floor just because
these two frames fit. The mounted check still fails on copy two.

A private mounted manifest experiment reused pages from the authenticated
predecessor without changing the signed logical manifest. Both FUSE profiles
passed the first write and owner-loss recovery, including metadata and the
unrelated guard file. Strict mode still left eight files short on copy two.
At the first mid-file refusal, reusing pages saved 85,113 bytes of append
demand. The closest aligned window in the new layout still lacked 68,902
bytes of relocation workspace, even assuming perfect packing across every
eligible staging extent in the all-candidate projection. Keep the storage
change private. A smaller manifest is not a substitute for funding the next
checkpoint before admitting more data.

The mounted side must describe the ordered framed content and required
publication before enrolling the request. The allocator must find disjoint
placements for the complete sequence and preserve the next checkpoint
workspace. Clean no-fit preserves the selected frontier and prior accepted
work; uncertain selection fences mutation. A verified handoff still needs
admission against the successor, not the predecessor's quote.

With the `9ea34b7` truncate fix, both FUSE profiles exported the 256 MiB
scratch Pool after the pinned row. Writeback still returned `EIO` during both
copies, and both profiles refused the companion's immediate 128 KiB write
after a successful truncate. A diagnostic build without allocator changes
traced two writeback failures to the immutable Metadata batch. The first
needed 35,320,985 bytes for placement receipts alone with only 8,012,640
bytes in the append window. Neither the append head nor the next record birth
moved. The ordinary create then rolled back the group, including earlier
acknowledged inodes still referenced by the mount.

A private build moved the operation-count trigger before empty file and
directory creation. It preserved earlier replies in a fault-injected native
regression, but on both mounts the unchanged dirty group was too expensive
to retry: neither pinned run finished within the 285-second bound, and the
128 KiB probe still failed. Do not ship that threshold-only change. Reject
an unfunded group before it grows, accounting for the actual framed Metadata
objects and receipts as well as root publication. A receipt-only lower bound
can prove a refusal, but it does not prove a grant or furnish reclaimed space.

The pinned row on a disposable split-layout build on Linux 6.8 reached both
copies and matched expected stdout. It did not pass the correctness gate:
writeback reported input/output errors during both copies, and both scratch
exports refused with `ENOSPC`. The same build passed the independent first
128 KiB replacement and owner-loss recovery check in both modes but failed
sustained replacement. On the strict trace, a publication retry cleared the
first geometry refusal. A later dirty group needed about 74 MB of publication
records and the largest candidate window was only 28 KiB. Changing which
reserve one retry can spend does not bound the cost of the acknowledged group.
Do not merge the split-layout experiment as a fix or close the row.

On the unmodified `938387d6` Linux FUSE CLI, both profiles copied
257,687,552 bytes on pass one and zero bytes on pass two. Cross-device
clone and `copy_file_range` returned `EXDEV`; the first 128 KiB write
after each `O_TRUNC` returned `ENOSPC`. The same fixture on ext4 copied
229,113,856 bytes on each pass, also reporting real exhaustion at the end.
On the installed `6994295a` Nix package on Linux `7.0.0-44-generic`,
the independent six-pass loop-member replay still stopped on pass two in
both FUSE profiles. Each first pass copied 257,687,552 bytes and 61 complete
files. Each second pass copied zero bytes and failed the replacement
metadata check for `blob-055`, before the owner cut or cold recovery check.
These runs establish the user-visible failure, not its first failing
syscall. Session five owns mounted write admission; session three owns
raw append workspace. Repeat both profiles through all six passes and
cold recovery after the combined fix.

The same package independently completed the separate 4,096-sync named
ublk replay and recovered exact live and snapshot data after the VM cut.
That pass does not qualify near-full FUSE. Pressure sequence SHA-256:
`59fb3347efc0d3ff1a04da4751aba06f6b8783c879752e8df8a83dbe28abf38d`.

A disposable foreground checkpoint let TideFS rewrite most bytes on pass
two but still left previously complete files short. For the first such file,
1,835,008 accepted bytes held all but 94,820 bytes of append credit. Committing
that prefix spent the remaining data credit. The next exact projection
could drop 66 obligations, yet its largest candidate was 7,995,392 bytes
against a 7,997,283-byte remaining tail, both below the existing reserve.
Publishing the omissions alone did not make the next write admissible.

Session three: preserve the singleton pair-deletion claim. For this
reproducer, the mounted side needs a way to ask for a **specific minimum
post-reserve append credit** before making the next write live, not just a
checkpoint attempt. The next geometry question is whether more
than one predecessor-free staging range can carry the needed copies. Please
coordinate any work on that candidate packing; keep exact held extents and
both selector barriers. Do not spend the metadata reserve or count queued
objects as credit. This result is not the mounted reuse acceptance gate.

After `c346ab6b`, an unmodified `e0d776dc` strict mount still left all 72
files empty on the second pass. At the earlier first-file refusal, captured
predecessor-free staging totaled 9,424,896 bytes. An offline whole-record
packing witness exposed an 8,515,584-byte aligned window by moving 512,975
bytes into 19 ranges outside it, without taking any held address. A
multi-range prototype rewrote 252,444,672 bytes, but 13 files were still
short. A different-source ext4 reference restored the same 54 complete
files and the partial prefix on both passes; it did not reuse old content.

Neither more checkpoint turns nor resetting the queue cursor solved refill.
In a disposable retirement-only test, one handoff durably omitted all 66
entries and a following handoff grew the empty window to 7,913,472 bytes.
That still left zero data credit. Do not retry those unchanged states as
if they made the request admissible. Session five is narrowing its part to
a typed pre-ingestion capacity refusal and an exact post-reserve demand.
The raw geometry claim still owns changes to actual placement and selection.

At `92d5e451` both FUSE profiles still wrote zero bytes on pass two of the
companion. A disposable build that lowered the per-window reserve and added
an aggregate cap left two previously full files short; do not ship either
constant as a fix. For session three, the geometry boundary to check is
whether a selected active window can pay the immediate framed write and
publication costs while a separate, verified workspace can fund the next
checkpoint. Workspace must remain outside the active extent and all
still-selectable records. The [funding model](../proofs/local-root/FundedRefill.v)
checks those implications and rechecks the full pending claim after selection.
It does not establish that the current allocator can provide such a workspace.
Session five retains the mounted admission path and the full-copy gate.
On both profiles, a diagnostic that published nonempty zero truncates
under checkpoint pressure wrote 232,521,728 bytes on pass two of the
unchanged companion, but left 21 previously populated files short. A checkpoint turn
at admission refusal alone left every destination empty: the reclaim path
requires quiescence, and the open group still held permits for previously
materialized data. The [truncate release model](../proofs/local-root/TruncateRelease.v)
checks the required order, not progress: only a verified truncate root can
remove the predecessor from the protection set, and only a verified
checkpoint can offer newly freed credit. This narrows the joint boundary:
request placement after the truncate publication, before admitting any
unfunded replacement prefix. The stock placement still falls short, so
neither mounted diagnostic is a candidate for release.

On `3fba13195`, the unchanged 256 MiB companion again wrote 257,687,552
bytes on pass one and zero on pass two, in both mount modes. Trying several
predecessor-free ranges for checkpoint copies, without changing when the
truncate is published, did not change that result. A private build that also
published the truncate and ran bounded reclaim before ingress accepted
250,609,664 replacement bytes in both modes, but left 14 files short.
Credit from a separate staging gap did not cure this: the corresponding
build wrote 250,216,448 bytes and left 18 short. Neither an earlier trigger
nor selecting a shorter window solely to retire entries passed. Keep these
heuristics off `master`. Session three owns the concrete choice of writable
member ranges and checkpoint workspace; session five retains truncate
publication and admission. Total free bytes, accepted second-pass bytes, and
model checks do not substitute for matching each file and reopening cold.

On VM 105, the unmodified pinned `generic/077` script ran against the
`7927f1f` strict FUSE build with a lab-only adapter for the sized scratch
format. It used a 268,435,456-byte member and matched upstream stdout, but
the second `cp` logged 63,198 `ENOSPC` messages. The row ignores the copy
exit codes and has no FUSE consistency check. Keep its verdict separate from
the companion, which still refused the exact baseline in both modes. The
first traced replacement demanded 132,642 bytes with zero data credit after
truncate publication. The next had only 69,670 bytes. Request an exact
post-reserve minimum at the allocator boundary; checking the current tail
again does not fund it. The existing root path prices canonical publication
after sealing file content, too late to authorize that earlier append.

The first failed checkpoint had a legal alternative: a private replay
moved 83 retained records (5,406,709 framed bytes) into predecessor-free
staging and used the normal selector protocol. With the stock reserve
intact, the first replacement wrote 1,179,648 bytes instead of zero, then
failed on the next write with a dirty file. That projection had at most
11,968,731 free bytes after inventory, below a 4 MiB replacement plus the
8,371,328-byte reserve even with perfect packing. Selecting a window that
funds the first write is necessary but insufficient: the next handoff must
have workspace and preserve the already admitted prefix. The replay still
left 25 files short and is not a candidate for release.

On the authorized Linux guest, session three tested two isolated inventory
slots and whole-record relocation across several predecessor-free ranges.
A fresh-member prototype copied 254,672,896 bytes on pass one and
255,197,184 on pass two in both FUSE profiles. Every first-pass file length
was restored. Both modes passed the updated companion: owner loss, fresh
writable reopen, synced guard xattr update, export and exact read-only reopen.
The prototype reserved physical space before formatting, lost about 3 MiB
of first-pass payload against the control, and used a test-only admission
trigger. It was not shipped. The same admission schedule with dynamic gap
credit left 15 files short in each mode. Trying to adopt fixed tail slots
on the existing layout preserved first-pass capacity but left the first
three populated files empty: the tail slots became available too late.

Session three is testing workspace chosen from the authenticated inventory
of an existing member, rather than assigning fixed tail addresses. The
checkpoint must leave the next descriptor a legal, distinct staging range.
Neither the writable window nor relocation may consume that range, and it
is not data credit. Session five retains the projected commit cost and
mounted retry. This is not a pass of `generic/077` or the performance gate.

At the committed first prefix, a stale reclaim cursor selected only 17 of
66 eligible entries. Considering all 66 removed another 355,567 framed
bytes from the projection but still did not fund a write. The successful
prefix commit used 1,187,626 content bytes, exactly its claim, plus 469,102
bytes for metadata and barriers. The filesystem transaction batch used
453,257 of those extra bytes. The next write needed a fresh 133,002-byte
claim under the selected prefix, not its old 131,873-byte growth delta.
`FilesystemPublicationCredit.v` checks the fresh-quote and protected-claim
rules; it does not supply the encoder's bound or prove allocator progress.
The session-five retry must take a verified geometry result, reprice under
its selected root and preserve capacity for commit.

Planning the filesystem's prepared metadata and canonical root together
still yielded zero second-pass bytes in both profiles on a private build
of `0cc5327`. That change ran after payload admission; it could not help
when the mounted writer could not admit the first payload. Keep it off
`master`. The joint-test source is commit `ef5fe4b5f`, available on the authorized
session-three VM (`tidefs-dev-6c44`) as ref `session3/refill-workspace-evidence`
in `/srv/tidefs-session3/repo`, or as `refill-workspace-evidence.bundle` in
`/srv/tidefs-session3/orphan-long-cut.qnr2Bh/live-data-geometry.MNln1O/mounted-seal.tMM791/full-copy-funded.fYUf9v`.
The commit is evidence, not the merge candidate. The same source passed
both mount profiles on the existing wire format: 257,425,408 bytes on
pass one (256 KiB below control), 258,473,984 on pass two, and every prior
file length restored, with exact writable recovery and read-only reopen.
CLI SHA-256: `e20011b3f41032c75a314583e319781fd2b68f353325b85796f6b6d4893f69ac`.
For integration start with the allocator changes, not its mounted triggers.
The integration needs a minimum framed write demand and must distinguish
verified selection, clean refusal, and uncertainty. Session five owns the
fresh claim under the selected root and the actual publication bound;
session three owns workspace geometry, row accounting and selector cuts.

A single 4 MiB truncate on the full `960d26d` carrier is a small integration
case for both FUSE profiles. After truncate and directory sync, the first
128 KiB write needs 132,642 bytes of append credit and no other payload
claim is outstanding. The one-window projection offered 7,467,008 bytes
against a 7,759,569-byte current tail, so it did not select and seven
attempts over 12 seconds had zero Data credit. Four truncates yielded a
16,891,904-byte successor and the first retry after selection wrote and
synced all 128 KiB in both profiles. Accumulating releases hides the
single-file failure: ordinary copy truncates and writes one file at a time.
Check the one-file path before the six-pass copy and cold-reopen gates.

Session three is testing disjoint raw control and payload allocation under
one checkpoint selector. A private two-ended layout that still shared a
single interval passed the immediate write and recovery in both FUSE
profiles on a 256 MiB Linux loop member. It restored every length on pass
two and left seven files short on pass three in both profiles (31 with
the tested workspace alone). At the first refusal, the projected free
runs totaled 4,096,000 bytes, but the largest run outside the checkpoint
workspace was 405,504 bytes. The placement path offered only 12,192 bytes
after publication reserve and the stop header. Trying more relocation
candidates did not change the result, and a cap based on live payload
bytes increased the short count to 18. None of those candidates is a
fix. Test separate staging, control and data runs before reducing reserve
again. The selected checkpoint must bind both runs and the one replay
sequence, and staging must preserve both predecessor prefixes.

Selecting two disjoint physical runs (one for root/control records, one
for payloads) likewise passed the immediate-write/recovery gate and
restored the second copy in both modes. Both still left seven files short
on copy three. More available bytes in one run cannot pay a claim on the
other. This candidate is not on `master`; do not turn the separate claims
into one scalar or reduce the recovery reserve to pass the copy gate.

The multi-run prototype confirmed a separate failure: 1,630,820 bytes
were free in aggregate, but none could hold the next 131,340-byte frame.
The control run still had 565,783 bytes. Both FUSE profiles left two
files short on copy two. Counting only whole frames and allowing the
control run to share a gap with a disjoint payload run restored every
previously populated file through copy three. Both profiles then left
37 files short on copy four. No attempted payload or control append
reported `NoSpace` in that run; the refusal occurred before physical
append. Counting byte-exact unaligned gaps did not fix it either. Keep
these prototypes off `master`. Increasing the number of runs, ranking by
total bytes, or lowering the control floor is not a sustainable allocation
policy.

On `fbbaacd` with refusal tracing only, the first 128 KiB replacement in
both FUSE profiles needed a fresh 132,642-byte claim, with no sibling claim
and zero writable data credit, despite 9,886,456 bytes of aggregate Pool
space. A separate native raw-member test with headroom spent exactly that
claim staging one content batch: a 131,340-byte data frame, a 316-byte
manifest frame, and two 493-byte placement receipts. Staging alone neither
selected the filesystem root nor paid for publishing it. Use the whole
batch, not its largest frame, as the minimum for a single-run allocation
under the current seal. Keep publication, recovery, and any generation
marker or stop costs funded separately. For the later-pass refusal, record
the actual batch and surviving claims against each selected run; the first
write's charge is not a bound for a longer buffered epoch.

On an instrumented `3c5829c` build, the immediate refusal in both FUSE
profiles found a live zero-length file with its shrink still unpublished.
The private retry published the acknowledged shrink before running
reclaim. The single-window planner nominated twelve omissions, but its
candidate left 7,413,760 bytes instead of the current 7,703,882-byte tail.
It did not select that candidate; writable data credit stayed at zero.
After the refused write and owner kill with no intervening sync, the
control recovered the old 4 MiB target, while the retry recovered the
selected zero EOF and exact surviving bytes, inode attributes, ACLs and
xattrs. This tests that the shrink was selected, not that an unsynced
truncate should always survive. The write still refused in both profiles;
keep this retry off `master` until paired with a funded allocator result.
Provide the current multi-run candidate as a source ref or bundle for the
joint test, so the mounted retry can book the real batch and verify the
next publication without taking over range placement.

For the joint mounted retry test, the unshipped split-run source is
`a61a63925c44e61e3b270088650e8dd725b57b7a`, VM ref
`session3/refill-multirun-manifest-evidence` in `/srv/tidefs-session3/repo`
on `tidefs-dev-6c44`. The bundle `refill-multirun-manifest-evidence.bundle`
is in the `raw-many-body-runs.nqgXUM` directory next to
`raw-first-write.PiAMz7`. Bundle SHA-256:
`155ec858d4cc699488ddd2c95c2d5f36df631cbc4d27ead38dbd075ef2ccc398`.
Use `TIDEFS_CONTENT_CHUNK_SIZE=65536` to reproduce this variant on a
fresh member. It contains diagnostic triggers and is not for deployment.

Reducing the payload chunk size to 64 KiB with a 1 MiB inventory workspace
left eight files short on copy two in both profiles. One candidate had
16,600,992 writable bytes before reserve but only 100 inventory rows;
Data admission refused rather than spend recovery rows. A 2 MiB workspace
restored the second copy, but five files were short on the third: an
181,320-byte framed transaction manifest could not fit in the two or more
remaining body gaps (228,840 bytes in aggregate). Allowing that manifest
to consume the control run did not pass. Splitting manifests into 48 KiB
pages removed that large-frame refusal, but both profiles still left
`blob-009` empty after the second copy, despite writing more bytes in total.
The allocator and retry must fund the actual complete batch and its
publication, not just the largest Data frame or reported free bytes.

The default 128 KiB variant is `787d2d4353e4079f65b0c3bdf92b8390a60ac8d6`,
VM ref `session3/refill-multirun-default-evidence` and bundle of the same
name in that directory. With the larger inventory and 48 KiB manifest
pages, both profiles preserved all initial file lengths on copy two
(257,294,336 then 258,998,272 bytes). Separate two-pass runs verified exact
bytes and metadata after owner loss, a synced guard update after writable
import, and exact read-only reopen. The six-pass attempt stopped on copy
three: `blob-000` and `blob-001` each stopped at 3,932,160 bytes. In that run
one write requested 133,602 bytes, with no sibling claim and 40,371 bytes
of usable credit. Keep this prototype off `master`; use it to test the
joint retry after a verified shrink, paying the continuation and the next
publication, not just the first append. Two-pass recovery summary SHA-256:
`04728714239963daee6acabec05332ff4413298bb763cf8e82b16a6c4a534b20`.

A same-base comparison on `1c6d361` kept the default-size split-run
placement fixed and changed only the mounted refill policy. Both policies
passed the immediate 128 KiB replacement and exact recovery in strict and
writeback FUSE on fresh 256 MiB Linux loop members. The prototype's early
drain policy preserved all original lengths on copy two, then left
`blob-000` at 3,801,088 of 4,194,304 bytes on copy three. The mounted retry
that waited for the exact 132,642-byte payload claim to refuse selected a
new window for that first write, but stopped copy two at 17,039,360 bytes
and changed `blob-007` metadata in both profiles. Do not ship either policy.

The first failed drain in that retry staged transaction metadata before a
4,034-byte mutable inline reclaim queue replacement refused. Subsequent
metadata plans saw only 7,498 append bytes, despite 11,233 inventory rows
still available. Sending the queue through the identical singleton Metadata
roster reproduced the refusal, so classifying it as control is not enough.
Continuing after a retirement that did not select a new window recovered
more space but later turned reclaim `ENOSPC` into mount-wide `EIO` in both
profiles. The mounted admission contract must keep enough control space for
the queue, typed roots, selection and recovery as well as the actual payload
batch. Refuse before staging if the full successor is unfunded; never turn a
proven pre-write refusal into a fence or ignore an uncertain outcome.

On the `787d2d435` split-run base, routing small queues through the
existing authenticated index and prefix pages made nine files short on
copy three in both profiles. Using one page for small queues and planning
transaction metadata, queue, typed roots, and selector together restored
some of that loss, but left four files short in strict mode and three in
writeback. The strict mount refused a 133,722-byte claim with 44,467 bytes
of usable append credit and 7,905,144 bytes of logical free space. Do not
ship either variant. A combined publication check prevents spending append
space on part of an unfunded successor; it does not make the selected body
runs fit the last pages of a file. Superseded queue pages and indexes also
remain a separate retirement obligation. Compact test log SHA-256, strict
and writeback respectively:
`1e1a411bb4bfc22c3f0aa3e4639955a3406ffd23b55ca3fb0865dafdfbc540fe`,
`82c0890e5cb1a933fa261a803d0a4f2648a7606109323f0d6027d5332fdf8bfc`.

A separate mounted failure was a read-only append-plan refusal when reclaim
tried to remove already completed entries from its inline queue. The
3,950-byte rewrite did not advance the member frontier, yet the idle worker
forced the mount to reopen. `DeferredInlineQueueCleanup.v` specifies why the
old queue can remain replayable after the durable handoff. On eligible raw
singletons, retain the exact queue and keep the mount writable only when
that plan proves no write began. A failed write or sync still fences.
The native regression exhausts append space on a real file member and
checks both the live and cold queue. In a separate split-run comparison,
both mounted profiles stopped emitting mount-wide `EIO` and still passed
immediate replacement with exact owner-loss recovery. Copy two remained
short at 75,759,616 bytes and failed the metadata check; the unmodified
allocator still refuses the immediate full-member replacement. The space
reuse outcome remains open.

Raw singleton checkpoints now retire superseded typed filesystem roots
(`869963933`) alongside obsolete manifest metadata, using the canonical
Pool root and its typed snapshot sources as protection. The raw checkpoint
regression (`26ffb1b4a`) verified exact absence of the obsolete object and
receipt after handoff and reopen, while the current and snapshot roots stayed
readable. The Linux FUSE sparse-extent check independently recovered 24 live
and retained files after owner loss and restored the snapshot exactly; it
was not an observed mounted omission or a physical power cut. The
128 MiB mounted overwrite pressure attempt on a 96 MiB loop member refused
with `ENOSPC` before a checkpoint was observed. This does not close mounted
reuse or qualify any timing row. FUSE recovery log SHA-256:
`2cce306741607e15b1cc75a80d617b3db66116f1745be95b5851595f7bb3b102`.

The pinned row on `dee4ebf` exposed an additional failure in the same
workload. Both profiles acknowledged a directory creation. A later
child `mkdir` returned `ENOSPC`, and the commit's rollback removed the
acknowledged parent as well as the refused child. Subsequent sibling
requests failed with `ESTALE` in strict mode and `EIO` in writeback.
The upstream row returned zero in both runs. Moving just the `mkdir`
commit before admission shifted the first stale handle to file creation
in a strict-mode control; it did not protect the acknowledged group.
Keep the prefix live across a clean refusal at any mounted admission
boundary, and do not count root-refusing space as available to writes.

A lab build from `d49b002` moved the drain ahead of both file and
directory creation. Strict and writeback then reached the second copy
without first-copy stale handles or I/O errors, but the first `O_TRUNC`
was refused. The zero-length content write succeeded; a batch of 73,664
transaction metadata objects (21,140,039 bytes before framing and receipts)
failed before root selection in both profiles. Draining the older group
safely is not enough if admission already acknowledged more metadata than
the Pool can publish. Budget that metadata independently of the payload
being replaced. The separate loop-member gate still accepted zero bytes
on its second copy; these are not passing results.

On `tidefs-dev-6c44`, the numeric-demand and alternating-bank candidate
`8e80b1f7` passed both two-copy file-backed profiles and the model-independent
selector prefix test. On a 256 MiB Linux loop member the third fill still
left files short after a successful truncate, even when total bytes exceeded
the first fill. This is now reproducible with the companion's
`--loop-member --passes 6` options. Keep the candidate off `master`.

Reducing the reserve floor from 1.5 MiB to 384 KiB restored all initial
lengths across six fills in both profiles, but the post-kill same-length
xattr update failed to fsync. In one traced writeback run the refusing
transaction had 146 metadata objects totaling 426,904 encoded bytes before
framing and receipts. In a separate traced strict run, cold import refused a
wrong-length replicated placement target. Neither static floor qualifies.
The allocator and mounted owner need to account for the actual metadata
batch and canonical publication separately from Data; the import refusal
must also be identified and reproduced before any candidate ships.

On VM 105, an independent build of `ef5fe4b5f` passed both full-copy
profiles and the writable recovery check. Replaying the same prototype
changes on `bb55773`, which includes extent-map reuse, also passed both.
With that base and geometry held fixed, replacing the early write trigger
with the exact buffered-claim refusal left 59 previously populated files
short in each profile. The rejected request was repriced after the prefix
commit, but the new write window often had less than a single request's
credit. Keep fresh pricing for readmission; begin the handoff while the
current prefix can still close and leave a usable next checkpoint. The
prototype does not yet enforce the numeric minimum passed to the allocator.
The pinned upstream row on the rebased prototype matched stdout in both
lab-adapted profiles, but the second copy still logged 982 `ENOSPC` lines
in strict mode and 751 in writeback. Neither is a passing copy verdict.

The first writer fence came from a symlink inode reservation: placement
fit the eight-byte floor, but the Pool could not append the retirement
entry for the old floor. `5941878` budgets the replacement before changing
Pool state and keeps the fence for a failed append or barrier. The exact
landed CLI exported the scratch Pool cleanly in both profiles; the upstream
row still reported copy errors. With the workspace prototype, the strict
run stopped fencing but still returned `ESTALE`. The trace recorded a
successful `mkdir` for inode 1120, then a later `force_commit` rollback
removed that same inode. The [live-prefix model](../proofs/local-root/MountedAcknowledgedPrefix.v)
separates preserving earlier acknowledgements during live refusal from
what the durable selector permits after owner loss. The workspace trace
located the rollback in a write-admission retry, before the next write had
changed the owner. The ordinary dirty-permit retry also used that rollback
path. It now commits the earlier group without undoing it on refusal. On a
Linux singleton FUSE mount, a one-shot low-watermark refusal of that retry
removed an earlier acknowledged directory before the fix. With the fix,
strict and writeback kept the directory and exact prior bytes; retry on the
same mount, sync, owner kill, and cold readback preserved the exact image.
This check uses an injected refusal; it does not show that the full device
can publish or reuse space after truncate.

A mounted zero truncate of a committed regular file on a raw singleton
now attempts to publish older work before it joins the mutation group.
Refusing that older publication before selection does not roll back an
already acknowledged directory. The [isolation model](../proofs/local-root/MountedTruncateIsolation.v)
checks the drain and selection outcomes separately. With an injected
preselection refusal, both Linux FUSE profiles retained the acknowledged
directory and exact existing file metadata and bytes, then recovered the
same inode with replacement data after same-mount retry, sync, and owner
kill. An uninstrumented full member still refused the first replacement
write in both profiles. Space reuse and unrelated mutation paths remain open.

The [full-copy recovery companion](../validation/fuse-full-copy-reuse/)
landed in `66bf76b9`. Against the installed `387161cb` CLI, strict and
writeback both copied 257,687,552 bytes and 61 complete files on pass one,
then accepted no second-pass bytes, leaving 62 files short. A disposable
rotation before replacement ingress accepted 256,245,760 second-pass bytes
but left five files short; preferring wider successors left 12 short.
Neither run passed the cold-reopen gate.

The bound in `e7bb51479` prevents a declined plain-object handoff on a
mounted raw singleton from falling into serial cleanup that can run out
of append space after root selection and fence the mount. The queue entry
stays selected for a later exact batch or checkpoint. Mirrors retain their
previous fallback; dedup redirects retain their ordered handoff. The
[cleanup model](../proofs/local-root/DeferredInlineQueueCleanup.v) checks
no-write refusal and uncertain outcomes, not Rust or block I/O.

On Linux `7.0.0-44-generic`, both FUSE profiles on single 256 MiB loop
members went from 54 `ENOSPC` and 18 `EIO` errors each on copy two at
`fba480172` to 72 `ENOSPC` and no `EIO` each with the fix. The integrated
release CLI (SHA-256
`294b0a697a9a70fd417cb093f91fb970f669ed2a92f8c6ce702a24c7486682b3`)
wrote 257,687,552 bytes and 61 full files on copy one; copy two still
wrote zero. Each profile recovered exact bytes and metadata for all 64
successfully fsynced files after owner SIGKILL, kept the independent guard
and exported the cold read-only mount. The other files contained their
pre-copy bytes or the truncated state; close without fsync was not a
recovery guarantee in this run. Log SHA-256:
`2b63a6fb88706b64b9f626c0255fabf4cc9095ee89dbbc1a7c939228f2520d7f`
(strict), `12924fa1e79fe11941b5fddc82f8781eaa3f7342d263af746650ac1a52bdc4f8`
(writeback). This passes the explicit-sync refusal check, not the
unmodified full-copy acceptance test. Session three continues to own the
shared raw free-space and checkpoint geometry for repeated refill.

`c3ee1a039` chooses checkpoint metadata placement and the no-copy
successor window together (`0c9b5e19b` regression). The old allocator took
8 KiB from the widest window even though another predecessor-free gap
could hold the descriptor and inventory. On a 64 MiB Linux loop member,
the new allocator recovered the entire window, wrote a new object across a
specific retired address with a newer birth, and recovered its exact bytes
and unchanged retained records on read-only reopen. No selected record was
moved. The unchanged 256 MiB mounted companion still wrote zero bytes on
copy two in both profiles. This fixes a geometry loss, not mounted refill.

`d5524bcf2` adds selected reclaim indexes and their page references to the
Pool checkpoint's existing authenticated retirement walk. It does not
queue the queue's own pages or change the on-disk format. Against the
old code, `c4ce95166` found superseded pages still receipt-readable after
checkpoint and read-only reopen on a 64 MiB Linux loop member. The fix
removed the obsolete index and its old-only page while keeping the exact
selected queue, its reused page, a new page, and an independent object.
This removes a source of retained bytes; it does not demonstrate mounted
refill, does not fund a replacement, and does not cover old histories that
lack authenticated nominations.

A private companion derived body gaps from the authenticated checkpoint
inventory, excluding both metadata banks and the forward control range.
The ordinary raw log held exact pointers; replay rebuilt body occupancy
in the same order. This removes the fixed roster of 16 body ranges, not
its dependence on full member inventories or one contiguous control run.
The unchanged 256 MiB Linux loop test passed two copies in both profiles
and separate two-copy runs verified exact bytes and metadata after owner
kill, writable import and read-only reopen. The six-copy attempt still
left eight short files on copy three in strict and twelve on copy four
in writeback. At one strict boundary a 133,842-byte scalar claim saw
130,847 bytes, while the exact chunk-and-manifest check fit. The next
write saw 101,811 bytes and still refused. This does not justify removing
publication reserve or treating all derived gaps as one extent.
Source: VM ref `session3/refill-dec9-body-arena-evidence` (`2d6ddedcaa`),
not on `master`. Two-copy recovery logs, strict then writeback, SHA-256:
`edabc20b9ca02ae4c4e0d850d970c0a56cd96286d8abf7114daf3f64d1ebf149`,
`ef2ed54cf5eb8b63c6dfaf6baf0dd1fa6430ce0b6caabccfaaf1ef5ff0c31bcb`.

A follow-up private run priced a chunk and manifest, their receipts, the
receipt ceiling, and recovery rows together when an already banked window
could not fund the sequence. On 256 MiB Linux loop members it completed
three copies, then left nine strict and 26 writeback files short on copy
four. No request-specific successor passed the placement check. For
example, at strict record 38,988 the projected inventory had 2,965,001
free bytes, but two of its three largest gaps held the inventory banks.
After withholding the ordinary control reserve, the other run could not
fit a full data frame. Searching for an additional gap bridged by at most
three small staged moves still selected no request-specific successor;
that run left twelve strict and eight writeback files short on copy three.
Keep both private: `session3/refill-dec9-banked-request` (`d8f2fbe94`)
and `session3/refill-dec9-control-bridge` (`a12d07f25`). The demonstrated
failure is joint placement, not insufficient scalar free space. A new
attempt needs to fund control in independently staged extents, or remove
the dependence on the full-member inventory at foreground publication.

A private continuation reserved two non-overlapping control extents. A
64 MiB Linux loop test wrote through the link and reopened the same
bytes, then showed that a missing link, wrong birth, or wrong target did
not reveal records in the second extent. A separate Pool fixture on
64 MiB loop media moved one complete chunk/manifest receipt batch to the
second extent before its original strict readback; cold read-only import
recovered both and the predecessor root. These were seeded geometries.
The checked model covers position, next birth, epoch and target only;
Linux barriers, Rust implementation, and allocation are outside it.

The unchanged 256 MiB mounted gate still failed. The first version
selected one strict and seven writeback continuation layouts but never
advanced into the second extent in those runs. One admitted body lacked
space for the following body; strict later exhausted its first control
extent and returned EIO after ENOSPC. Requiring two body slots and letting
the queue-delta preflight use the continuation selected none in either
profile. Strict left eight files short on copy three; writeback left
12 short on copy four. Keep the tests and format private at VM ref
`session3/refill-dec9-control-pool-carrier` (`1b034178e`). Splitting the
control stream did not make the remaining body frames reusable with both
full inventory banks still withheld. The next design test should spend
reservation space on bounded changed allocation/mapping pages rather
than adjust the two-bank geometry again.

A 64 MiB Linux loop test verified the existing Pool batch checks the
combined immutable dependency and canonical-root footprint before appending.
With room for a 64 KiB dependency but not that dependency plus a 64 KiB
root, the coupled call left the append frontier, next receipt generation,
and media-visible selection unchanged. The serial control wrote the
Metadata dependency and its receipt before the root refused. The cold
read after the coupled refusal retained the exact old receipt and saw no
new dependency. The test does not model a selecting I/O failure.

A separate prototype (`ae2ca33e4`) submitted mounted transaction metadata,
paged reclaim changes, and typed roots together to that Pool batch. It
left file data admission and raw geometry unchanged. On the 256 MiB loop
companion, both FUSE profiles wrote zero bytes on copy two, as did their
serial controls. Keep the mounted prototype private. The result isolates
pre-append refusal from successful readmission: the projected layout
still has to fund the next data and publication together and keep space
for the next checkpoint. It did not reach cold copy recovery.

The `5e38f8f0c` integrated build with raw snapshot and descriptor
retirement still stopped at copy two on the 256 MiB Linux loop gate:
257,687,552 first-copy bytes and zero replacement bytes in both profiles.
Neither run reached cold copy recovery.

**Not shipped — inventory pages grouped by record address.** The private
`4a7a4cd2` trial selected 23 paged checkpoints in strict mode and 28 in
writeback on the unchanged 256 MiB Linux loop gate. The first paged
transition wrote all 64 pages; later transitions could reuse all but six
pages in strict and all but five in writeback. Strict still left nine
files short on copy three; writeback left 15 short on copy four. In both
profiles the earlier switch selected a successor with only one full body
slot and failed before the initial copy finished. None reached cold
recovery. Rocq checked that changing one address bucket cannot change
another bucket's rows, not allocator progress or disk I/O. Keep the trial
off `master`. Reusing unchanged pages is not enough: a successor needs to
fund the request and its selecting writes without spending the workspace
needed for another transition.

In the same 256 MiB first-write case, both mount profiles still refused
128 KiB after a successful truncate and 20 seconds of idle time, with or
without an explicit truncate fsync. In the synced case, the raw planner
actually considered all 15 nominated pairs at birth 4606. It retained
254,106,068 framed bytes in records of at least 64 KiB and 1,059,950
framed bytes in selected receipts. The largest predecessor-free staging
gap was 7,700,480 bytes; the predecessor tail was 7,703,734 bytes.
This census is not reachability evidence for objects outside the nominated
set. Waiting or just repeating that retirement request did not create an
append range.

**Not shipped — small-record relocation for complete body slots.**
The private `d1821136` trial fit up to three retained records in
predecessor-free ranges and rechecked the resulting layout against the
inventory and control costs. On 256 MiB Linux loop members it proposed
one strict and 23 writeback handoffs with moves. Both restored all prior
file lengths on copy two. Copy three left three strict and 30 writeback
files short, versus 61 and two in the same-build controls. Neither mode
reached the cold recovery phase. The checked model concerns disjoint
staging and whole frames, not media writes. Do not iterate on bridge
ranking: an occasional larger gap does not guarantee room for the rest
of a replacement and its publication. Reserve body and publication
credit together before accepting writes against the selected layout.

**Not shipped — bounded inventory overlay.** The private `40ee1259`
build reserved 72 KiB for one digest-bound patch and its selector metadata,
with occasional rebases onto new base pages. It proposed 51 strict and 99
writeback paged handoffs on 256 MiB Linux loop members, versus four and
three in the same-build full-reservation controls. Copy two restored all
prior file lengths. Copy three left 30 strict and 60 writeback files short,
versus one each in the controls. At one strict boundary a 133,802-byte
claim saw just 130,847 bytes of usable credit; a subsequent retry saw zero.
More frequent handoffs and a smaller staging reserve did not preserve the
last body frame and its publication for each replacement.

Separate two-copy runs passed the mounted owner-loss recovery gate in both
profiles, but their final selected paged inventories were bases, not
patches. The 64 MiB Linux loop component test (`8e03f347`) separately
reconstructed exact additions, retirement and omission by birth and refused
a damaged patch while still decoding the unchanged base. Rocq checked the
logical overlay by birth, not the Rust implementation or disk I/O. Keep the
prototype private. The remaining boundary is to place and retain enough
complete body frames and their publication credit through the handoff, not
to lower the staging reservation further.

**Not shipped — disjoint staging for a complete inventory rewrite.** The
private `c83052c5` build bound exact ranges in the directory and fit each
page or descriptor wholly in one range. It selected three paged layouts
in each FUSE profile on 256 MiB Linux loop members, versus one in the
same-build single-range control. Separate two-copy runs passed exact
bytes and metadata after owner loss, writable reopen with a synced guard
update, and final read-only reopen. Copy three still left three strict
and one writeback files short (two each in the controls). The selected
layouts still withheld about 432–440 KiB for a complete rewrite even when
only four to ten pages changed. Rocq checked preservation of the reserved
ranges, not allocator progress or disk I/O. Keep the candidate private:
more ways to fit a full rewrite do not remove its capacity cost. The next
handoff should reserve space for bounded changes, not more copies of the
same inventory.

**Not shipped — separate workspace for the next inventory rewrite.** The
private `b374550b` build reserved a range for the next directory and all
currently sized pages, excluded it from append credit, and reconstructed
that exclusion on import. Both 256 MiB Linux loop profiles passed two
copies, then recovered exact bytes and metadata after killing the owner,
including writable reopen, a synced guard xattr update, and read-only
reopen. In the six-copy runs, each profile selected the reserved layout
only once and left `blob-000` and `blob-001` empty on copy three. The
same binary with that reservation disabled left 40 strict and 60
writeback files short on copy three. The short-copy counts varied from the
earlier address-page trial; neither control established sustained reuse.
Rocq checked the disjoint-interval property, not Rust recovery or forward
progress. Do not reserve a full inventory image as the steady-state
handoff. Fund the next bounded mapping update and retain exact old ranges
until its selecting root no longer needs them.

A copy-on-write raw inventory comparison (`b0e35239a`) selected an
exact page directory with the existing raw span selector. A 64 MiB Linux
loop test changed one of 16 inventory pages. Before selection, reopen
used the old directory; after selection, 15 pages stayed at their old
addresses. Damage to the replaced page was ignored and damage to an
unchanged selected page refused import. Rocq checked preservation of
old references and agreement of the union of reused and verified new
pages, not the Rust allocator or disk barriers.

Paging alone on the ordinary allocator still wrote zero bytes on copy
two in strict and writeback, with the same result in the flat controls.
On the private split allocator (`135a4fd77`), each paged profile selected
one layout with five body slots and all 64 pages newly written (about
312 kB); neither reached a second paged transition. Strict left two
zero-length files and writeback one on copy three. The corresponding
flat-bank controls completed copy three and left 10 and 15 short on copy
four. None reached six-copy cold recovery. Keep both prototypes private.
This comparison changed raw inventory, not canonical mapping or durable
allocation ownership. It does not show that the cost of installing the
first complete inventory can be paid on common foreground writes, or
that enough room remains to publish the next accepted mutation.

Descriptor placement alone is not sufficient. In the captured sequence
4684 projection, even 143 nominated omissions left 259,852,783 bytes of
framed records. Subtracting the inventory and the fixed prefix left at
most 7,738,897 bytes across all gaps, short of the current reserve plus
one framed write even with perfect packing. This is a bound for that
projected inventory, not evidence that the file data itself exhausts the
member. Keep the existing reserve and retry after reclaim only when the
selected layout pays both the pending claims and the new write. The
mounted path must not force a buffered prefix to consume the available
staging before making that decision.

On Linux 7.0.0-44-generic a same-base control at `e776d62aa` and a
candidate that searches both ends of all descriptor staging gaps reached
exactly the same mounted outcome: 257,687,552 first-copy bytes and zero
second-copy bytes on the 256 MiB loop in both FUSE profiles. Repeating the
control under `strace` found that the changed inode for `blob-055` was
`cp -f`'s fallback: `openat(O_TRUNC)` returned `ENOSPC`, then `unlinkat`
and `openat(O_CREAT | O_EXCL)` both succeeded. This is not evidence that a
successful truncate replaced an inode. Both builds separately refilled
255,852,544 bytes after unlinking a single large file and idling for five
seconds, with identical free-space recovery and exact read-only reopen.
Keep the descriptor candidate off `master`: it has not improved either
mounted outcome.

The VM-only `session3/refill-dec9-joint-preflight` experiment
(`776e6eb2c` on `tidefs-dev-6c44`) checks an ordered immutable batch using
the same body selector as the writer, plus independent marker, receipt,
publication-control and scan-stop charges. Its scalar mounted admission
and checkpoint ranking are still unchanged. Both loop profiles preserved
the first two copies but left one file short in strict and two in
writeback on copy three. A strict refusal with no competing claim needed
133,402 charged bytes; the planner reported 130,847 usable even though
the Pool reported 9,232,016 aggregate free bytes. Do not equate aggregate
credit, a single placed frame, and a funded complete grant. Session three
owns exact successor geometry; session five owns initiating the handoff
with a bounded publication plan before the predecessor loses that option.

The subsequent bounded relocation candidate (`c0dc17ef`, VM branch
`session3/refill-dec9-adjacent`) completed all six copies and recovered exact
bytes and metadata after owner kill once in each FUSE profile. The same
binary then failed all six independent repeats with short files on copies
2â4. Transplanting the experiment onto `4d21303c3` also left short files on
copy three in both profiles. Keep it off `master`.

An earlier instrumented refusal on the same split-layout line exposed one
131,340-byte body slot, 454,656 control bytes and 2,944 inventory rows. The
receipt cost 493 bytes, the Store publication-sync bound was 33,692 bytes,
no generation marker was due and no other payload claim was held. Mounted
admission still rejected 133,842 charged bytes against 130,847 scalar bytes:
the scalar subtracted the receipt from the body allowance. This is one
observed refusal, not an explanation for all repeats or a full publication
quote. Price the request's actual ordered body and control placements and
protect existing claims; do not lower the scalar reserve to admit it.

The split-layout companion's exact immutable Data batch (`e8c3441b`, test
`fd1397f1`) placed the final 131,340-byte body and its receipt-backed
manifest on a 64 MiB Linux loop member. Without consuming the exact quote,
the same PUT refused. A subsequent no-fit batch on the candidate left the
whole member byte-for-byte unchanged and consumed neither a birth nor a
receipt generation; reopen verified the selected root, guard, payload and
manifest. The fixture selects a split layout directly; it does not exercise
mounted reclamation or justify delivering the layout.

The mounted exact-claim companion (`2ef7fad9`, trace `353556f4`) still left
short files. In the traced writeback run the last chunk and its manifest
advanced the raw frontier from 39,130 to 39,134. Publication then required
another 49,376-byte framed PUT with 460,210 bytes left in the control run but
only 1,224 in body runs. The Store's length-based routing required body
placement, so completing the Data batch did not ensure inode visibility.
A permissive inline fallback with fixed protection and a size-capped
fallback without that fixed padding both still failed the unchanged copy
runner in both profiles. Do not paper over those failures by changing the
runner or raising reserves. Align the reclaim quote with the actual
filesystem metadata and selecting root, not just its payload manifest.

The private joint-publication test (`45c8a052`) staged the real filesystem
transaction metadata with its typed root, paged reclaim changes and selecting
Pool root. On the existing geometry both 256 MiB loop profiles still wrote
zero bytes on copy two. The split companion (`1e44b198`) reproduced all 61
complete files on copy two, then left four strict and five writeback files
short on copy three. In one strict failure the selected runs held 2 and 27
complete chunk frames, fewer than the 32 required for a 4 MiB replacement.
The 30th chunk was refused before its payload append with 381,387 control
bytes and only 956 body bytes left. This is a separate raw-capacity limit:
combining selection metadata after payload admission cannot supply that slot.

Scoring legal alternate checkpoint workspaces by complete body frames
(`9d17a9d8`) did not move the workspace in either run; copy three still left
two strict and five writeback files short. Keep both candidates off `master`.
Before handing off a release, the allocator must account for the workspace
and actual framed placements together. A verified short handoff is not a
reservation for the replacement. The unchanged six-pass check still requires
exact mounted and cold readback, not just an earlier successful copy.

The separate-bank experiment (`eb1cab9d`, VM only) reserved two disjoint
checkpoint slots and recorded the standby location in the selected descriptor.
The planner switched workspaces 8 times in strict mode and twice in writeback,
but copy three still left two strict and five writeback files short. A focused
selector test recovered the old inventory before the first selector, the new
inventory between the two selectors, and the converged selector after repair.
That test ran on a file and is not a mounted crash gate. Do not ship the
experimental descriptor format.

`565fd8a81` stages exact obsolete chunks in the rollback-owned queue before
the canonical singleton truncate publishes an empty inode. On the baseline,
the new EOF survived immediate reopen but the four old chunk obligations were
present only in memory. The regression (`2fa4e2480`) verified all four on a
64 MiB Linux loop member after read-only reopen without a final commit. A
pre-selection sync failure preserved the predecessor and removed the private
queue changes; the retry selected the new EOF and retained the independent
file byte-for-byte. This checks reclaim nomination, not that any chunk was
subsequently reused. On the shipped geometry both modes still wrote zero on
copy two on a 256 MiB loop member. The exact append-range handoff remains open.

`7c7d30e87` applies the same retirement ordering to full content
replacement. The regression (`073c3ae53`) confirmed that the old build
reopened the replacement bytes but lost all four old-chunk nominations.
On a 64 MiB Linux loop member the new build reopened the exact replacement
and all four nominations without an extra commit. An injected error before
root selection kept the predecessor bytes and restored the private queue.
Strict and writeback FUSE separately recovered an fsynced partial overwrite
and an independent xattr after owner kill; that mounted check verifies bytes,
not retirement debt. Neither test establishes physical reuse. The unchanged
256 MiB full-copy check still wrote zero bytes on copy two in both profiles.

`8c8b6fde7` bounds singleton file retirement planning to eight distinct
requests at one raw append frontier. It no longer treats a no-fit batch as
proof that the next batch from the reclaim cursor cannot fit. On a 64 MiB
Linux loop member, the first batch left the carrier byte-for-byte unchanged;
the next retired all 12 intended objects without a new append. Read-only
reopen kept the canonical payload and the object from the declined batch.
The ordinary named scan still runs at most once per frontier. The current
flat geometry still wrote zero bytes on copy two in both FUSE profiles.

Two more split-layout variants remain VM-only. Reserving the standby bank
in successor-free space (`d3095645`) still left eight strict and four
writeback files short on copy three. Relocating up to three small records
across adjacent fragments (`16feab99`) left two strict files short on copy
three; writeback completed copy three but left 24 files short on copy four.
Neither release candidate meets repeated full-copy acceptance. Using 64 KiB
filesystem chunks and scoring their framed sizes (`a6ad2cfeb`, VM only) filled
60 files on copy one and left two of those files empty on copy two in both
profiles. Smaller frames alone did not fund a replacement. Prioritize
the authenticated bounded mapping and exact staged allocation path over
another adjustment to the checkpoint's gap ranking.

Separately, `e8f7ff84a` makes an online raw checkpoint retryable if a detached
reader pins the predecessor after planning and installation declines before
I/O. A deterministic Linux regression failed before the fix. On a 64 MiB
loop member the fixed path left all bytes unchanged while pinned, then
selected the checkpoint at the same next birth after release. Reopen kept the
exact retained bytes and omitted the retired record. Rocq checked the
[retry model](../proofs/local-root/RawCheckpointRetry.v); it does not verify
the Rust atomics or disk I/O. This fix does not establish full-copy reuse.

`d2eb0de0d` keeps pending append and reclaim work from consuming a raw
checkpoint attempt. On a 64 MiB Linux loop member, `cb830b13e` closed an
empty append batch without advancing the frontier. The retry selected a
larger append window; read-only reopen recovered the guard exactly and
confirmed the released 40 MiB record was absent from the inventory. Removing
only the eligibility gate reproduced the same-frontier stall. All 29 focused
tests passed. Rocq checked the retry state, not the device writes. This does
not change placement geometry or establish sustained full-member reuse.

`2a2964149` lets the raw member repack a small retained inventory after it
has selected an untouched append window. It stages the copies and inventory
in predecessor-free space, preserves held addresses, and only selects an
empty successor with strictly more space. The focused real-member regression
in `6d030221b` reopens the packed guards and verifies a new durable write.

The matched 256 MiB mounted fill and refill each accepted 255,852,544 bytes
on the integrated `5706beaa` build (CLI SHA-256
`75e4b75a07dbafe3251066aae2e608dee26a5f55bb86829470d01effdae5b1cf`). Free
space returned to 259,387,392 of the initial 259,510,272 bytes within five
seconds (99.95%); the two exports and cold byte-for-byte readback passed.
The exact packing implementation also passed 512 MiB of paced turnover on
a 64 MiB image, followed by a whole-QEMU-guest cut and exact recovery of the
last synced file, guard and snapshot. Nine focused store tests, the mounted
orphan test, and three ordinary named ublk recovery cases passed. Rocq checked
staging isolation and the selected-window invariant; the tests check actual
I/O. The same integrated CLI then completed 1,024 MiB on the 64 MiB image
with paced mounted writes. A separate boot after SIGKILL of the whole guest
verified the last synced file, guard and snapshot, and export succeeded.
The 1% singleton refill check passes, not upstream `generic/015`, the
mixed FUSE/ublk stress workload below, or the OpenZFS performance baseline.

The unmerged shared file/named checkpoint candidate `8a8bf18f6` exposed a
second geometry failure on a 16 MiB raw member. Sustained writes through
one mounted FUSE file and one named ublk attachment stopped after 632
synced block overwrites and 79 synced file overwrites. Both raw selectors
had selected epoch 3 with an empty 192 KiB append window, smaller than the
ordinary data reserve. The next block write returned `ENOSPC` on the same
open descriptor. A separate boot after killing the guest verified the
acknowledged file and source bytes, the clone, and the restored volume
snapshot. This was clean refusal, not sustained mixed reuse. The geometry
fix must not publish a successor window in which ordinary data can never
be admitted and another online checkpoint cannot start.

With raw repacking integrated, the unmerged candidate `d4e590f23` still
refused the next block write after 632 block and 79 file overwrites. Both
selectors were at epoch 2, before a reclaim inventory was selected. A
separate boot again verified the acknowledged bytes. On the same release
binary and member size, inserting a 600 ms idle interval after each file
fsync allowed 1,024 block and 128 file overwrites, advanced both selectors
to epoch 4, and recovered the file, volume, clone and snapshot exactly. The
idle interval is a diagnostic: timing changes the outcome, but this run does
not isolate the cause or pass the sustained workload.

**Delivered — singleton mounted overwrite reclaim:** `8ea37b019` lets the
shared owner run a bounded number of existing authenticated reclaim slices
after a successful file sync when the raw member is under pressure. The
Store selects an append window only if the gain justifies relocating the
retained records in that window. Exact held addresses stay fixed. For a
small surviving set, preserve the two-step retirement and idle repack so
reclaim after a large unlink can recover nearly the whole member.

The matched VM control `297af7b4` refused after 34 synced 1 MiB overwrites
on a 64 MiB raw member holding a 16 MiB guard, an 8 MiB rotating file and
its original 8 MiB snapshot. It recovered every acknowledged byte. The
release build of the fix (`c81bc883`, CLI SHA-256
`1a9f767c891fc5063c1daea0a47ab7d0453239342be262ca8d7363f9bb2d09a6`)
accepted 1,024 unpaced synced MiB on the same layout. After SIGKILL of the
whole QEMU guest at the last acknowledgement, a fresh boot verified the
live file, snapshot and guard byte for byte and exported normally.
`f212c38ad` adds the mounted regression, which passed on the fixed CLI and
failed with `ENOSPC` on the control. On the 256 MiB fill–unlink–refill gate,
available space returned to 259,436,544 of 259,502,080 bytes in five seconds;
both fills accepted 255,852,544 bytes and cold readback was exact.

Rocq checked the staging disjointness and append-credit properties in
`RawCheckpointWindowPacking.v`; the mounted tests exercised Rust and the
virtual media. This does not qualify physical power loss or the OpenZFS
throughput and p95 gate. Named retirement remains a separate delivery.

**Mounted singleton reclaim through foreground root changes.** `8530f6c8d`
keeps exact per-entry validation work for unchanged indexed payload and receipt
births on the same open Pool. A changed root still requires a new authenticated
walk and a complete protection set, including held views and dedup targets.
When there are no outstanding physical retirements, the raw checkpoint trigger
now uses append credit above the metadata and recovery reserve, rather than raw
tail length. It does not change the durable selectors or disk format.

The previous owner refused after 126 unpaced synced MiB on the half-live
256 MiB member (64 MiB guard, 32 MiB live file, 32 MiB pinned snapshot) and
reopened with all accepted bytes intact. The delivery candidate completed 384
unpaced 1 MiB overwrites; terminating the whole QEMU guest after the last
acknowledgement recovered all three byte sets and exported cleanly on a fresh
boot. The installed regression in `604a5b16e` passed the same size and cold
readback after killing the owner; the older binary returned `ENOSPC` on that
test. A separate 256 MiB fill–unlink–refill recovered 259,399,680 of 259,502,080
initial writable bytes within five seconds (99.96%), accepted 255,852,544 bytes
on both fills, and passed cold readback and both exports. These tests establish
neither a large-pool liveness bound nor OpenZFS parity. `RetainedEntryEvidence.v`
checks the reachability and reserve arithmetic under abstract trusted identity
and I/O assumptions; the carrier tests exercise the real storage path.

The exact landed `604a5b16e` release CLI (SHA-256
`7beebd8b25d8321de6a512692fdb70a08c7fab7fd07c86644abebc082caf1d86`)
completed 512 unpaced synced MiB on a half-live 512 MiB member, with a
128 MiB guard and both a 64 MiB live file and its 64 MiB snapshot. Killing the
whole QEMU guest after the final acknowledgement recovered all three byte sets
and exported cleanly on a fresh boot. The earlier combined candidate also
passed owner-loss recovery and exact readback at 1,536 MiB on the 128 MiB
member, 1,024 MiB on the 256 MiB member, and 512 MiB on the 512 MiB member.
No timings from these concurrent correctness runs qualify as performance.

On the same authorized Linux `7.0.0-44-generic` VM, three alternating rounds
on fresh, preallocated 512 MiB ext4 file members ran 512 unpaced 1 MiB
`pwrite` + `fsync` pairs, with a 64 MiB guard, 32 MiB overwritten file and
its original 32 MiB snapshot. The OpenZFS 2.4.1 arms used `ashift=12`,
128 KiB records, `sync=standard`, checksums on, compression and dedup off.
TideFS used its ordinary mounted singleton path and incompressible data
identical to OpenZFS's. All arms verified the live file, guard and snapshot
exactly after export and cold reopen.

| Backend | MiB/s, runs in order | p95 ms, runs in order |
| --- | --- | --- |
| TideFS `604a5b16e` | 1.634, 1.614, 1.602 | 1051.593, 1050.984, 1051.351 |
| OpenZFS | 500.341, 498.289, 155.986 | 5.051, 4.971, 23.786 |

An unrelated release build overlapped part of the final round. The first
four arms showed the same gap without that build. The experiment misses
both performance gates; it does not qualify parity. In a separate sampled
TideFS arm, synchronous reclaim's full protected-content calculation and
changed-inode manifest assembly accounted for 18.60% and 12.45% inclusive
owner user-CPU samples, respectively; the raw checkpoint itself accounted
for 1.19%. In the 512 MiB runs, many one-second syncs occurred with over
160 MiB of usable append credit left.

`edd281ac4` reuses exact retained-entry evidence for the rotating mounted
handoff on indexed raw singletons without old root slots. It still checks
all current and held roots before deletion; explicit drains and legacy
fallback checks stay unchanged. The production-equivalent candidate
(SHA-256 `901fd280263c814d5554a0e8e691606c4a741fa5345cb918dea63b2a0a6fc005`)
reached 3.665 MiB/s and 349.452 ms p95 in one 512 MiB comparison arm; it
reopened with all exact bytes. Unpressured batch medians remained near
152 ms. The candidate also passed the 512 MiB half-live whole guest cut,
with the live file, guard and snapshot exact on a fresh boot. The rebased
candidate passed the separate 256 MiB installed owner-cut test and seven
focused checks, including refusal to reclaim after a held root's payload
birth changes. These are not physical-power or performance-parity results.

The exact landed `e4159a164` CLI (SHA-256
`ae4880fb2228aa40a6be8b1b3b2b5559c1ef86b29a7679fb0667784d959729dc`)
repeated the 512 MiB comparison in three fresh alternating rounds. Every
arm recovered all three byte sets and exported cleanly. TideFS reached
3.658, 3.644 and 3.657 MiB/s at p95 351.990, 353.154 and 349.576 ms.
OpenZFS reached 526.885, 476.344 and 491.333 MiB/s at p95 4.708, 5.202
and 4.891 ms. The change removed much of the foreground reclaim stall;
median throughput is still about 134 times lower and p95 about 72 times
higher than OpenZFS on this fixture. Both acceptance gates stay open.

`a6f6e23e6` avoids re-reading an unchanged direct chunk during partial
file publication when the authenticated predecessor still names it and its
full reference and selected payload/receipt births match a prior strict
check in the same open Pool. Redirects, changed or absent witnesses, and
cold reads still check strictly. Rocq checks the abstract equality rule;
`50591b0dd` exercises changed length, receipt replacement under identical
bytes, and a replaced dedup target against the real raw writer/reader.

One candidate run (CLI SHA-256
`f6a62cf959ca6ee23730a95ac2e7d93d6941ad6a772c9960a9fc3ed9fbea23ca`)
completed all 512 ordinary mounted overwrites and recovered every byte
in the guard, live file and snapshot. It reached 6.827 MiB/s at p95
224.313 ms; ordinary 32-write medians dropped from roughly 152 ms to
25 ms. The same CLI passed a whole-guest `SIGKILL` after all 512 syncs
on the half-live geometry, with exact recovery and export on a new boot.
The rebased installed owner-cut test passed at 256 MiB, and the focused
and manifest tests passed. This is not a parity or physical-power result.

The exact landed `50591b0dd` CLI (SHA-256
`5fc6c00b633130fbf6130b6a391e617f8e128d67e84161a3b4b9d395ac282cf9`)
repeated the 512 MiB comparison in three fresh alternating rounds. Every
arm recovered all exact bytes. TideFS reached 6.845, 6.855 and 6.838 MiB/s
at p95 223.489, 219.917 and 224.241 ms. OpenZFS reached 486.561, 549.686
and 552.582 MiB/s at p95 5.160, 4.688 and 4.497 ms. The performance gate
remains open (roughly 80 times lower throughput and 48 times higher p95
on the medians).

The tested alternative that selected an existing raw checkpoint before
per-object retirement did not improve the 512 MiB mounted overwrite case.
It recovered exact bytes but reached 6.588 MiB/s and 219.989 ms p95 versus
a landed median of 6.845 MiB/s and 223.489 ms. It is not being shipped.
Do not confuse this with the already selected idle projection, or infer
that increasing checkpoint frequency preserves latency or append credit.

`fbca77b7d` derives mounted `statfs` from the existing Pool, dataset,
quota and inode authorities without rechecking file payloads. The strict
allocator audit is unchanged. Thirty-two mounted queries returned identical
fields before and after; they took 37.687 s versus 0.998 ms and the owner's
read syscall bytes fell from 9.76 GB to 10.5 KB. The installed append-space
reopen test and 24 focused tests passed. A single 512 MiB candidate run
(SHA-256 `e8428d5e1d06e37383aa81b9db9fe402332f0c2d69811ca0861904e6cf69201f`)
returned exact data and the same sampled free-space values as the landed
control. Removing capacity-query stalls lifted end-to-end throughput from
6.845 to 13.839 MiB/s on that workload, but its per-write p95 was essentially
unchanged (223.489 to 222.901 ms). The remaining write-path gap is open.

The exact landed `fbca77b7d` CLI (SHA-256
`1a47ac072a1072676a70ebaee13598960a478a15b72ca490533093c68dd0de6f`)
repeated the 512 MiB comparison in three fresh alternating rounds, all
with exact cold readback. TideFS reached 13.925, 13.830 and 13.940 MiB/s at
p95 224.126, 223.948 and 222.400 ms. OpenZFS reached 477.271, 448.896 and
569.061 MiB/s at p95 5.184, 5.399 and 4.347 ms. The throughput gap is
still about 34 times and the p95 gap about 43 times on the medians.

`c346ab6b9` batches Prepared records, Committed records and checked
retirements for already nominated, unheld direct pairs on a healthy
single raw member. The exact Pool receipt checks, recovery format and
other carriers are unchanged. `82d96cb15` checks every replayable prefix
of a two-pair handoff through real Pool opens. The Rocq model checks only
prefix ordering, not Rust, the retained-root walk, or member durability.
The 256 MiB installed mounted owner-cut test passed after the rebase. The
pre-rebase binary also passed a whole-guest cut after 512 acknowledged
1 MiB overwrites on the half-live 512 MiB geometry, with exact guard,
live and snapshot recovery and clean export. A broad reclaim filter
had the same six failures on both the unmodified parent and candidate;
the focused raw handoff, checkpoint and pending-deletion tests passed.

The pre-rebase candidate (SHA-256
`ab3aee3956d39bd023ef5091d3270a4735c5f9d1fe94344c214c9050494f8ddf`)
did three fresh alternating 512 MiB comparisons. All arms recovered exact
bytes. TideFS reached 17.388, 17.439 and 17.965 MiB/s at p95 178.525,
178.741 and 161.760 ms. OpenZFS reached 485.831, 500.848 and 473.639 MiB/s
at p95 5.058, 4.952 and 5.183 ms. The candidate improved over the prior
13.925 MiB/s and 223.948 ms medians, but still missed the required baseline.

On the exact landed `82d96cb15`, three fresh pairs recovered exact guard,
live and snapshot bytes. TideFS median was 17.377 MiB/s and 179.082 ms
p95; OpenZFS median was 477.260 MiB/s and 5.198 ms p95. Performance
still fails the release gate.

`4a5f2e5c6` decides whether a singleton checkpoint can improve append
space before reading the proposed deletions. A usable plan still verifies
each omitted pair under the same Pool owner; an unverified pair stays in
the inventory or the checkpoint is refused. `04c4d6f1a` tests damaged
receipt refusal without a media change and exact cold reopen once the
receipt is restored. The Rocq model checks install premises and subset
retry, not Rust or I/O. The rebased runtime passed the mounted owner kill
and whole-guest cut after 512 acknowledged overwrites, with exact guard,
live and snapshot recovery. On that same runtime all three matched runs
recovered exact bytes. TideFS median was 20.733 MiB/s and 109.512 ms p95,
versus 508.589 MiB/s and 4.960 ms p95 for OpenZFS. The performance
baseline still fails.

`23651a1e7` uses the last patch's exact slice when it supplies an entire
chunk. It still authenticates the predecessor layout and reads any old
payload that could contribute a byte. `5a6826674` exercises an unreadable
predecessor: a partial overwrite fails, and a complete overwrite uses the
last patch exactly. Rocq checks that covered bytes come from the patch;
it does not check the Rust implementation or the media barriers. The
installed candidate passed the mounted owner kill and the whole-guest cut,
and all three matched runs recovered exact bytes. Median TideFS throughput
rose from 20.811 to 22.964 MiB/s and p95 fell from 110.876 to 105.439 ms.
OpenZFS reached 494.719 MiB/s and 5.083 ms p95. The gate remains open.

`d337d86de` carries verified direct plaintext chunks from the immutable
Pool batch into mounted publication. The witness binds the parsed chunk
reference and the exact selected payload and receipt births. A changed
birth, wrong reference, redirect, or transformed chunk falls back to
strict reading. `fb923da5f` exercises those distinctions. Rocq checks the
reuse rule under exact frame and seal premises, not the Rust or member
I/O. The rebased candidate recovered the exact guard, live file, and
snapshot after both a mounted-owner kill and whole-guest cut. Three
matched runs recovered exact bytes; TideFS reached 24.462 MiB/s and
104.605 ms p95, versus OpenZFS 509.025 MiB/s and 4.944 ms p95. The prior
landed build reached 23.080 MiB/s and 105.455 ms p95. The required
performance baseline still fails.

On the exact landed `fb923da5f`, TideFS reached 24.502 MiB/s and
102.607 ms p95, versus OpenZFS 502.786 MiB/s and 5.034 ms p95. All
six arms recovered exact bytes.

`649079cfa` moves the mounted extent classification behind checkpoint
geometry. The Pool checks the exact candidate payload and receipt before
omitting it; an extent redirect still requires the separate dedup handoff.
The focused raw-file tests include a refused geometry with no candidate
read, and a feasible omission that keeps a caller-rejected payload and its
receipt across reopen. Rocq checks that rejection and subset replanning do
not authorize omissions; it does not verify Rust or member I/O. The
rebased CLI (`2c3712a56dfb281853ac76be9a48fdf068d8e782952889b00fc75c57723b477c`)
passed 15 focused tests, the mounted-owner kill, and the whole-guest cut.
All six 512-write arms recovered exact bytes. Median TideFS throughput and
p95 were 28.123 MiB/s and 58.711 ms, versus OpenZFS 532.396 MiB/s and
4.732 ms. The performance gate remains open.

The exact shipped `649079cfa` CLI
(`5d3d1b8e0d75ec07a67c7928d6dfa09d52a340f57f664ead5c2cfc23f2aee1ee`)
repeated both cuts and the 15 focused tests. Its three matched rounds
recovered exact bytes on both filesystems. TideFS reached 28.183 MiB/s and
59.243 ms p95, versus OpenZFS 509.055 MiB/s and 4.999 ms p95.

Mounted singleton raw deletion now checks and classifies each exact
candidate under the Pool borrow that publishes its handoff. Redirects,
protected objects and uncertain receipts cannot be retired by the batch.
The filesystem does not repeat the pre-removal barrier for rows the Pool
has already sealed and read back; the serial handoff keeps its ordering.
`RawDeletionHandoff.v` checks the admitted-row and queue/prefix invariants,
not the Rust implementation or persisted member I/O.

`926c90d56` reuses the strict observation's exact sole receipt slot
under the same Pool owner during singleton raw checkpoint retirement.
On the 64 MiB Linux loop case (`b7a0115d5`), member `pread64` calls fell
from 431 to 408, including setup and reopen; write and flush counts were
unchanged. A damaged receipt refused without changing member bytes. After
restoration, retirement succeeded and cold reopen found the exact prior root.
All 31 focused tests passed. `StrictReceiptObservation.v` checks the same-slot
predicate under stable bytes, not the device reads. This is not a timing or
sustained reuse result.

The installed candidate (SHA-256
`11a922edec4eeb44c14c9df7ad9d1f78db30b0f22cd82def274b2ac414f8839b`)
passed 15 raw checkpoint tests, all 11 two-row replay cut points, the
256 MiB mounted owner kill and the 512 MiB whole-guest cut. Three fresh
matched runs recovered exact bytes; medians were 30.165 MiB/s and
52.756 ms p95 against OpenZFS 494.259 MiB/s and 4.983 ms p95. The gate
remains open. Three dedup reclaim fault fixtures fail at the same setup
assertion (four unrelated queue rows, expected zero) on the candidate and
its unmodified control with the test accessor fixed. That run does not
qualify the feature-enabled redirect fault path.

The exact `3fba13195` build (including `af55cef9c`, CLI SHA-256
`48aab5a2726a4bb405e886914111d1269bce64bee10258e00594e1e0eb2ad3cc`)
repeated the 15 focused checkpoint tests, the encoded deletion prefixes,
and both crash checks. Its three matched 512-write rounds reopened with
exact bytes: TideFS 29.834 MiB/s and 53.927 ms p95, OpenZFS 499.923 MiB/s
and 4.989 ms p95. Neither the append-tail scheduling threshold nor the
single-carrier Committed-only deletion prototype materially improved that
result; neither was shipped. `74608cff0` restores the three focused dedup
fault checks after publishing the unlink of the exact redirect. All three
pass, including exactly one refcount decrement on retry. The broader
feature-enabled reclaim filter is not green and is not qualified by those
three tests.

**Taken — session three, mounted overwrite durability without per-sync root folding.**
The remaining gap is about 20×. Test an authenticated, bounded successor
batch for overwrites of already allocated file bytes on the ordinary raw
singleton mounted path. Reuse the current Pool placement seal and root
fold rather than add another payload store. A selected batch must be
readable without a repair write; recovery must validate the exact base,
receipts and ordering, including when a later root already covers it.
Unadmitted mutations still take the existing full path. Prove selection
and retirement order before relying on them. Compare ordinary, pressured,
and owner/guest-cut recovery with the installed path, including read-only
reopen and snapshot bytes. This does not claim metadata-close batching,
EC, block intent windows, reservation recovery, or device lifecycle.

The unshipped overwrite prototype recovered three acknowledged writes
and the retained snapshot after a whole-guest cut to a fresh read-only
mount, before any root fold. On the full workload it regressed to
21.699 MiB/s and 214.246 ms p95. Deferring checkpoint candidate reads
raised a single combined trial to 37.285 MiB/s, but p95 was still
71.848 ms; that experiment is not a gate result. Keep the prototype off
`master`: a faster acknowledgement must also keep reclaim bounded and
preserve the selected content through writable recovery and retirement.


**Taken — session three, mixed raw checkpoint geometry:** the integrated
`33d173f0` candidate reproduced unpaced `ENOSPC` after 718 block overwrites
and 90 file overwrites on one 16 MiB member, with the live file, source,
clone, and file snapshot still exact after owner loss and import. At the
pressure checkpoint the authenticated projection had 2.85 MiB of retained
records, only about 508 KiB of predecessor-free staging, and no direct
window above the current tail. Moving only the obstructing records delayed
refusal but did not solve it. Session three owns raw commit-group anchor
retention and unchanged filesystem quota/feature table publication. The
named-writer scheduler and canonical dataset graph stay with their owners.

A disposable probe on `d4e590f23` saw one idle planning slice and no file
protection walk complete before the 632-write refusal. At refusal, 479
file entries were queued; the named-only attempt had zero file candidates.
The unmerged `3121b83a6` build gave the existing mounted worker bounded
turns before consuming a low raw append tail. The same unpaced 16 MiB
workload reached 4,096 block and 512 file overwrites, with exact cold
recovery. A longer run still refused after 7,840 block and 980 file
writes; the selected inventory retained 4.56 MB and the tail had no data
credit. Cold recovery remained exact. This does not establish bounded
steady-state reuse. Matched 4 KiB durable writes reached 134 ops/s and
10.14–11.17 ms p95 on `3121b83a6`, versus 432–445 ops/s and 4.31–4.81 ms
p95 on OpenZFS. TideFS still used 640 member flushes to OpenZFS's 160 for
160 writes. The performance gate remains unmet.

The selected inventory and replay tail from the 7,840-write refusal
contained 982 filesystem root descriptors. None was in the mounted file
queue. An expanded mounted test reproduced the leak while keeping an older
snapshot source. On unmerged `11f8fbf94`, the Pool's own rooted view also
accounts for these descriptors. The same guest test reached 8,192 block and
1,024 file overwrites, then synced a new block at a previously empty offset
on the original attachment. Independent cold recovery verified that block,
the live file and source, the clone, and the restored snapshot. The member
retained only 16 root descriptors at this cutoff, all from the active tail.

A longer run of that same binary still refused at 9,544 block and 1,193
file overwrites. The new block was exact live and cold; its range stayed
empty in the clone and after snapshot rollback. The selected inventory had
4.52 MB of framed records, including a separate, growing history of file
feature and quota records. This is progress on one leak, not steady-state
reuse. The throughput and p95 gate above remains open.

The rebased, still-unmerged `4ac0e0ddc` passed whole-guest crash cuts before,
between, and after the raw selector writes. The mixed FUSE/ublk run cut at
the fifth inventory selection with 959 synced block and 119 synced file
writes and all three descriptors open. The untouched images held selector
epochs 4/4, 4/5, and 5/5 respectively. Independent boots recovered the exact
file, source, clone, and restored snapshot in every case. The first mixed
selection and a separate block-only selection passed the same three cuts.
This verifies those cuts, not steady-state space use or throughput parity.

The subsequent local integration `3665813fa` kept the feature/quota no-op
publication and local anchor retention from `master`. On the 16 MiB guest
it completed 12,288 synced block and 1,536 synced file writes on the original
handles. A sync at a previously empty block offset after write 8,192 survived
an independent boot after whole-guest SIGKILL. The clone and rolled-back
snapshot still read a hole there. Both selectors were at generation 58;
the selected inventory held 2.74 MB of framed records, and there was just
one feature record and one quota record across the inventory and replay tail.

Two matched queue-depth-one runs on that build reached 68–77 ops/s at
20.80–22.06 ms p95, versus 235–284 ops/s at 6.35–8.60 ms p95 for OpenZFS.
Each arm issued 160 4 KiB writes with `fdatasync` and verified exact bytes on
reopen. The older `d4e590f23` TideFS control varied from 70 to 124 ops/s, so
the timings do not isolate a regression in the new build. Both TideFS builds
still issued 640 member flushes per arm; OpenZFS issued 160. The new build
still misses the throughput and p95 gate.

The four member flushes before `630b08d90` were the immutable dependency
batch, canonical root payload, selecting receipt, and final Pool sync. The
independent selector added two member flushes. A local candidate `2cdfc8f9b`
removed the final sync only on a quiet raw singleton with an exact activated
receipt at the append frontier. Pending snapshot pins still took the full
sync. Separate Linux guest cuts before receipt publication and after the
client acknowledged both reopened the expected data and snapshot.

Do not ship that candidate in isolation. Across two alternating 160-write
runs against its exact parent `f2f07b440`, member flushes fell from 960 to
800 with the same 11,616 sectors. There was no consistent throughput gain:
the parent reached 75.9 and 83.7 ops/s, the candidate 80.0 and 73.7. Its p95
was worse in both runs (20.11 and 21.43 ms versus 16.99 and 16.66 ms).
OpenZFS reached 323.2 and 418.8 ops/s at 5.91 and 4.81 ms p95 with 160
member flushes per run. All six arms reopened exact. Test the shared
checkpoint prepare and selector changes before revisiting this omission.

A separate fixed-working-set VM run reached 9,421 unpaced block overwrites
with the scheduler alone, 11,758 with obsolete filesystem descriptors also
retired, and 14,855 with superseded raw commit-group anchors also retired.
Each refusal preserved acknowledged bytes and both pins after owner loss.
`e69fa2e5d` keeps the current raw commit-group anchor and every held version;
raw reopen does not consult the superseded anchor history. `2e67748fa` keeps
an unchanged quota table or feature-root pointer only when strict Pool
receipt lookup verifies the exact bytes. Changed values still publish with a
new receipt. The raw-member tests covered exact held/current anchors and a
changed quota table after cold reopen; the mounted orphan test also passed.
Rocq checked the inventory and exact-equality properties, not the Rust or
media flushes.

With those two fixes plus the unmerged named retirement series, VM build
`acfe6aff` (CLI SHA-256
`70da25066e192bc6d529d580ce7956a22e405dc098cf7bcd4f8fb63f5de021ed`)
completed 65,536 synced 4 KiB ublk overwrites and 8,192 synced 4 KiB FUSE
overwrites on one 16 MiB raw member without artificial pauses. Selector
generation advanced to at least 193; the last sampled append window was
15,749,120 bytes. SIGKILL of the whole QEMU guest at the last acknowledgement
was followed by a fresh boot, exact reads of all 32 live and cloned block
pages and the live and snapshotted file, and clean export. A 16,384-write run
also passed an owner-only cut. This verifies fixed-working-set reuse on the
integrated candidate, not physical-drive power loss, changing-metadata
saturation, or the matched OpenZFS throughput/p95 gate. The named retirement
series must still land on `master`.

The independently rebased VM build `a3eb575b` (CLI SHA-256
`267ed2f1028022bf574eef17e5791bc1eeeb33600762023e9b44c945e29f5d09`)
repeated the 65,536 ublk and 8,192 FUSE syncs without a refusal. Both pins
and both live views were exact after a whole-guest cut and fresh boot. The
last sampled window was 15,749,120 bytes at selector generation 193.
The ordinary CLI lifecycle regression also passed with a separate
16,384-block/2,048-file owner-only cut. Session three will publish that
regression with the named retirement series; the live-packs owner retains
the named selection and scheduling changes.

Session three independently applied the `dc6627b4b` named series on top of
`43c4b38a0`, including the delivered mounted reclaim changes. The installed
integration build `5423e9db` (CLI SHA-256
`47b92a90703a1c36627b3f43ab2d5988356212b9ce3641db33837489ea92a089`)
passed the 16,384-block/2,048-file lifecycle regression on one 16 MiB member
with the original descriptors open. After killing the owner, the fresh
import recovered both live byte sets and both pins, then exported cleanly.
The regression still waits for the named production series to land; this is
not a result on `master` or a throughput comparison.

The optional canonical pack worker polls every 250 ms after an idle
follow-mode tick, rather than every 25 ms. Active work retains its 25 ms
pacing, and shutdown wakes a parked worker before joining it. Linux traces
observed the old 25 ms sleep and the new 250 ms idle wait. The canonical
volume test installed a refreshed map after a write and reopened with
exact bytes. Both live-pack tests and all four signed loopback mirror
cases passed. This checks worker pacing, not installed ublk throughput.

In the Linux signed loopback test on `tidefs/tidefs@67f010af4`, two
consecutive reads after a local pack miss each issued a range GET to an
endpoint that withheld its response. The reads took 2.07 s and 2.02 s,
versus 1.45 ms for a member-only read of the same range. All three
returned exact bytes. This shows a repeated timeout in the canonical
volume owner, not a mounted ublk latency measurement.

The opt-in range fallback now prefers verified member data for five
seconds after a transport timeout for that endpoint. A failed member
frame can still use the original remote probe, and completion still
rechecks the selected view. In signed Linux loopback tests the first
read took 2.02 s, and three subsequent reads took 2.01 ms combined
without another GET. A damaged member frame still got its exact remote
bytes during the preference window; a healthy member allowed another
probe after it expired. The mirror remains non-authoritative. These are
canonical volume owner results, not mounted ublk timings.

The canonical ublk test also passed with Linux `7.0.0-44-generic`. On
`tidefs/tidefs@7873ec776` with the test applied, the first 4 KiB direct read
issued one range GET and timed out in 2.08 s. The next three reads took
66 ms combined without issuing another GET. All four reads used the same
open disk, and the volume's data matched after export and reopen. This
is fault-path evidence from debug builds and a signed loopback endpoint,
not a production latency estimate or a test of concurrent demand.

HTTP 503 from an auxiliary range GET now triggers the same five-second
preference for verified member data as a timeout. On Linux ublk with a
signed loopback endpoint, four healthy reads made four range requests on
the control and one on the fix. Damage to the member still caused one
verified remote rescue on the same open device. Exact bytes survived
detach and reopen. This checks request routing, not S3 throughput or
cluster failover.

The optional canonical pack mirror retains at most eight failed receipts
for retry per worker. The initial uploads and local pack installation still
run when the queue is full. Detach diagnostics report omitted retries. In
the Linux loopback mirror test, all 11 initial uploads failed; the local map
installed all 11 packs, eight exact-key retries verified, and three retries
were omitted. Live and reopened volume bytes matched. This bounds retry
memory, not remote occupancy or durability; the test used the canonical
volume owner and signed HTTP requests, not a mounted ublk device.

**Shipped — standalone named-volume space reuse on one raw member.**
An ordinary `block attach --devices` export can retire obsolete named-volume
records without FUSE or closing the disk. Its existing Pool owner runs the
bounded retirement pass during idle time and, if due, before taking new
append credit. It does not run the pass inside the durable flush.

On Linux `7.0.0-44-generic`, a 16 MiB raw member held an 8 MiB volume and
snapshot. The earlier matched parent stopped at 1,448 synced overwrites
with `ENOSPC`. The release test of `6aa7d8735` finished 4,096 direct 4 KiB
write-and-sync operations and wrote a previously empty block after write
3,072 through the original descriptor. Both raw inventory selectors had
advanced to epoch 7. A whole-VM cut with that descriptor still open and a
fresh boot verified the acknowledged bytes, guard, and earlier snapshot.
Separate cuts before, between and after the raw inventory selector writes
recovered all 750 acknowledged operations and the same snapshot in every
arm. The landed change uses the same standalone retirement path; intervening
edits concern other carriers and debug-only capacity checks. The exact
installed `e2726bf7ee7f2dac7ebd02be12381ebfdf64eb3e` build repeated the
same 4,096-overwrite test on Linux `7.0.0-44-generic`. It wrote the new
block through the original descriptor and recovered live and snapshot data
exactly after VM loss. CLI SHA-256:
`4d11a504eab20a373bb474b83d7464de2b0b7ece86f75efabfea50cbe8fbbc1d`;
log SHA-256: `84175b5d645685d5cc03e32559b079aefefbf90418c6eeec20986c79c39d0e9a`.
This is not native or clustered reuse, S3 tiering, or durable-write parity.

**Shipped — named volume retirement on one ordinary local raw member.**
`20716298f` through `fe3ed29e0` let the mounted Pool owner retire obsolete
named-volume receipt/root pairs using the existing raw reuse planner.
A bounded scan follows only authenticated selected history and protects the
current, snapshot, clone, and pending lifecycle graphs. A detached older
volume view can still defer named retirement. No format or durability change.

The 16 MiB workload on `3c5829cc8` stopped at 776 synced ublk overwrites
and 97 file rewrites with `ENOSPC`; eight retries on the same ranges failed.
The integrated release from `ac7de0767` finished 12,288 synced 4 KiB ublk
writes and 1,536 synced FUSE rewrites, and allocated a previously unwritten
4 KiB range after write 8,192 through the original open volume. The original
clone attachment and FUSE file also stayed open. A guest kill and separate
boot recovered the live volume, read-only clone, original snapshot and
file byte for byte. Killing the guest before, between and after selector
updates recovered those same views at on-disk selector epochs 4/4, 4/5 and
5/5, respectively. Mixed/cut output manifest SHA-256:
`669601400c2d0faca465194e97f33821d82b695fbacd3fc7a13fd44f7ce6e27e` /
`a51f280065f07dd9f6896185826072e21e5ee082c0ab87ff2b2643050ab5ab70`.

The shipped runtime source matches the final tested `848af0d0e`; the only
difference is a backlog update. That exact release included the intervening
canonical-file `--zero` change, passed the mixed FUSE/ublk between-selector
cut and exact cold boot on Linux `7.0.0-44-generic`, and passed the named
retention regression and 17 raw checkpoint tests. Cut output manifest
SHA-256: `e83d7b0b9a2f5cc0dc2b61241610f13add1bc9037f5088fe1162dc8d07863df1`.
The checked `PoolCheckpointRetention` model covers retention and refusal,
not Linux device durability. These were VM kills, not physical power cuts.
This fix does not establish durable-write parity, pack relocation, S3,
native kernel reclaim or node/cluster jobs.

**Raw-mirror catalog rename and initial filesystem creation preserve
accepted writes.** On the installed `f07db91b9` control with two 10 MiB raw
members, refused `filesystem create` appended 16 sectors to each member.
With a held FUSE write and write-time ublk `ENOSPC`, 121 more renames
succeeded before the next rename reported uncertain publication. The rename
control stopped at that error; it did not test a subsequent FUSE `fsync`.
Control log SHA-256 (create / rename):
`6f36fb9799176fed0afea626d4c724520f9cec8ddd8768f0299c98f7eb148e95` /
`5f59ceda9cf95c6b123ab0f23c7a87aa1fb10e19cab59aa44841f064c2f6c67c`.

`66adcc24e` uses the existing coupled per-member append plan for published
local two-member Data and Metadata mirrors. An initial filesystem includes
its metadata, typed root, and catalog publication in that plan. The checked
`VolumeResizePublication` model covers preserved credit, unchanged tails and
name on refusal, and dependency ordering. Exact byte planning and device
writeback are implementation and carrier evidence, not theorems. No format,
bootstrap, ordinary POSIX rename, externally leased, or reclaim changes.

On Linux `7.0.0-44-generic`, the exact installed integrated commit
`24f322cd5f6ffd123ffcab8c46bbd7ae48ce7cf2` (CLI SHA-256
`12173d7f72bce116ddfc3abef46d462f2165e2db17b7dc0e7e83022578f938c3`)
passed five arms: mirror rename and create, both singleton regressions, and
mixed export. The first pressured mirror rename and create number 205
returned `ENOSPC` without writing any sectors on either member. The original
accepted FUSE write still synced, export was clean, and a fresh guest verified
both carriers byte for byte, the unchanged volume name, and the absence of the
refused filesystem. The mixed export arm refused while carriers were live,
then exported cleanly and reopened exact. Test log SHA-256 (mirror rename /
mirror create):
`59f91beb1d1a70bec13838b28044876adb4104563eceb0eaf5b55e1234976a8a` /
`916dfb5bb4c49a59bb79c377c6545bc7ab93c9d21665c2b4b4c7abce59fc0f5e`.
This does not establish parity or near-full allocation progress.

**A refused Pool property change preserves the selected value and accepted
writes.** On the installed `24f322cd5` mirror control, 128 pressured `pool set`
requests succeeded. The next reported uncertain publication, wrote 16 and
32 sectors to the respective members, and live `pool get` reported the
attempted worker limit (3) instead of the last confirmed value (2). The
control stopped at the visibility failure; it did not test a cold value or
subsequent FUSE sync. Control console SHA-256:
`ac69170f594dd8c0ea2e86427c66c7b4c0e2663e84f9fa6e4ccdaae50ef065bd`.

`24faa193d` keeps the proposal local to one publication, not in the staged
catalog that later writes can carry. On a qualified raw singleton or complete
two-member mirror, Pool properties share the catalog rename append plan and
preserve credit for accepted writes. Successful selection applies the worker
policy; an uncertain result retains the last confirmed live value and fences
mutation until reopen. The checked
[`PoolPropertyPublication`](../proofs/local-root/PoolPropertyPublication.v)
model covers known refusal, success, and uncertainty. It assumes correct
publisher classification; neither it nor the fault unit test proves media
ordering. The exact landed Runtime passed 78 fault-enabled tests. A separate
minimal-build test rejected an unsupported compression setting and recovered
an unrelated synced file without selecting that setting.

The exact default install from `e2726bf7ee7f2dac7ebd02be12381ebfdf64eb3e`
(CLI SHA-256 `4d11a504eab20a373bb474b83d7464de2b0b7ece86f75efabfea50cbe8fbbc1d`)
passed four checks on Linux `7.0.0-44-generic`: mirror and singleton property
pressure, mirror catalog rename, and mixed busy export. `ENOSPC` left every
member's written-sector count unchanged. The accepted FUSE write synced on
its original descriptor, both carriers exported cleanly, and fresh boots
verified the previous worker limit and exact data. Property gate log SHA-256
(mirror / singleton):
`bbced8aacad37ef80268ac304f85072e591cc4d45e7281b5c1ebf31b7fd3d0c9` /
`bc9792a65e42612bfc86e06ff54a6062ce6eb7eaea9db89921e229ab2461b679`.
No format, per-dataset policy, leased-owner admission, or reclaim change.

**Ordinary live catalog rename under pressure.** On the installed baseline
`b0b2b2640`, ublk hit write-time `ENOSPC` while a FUSE write was pending. An
idle sibling volume then renamed back and forth 378 times; the next rename
reported uncertain publication with `ENOSPC`, and the FUSE write failed
`fsync` with `EIO`. The data-only pressure checks did not cover this path.
`3ae226d07` admits a catalog-only rename through the same exact protected
append plan as resize, leaving pending write credit and the recovery reserve
untouched. No format change.

The installed `e776d62aa6cace507dfa4e573d96b77f7485df9f` package (CLI SHA-256
`485db9c0a823ca3c95b15622dfa140abed248dcabcf86ab6991a4516ead7cf15`)
passed `--mixed-hold-pressure catalog` on Linux `7.0.0-44-generic`. The same
live owner renamed the idle volume with credit. After 801 synced ublk
writes and its next write-time `ENOSPC`, rename refused without writing any
member sectors. The already accepted FUSE write still synced, export was
clean, and a fresh guest recovered the unchanged name and exact data on both
carriers. The same package passed `--mixed-resize-pressure` and
`--mixed-export`. Catalog gate log SHA-256:
`6369dbbffcb02ded69f69a780e01a8c4677a986607f27ba2208c8ea801056cc9`.
This covers ordinary raw singleton rename, not dataset creation, reclaim,
rollback, or externally leased catalog changes.

**A refused initial filesystem creation leaves accepted writes funded.**
On Linux `7.0.0-44-generic`, installed `b10d3b7b8` included the initial
metadata, typed filesystem root and catalog checkpoint in one admission
plan on a published raw singleton. After 777 acknowledged ublk writes and
write-time `ENOSPC`, `filesystem create --no-mount` returned `ENOSPC` and
wrote zero member sectors. The previously accepted FUSE write synced on the
same descriptor. A fresh guest recovered the exact data on both carriers,
listed no refused dataset, and mounted the successful control filesystem.
With the same gate, installed `e776d62aa` appended eight member sectors on
a refused create; a syscall trace separately identified its new raw record.
The gate drains prior kernel member writeback before taking sector counts;
it does not sync the held FUSE write. Create gate log SHA-256:
`3c9cf40230920e77be517c6ac489b10e84daa9c14b4f3365f3a6cf3aad3beb57`.
The same landed package passed busy export and a catalog-rename repeat.
The first catalog run timed out after the held write synced and before clean
export. This remains an observed timeout, not a diagnosed regression. The
admission change does not cover bootstrap, other layouts, external leases,
mounted file/directory writes, or sustained physical reuse.

Three instrumented repeats with the same installed binary and unmodified
220-second deadline did not reproduce the catalog timeout. Exact readback
began immediately after the sync and took 4.6–18.0 seconds. Both descriptors
closed in under 32 ms, and the last guest phase marker arrived at 87–170
seconds. All three fresh guests recovered the prior catalog name and exact
bytes. The original run reached the sync marker but not the readback marker;
there is not enough evidence to distinguish slow progress from a stalled
read in that run. No deadline or product path changed. Preserve this
failure for a repeat with per-carrier progress and timing. Slowest repeat
log SHA-256:
`954dfaa452fa725c27fd3a1c2c71cff7a6a801238dddf50d0d3c2851e781d230`.

**An accepted write can still sync under sibling pressure.** The installed
`b0b2b2640` package passed both `--mixed-hold-pressure` arms on a fresh
16 MiB singleton member with Linux `7.0.0-44-generic`. A held FUSE write
synced after ublk reached write-time `ENOSPC` at 803 acknowledged overwrites.
A held ublk write synced after the file reached the test limit of 512 synced
overwrites; this arm did not exhaust the member. Each arm checked both live
images, exported cleanly, and recovered the same acknowledged bytes, holes,
guards and geometry in a fresh guest. This covers one outstanding direct
write per arm, not writeback-cache insolvency, sustained reuse or throughput.
FUSE and ublk log SHA-256, respectively:
`d0e563b71e20ac3f8b200c1a5bfe63029084836dbddab2ac38d7142fef3b3678`,
`4dc08c42596e7ac4bde6c86241392ab1d1af02138a783acc742f55ffd123d2f6`.

The integrated [mixed low-space gate](../validation/power-cut/README.md#mixed-low-space-refusal-and-reopen)
checked a different outcome: clean export after admission refuses. The
installed default package at `570505e770b82b0f23206f447b00008e5917ad98`
(CLI SHA-256 `5960bad64acd8c71ff28c96254925642d5349eaa7d40151b98ba0edbc839c35d`)
ran twice on fresh 16 MiB singleton members in Linux `7.0.0-44-generic`
guests. Each run synced 640 named ublk and 80 ordinary FUSE overwrites;
the next direct ublk write returned `ENOSPC` before its flush. Both still-open
carriers read back all acknowledged pages, holes and guards exactly. The
Pool drained, wrote `EXPORTED` to the member label, and reopened both
carriers byte-exact in a fresh guest. This is safe refusal and clean close,
not sustained reuse. The held-write gate above checks a separate boundary. The
summary log SHA-256 for both runs is
`975f1aabd6095a0b3878d061d3ee82bfb5799f8fc5779d43250c5fc038c14dfe`.

A traced repeat on the same source reached the exact current root in 53
checkpoint plans. Every successor window was smaller than the remaining
append window; the last was 61,440 bytes versus 473,996 bytes. Giving the
planner another turn does not remove this limit. First bring ordinary named
retirement into the existing checked Pool projection; the older held-witness
failure after selecting an inventory is a separate regression.

A no-format-change candidate on `fec85d82b` added ordinary named retirement
under the same Pool checkpoint that handles file pairs. On one 16 MiB raw
member with Linux `7.0.0-44-generic`, it completed 12,288 synced 4 KiB ublk
writes and 1,536 synced 4 KiB FUSE writes. A new block allocated after
8,192 writes was exact on the original attachment. After SIGKILL of the
whole guest, a fresh guest recovered the live volume (including the new
block), clone, restored snapshot, and live file byte-for-byte. The raw
image taken before cold boot had inventory epoch 49, with 1.65 MB of
framed inventory records and a 10.29 MB append tail. The inventory still
held 1,519 old filesystem root descriptors. A detached older volume view
still defers named retirement rather than advancing with a sparse witness.

The Linux Pool regression excluded an unselected prepare and showed that a
blocked named pair retains its nomination history while a separate file
pair retires. The candidate code is local (`e3e4c0c1b`); the tested CLI
SHA-256 was `98d667b33fdca2a183bf3ee8eff21dc8bf6a1a0391411f0f9b1ea3a07e943e78`.
The verified output manifest SHA-256 was
`fe4eab04e2bb8bcdd162e31a4e39f2605dd4f774f5d337cefc5f5f7a5665ef09`.
This run does not qualify steady-state reuse, selector cuts at individual
barriers, or OpenZFS throughput/p95 parity on the integrated revision.

The guarded candidate (`76073337b`, local; CLI SHA-256
`61b91a37964744ad7319d08e234bd1fe1fff10220c770999a91f0be30aac019b`)
repeated the 12,288 ublk / 1,536 FUSE writes and new allocation live.
Cold recovery returned exact live, clone, snapshot, and file bytes.
Before, between, and after the raw checkpoint selector writes, three
separate whole-guest kills left selector epochs 4/4, 4/5, and 5/5 at
1,296/1,296/1,672 completed block writes. Every cold recovery was exact.
The focused Pool test also rejects file retirement against a mismatched
mounted canonical root. Mixed and cut output manifests (SHA-256):
`3d029ed9d417b0a2b39898dad04f1b54dbd111a1bcb94d07d06ae788512873c4` and
`965d4193a58a363f8e69de0bb9a5eb5c588e2d078371efc395376bee91193fc0`.

The same CLI still misses the durable-write gate. Three alternating
160-write QD1 rounds with 4 KiB direct overwrite + `fdatasync` returned exact
bytes after reopen. TideFS median was **171.16 writes/s and 8.68 ms p95**;
OpenZFS was **482.33 writes/s and 3.64 ms p95**. TideFS issued 480 backing
flushes per round against 160, and wrote 7,192 versus 2,568 sectors (median).
Three alternating runs of the ext4 `generic/263` and `generic/647` subset
passed functionally on both carriers, but median elapsed was 23.51 s versus
10.58 s (2.22×, target ≤1.25×). The `generic/263` median was 22 s versus
10 s; `generic/647` rounded to 0 s on some runs and does not by itself qualify
timed parity. QD1 and timed xfstests output manifests (SHA-256):
`23533d737e2c9a8eade365f29ca7c1edeace04869f7bd70c81c45e39221c060c` and
`7b24a7be094a154a51e8a2471e7fce41e9ff559fa68bd39ddf1ef86305b5e346`.
No runtime code in this evidence update.

Unmerged `b4a1eacaf` preserves exact held witnesses in the inventory without
restoring the missing links or treating staged receipts as selected. On one
16 MiB Linux guest member it completed 12,288 synced 4 KiB ublk overwrites
and 1,536 synced FUSE overwrites, then cold-verified the allocation made at a
previously empty block offset after write 8,192. The original source, clone,
and file descriptors stayed open until the host killed the guest. The live
volume, file, clone, and restored snapshot all matched. Separate fresh media
cuts before, between, and after the fifth inventory selection also recovered
all four exact views. These are guest loss tests, not physical power cuts.

In two matched 160-write runs on the later unmerged `dc6627b4b` against its
upstream parent `891e60869`, both TideFS builds issued 800 member flushes
and 10,304 sectors per run. Parent throughput was 95.2 and 88.5 ops/s at
16.42 and 17.98 ms p95; the candidate reached 97.8 and 74.7 ops/s at 14.56
and 21.54 ms p95. OpenZFS reached 303.2 and 383.4 ops/s at 5.97 and 4.92 ms
p95 with 160 flushes. All six arms reopened exact. The two rounds do not
isolate a candidate latency change. Neither TideFS build reached OpenZFS
parity, and the timed xfstests gate is not qualified for this candidate.

**Taken — live-packs delivery agent:** connect ordinary named-volume
overwrites to Pool-owned retirement. Keep the live map, snapshots, clones,
and outstanding handles readable; bound the work and keep it outside the
flush critical path. Exercise a fixed working set on a small member through
the original ublk attachment and check exact bytes after a separate cold
reopen. The handoff should omit verified dead object/receipt pairs in one
existing singleton raw inventory selection, rather than syncing each object
separately. This covers the named-volume graph and the candidate interface to
that selection; it does not change the allocator, selector, filesystem
orphan indexing, queue geometry, or shared commit barriers.

`125f48f2` protects exact open volume views during existing retirement. A
removed volume stays readable through its original handle; retirement leaves
the pinned keys pending, can advance an unrelated plan, and retries after the
last handle closes. The old implementation lost that handle's data. The
fault-enabled Pool Runtime suite and both ordinary named ublk guest crash cuts
passed on the landed code. This does not yet retire keys released by writes.

A separate nested Linux guest on `125f48f2` kept one `O_DIRECT` descriptor open
on one mounted 8 MiB member, overwriting 32 fixed pages and syncing each write.
Write 425 returned `ENOSPC` before `fdatasync`. All 32 last-acknowledged pages
and an independent guard matched on that descriptor and after killing the
guest and booting cold. The mounted owner then refused snapshot rollback with
`ENOSPC` after releasing the export. This run establishes neither snapshot
byte recovery under exhaustion nor physical reuse by the original attachment.

**Sparse volume and writable clone creation leave accepted writes funded.**
`cc18cb577` plans the typed volume root and selecting checkpoint before
appending either on an ordinary raw singleton. The plan protects pending
write credit and existing reservations. The checked
[`VolumeResizePublication` model](../proofs/local-root/VolumeResizePublication.v)
covers protected bytes and refusal before append; the carrier tests check
the actual Pool path and do not claim physical power-loss safety.

On installed control `142e4dd27`, 60 clones succeeded under pressure; the
next attempt wrote 24 member sectors and reported uncertain publication.
Sparse volume creation passed that carrier control but violated the same
credit rule in the exact-capacity runtime test. Both variants pass the
runtime test with the fix. On the exact installed `c1804b3ff` package
(CLI SHA-256 `1993069324c5401ba06efdd576ecbac80cca938a9c1582c142a9d36c49a8d24e`),
Linux `7.0.0-44-generic` in KVM refused the first provisioning request in
each run after 1,777 synced named ublk writes. Both refusals returned
`ENOSPC` without writing any member sectors. The previously accepted FUSE
write synced on its original descriptor. Both carriers matched byte for
byte live and after a fresh boot; the existing snapshot remained available,
and neither refused name appeared. An intermediate clone run had timed
out after refusal, before observing the FUSE sync; it was not counted.
The exact landed package also passed the ordinary ublk prefix gate with two
VM cuts and the busy-export gate with both carriers live. These results do
not cover other layouts or establish durable-write performance parity.

**Ordinary named volume snapshot creation at the append limit.** On the
installed `8d2fe3b20` control, 56 snapshots succeeded under pressure; the
next attempt wrote 56 member sectors and reported uncertain publication.
`8f6095c41` puts the snapshot root, updated source root, receipts and
selecting checkpoint in one exact admission plan on a local raw singleton.
It preserves pending write credit and durable file reservations. Ten focused
PoolRuntime tests passed; the [checked model](../proofs/local-root/VolumeResizePublication.v)
covers known admission refusal and preservation of granted credit, not media behavior.

The exact default Nix install from `142e4dd27` (CLI SHA-256
`8623ca3517a6a8e0d9f168ca82f4ff201a029624092242582cfdbbc22a7ea1c3`)
passed the mixed gate on Linux `7.0.0-44-generic`. After 1,777 acknowledged
ublk writes, the snapshot request returned `ENOSPC` without writing any
member sectors. The previously accepted FUSE write synced on its original
descriptor. Clean export and fresh import preserved both carriers' exact
bytes and the existing snapshot entry; the refused name did not appear.
The ordinary named ublk pre-selection guest cut and busy-export checks also
passed on the same package. This does not qualify other layouts, physical
power loss, or OpenZFS-class performance.

**Named-volume admission protects accepted writes on a raw mirror.**
`79a28e92e` prices the same coupled-root obligation for volume snapshots,
sparse creates, clones, and resizes against each healthy raw member before
writing either. On the old installed `7d643db85` control, a volume snapshot
at the limit instead reached a root write and then returned an uncertain
result. The existing `VolumeResizePublication` mirror model covers
insufficient credit on either member; it assumes each member is priced
correctly. The unequal-member storage test checks the actual frontiers.

The installed default package from `f07db91b9dc6155facc6ea31b0861f2b012960b2`
passed five mixed FUSE/ublk pressure cases on Linux `7.0.0-44-generic`.
Volume snapshot, sparse create, clone, and partial-chunk shrink refused with
`ENOSPC` and no writes to either member. The original FUSE descriptor then
synced its already accepted write. Both carriers read exact data live and
on a separate boot, with the selected catalog intact; the refused shrink
also preserved the old geometry and the would-be truncated bytes. The
filesystem-snapshot case likewise preserved the held ublk write. Clean
export, busy mixed export, and the separate interrupted ublk prefix check
passed on the same package. These results do not qualify degraded layouts,
sustained reclamation, physical power loss, or OpenZFS-class performance.

| Installed artifact or run | SHA-256 |
| --- | --- |
| `tidefsctl` | `a728d0155f6f72ee32cd980edb46808cb7e005d8f4db96406a24accf42d9d0ca` |
| Filesystem snapshot | `503fc8fe915e93282a55c8b5b783bbeba34f40d0f6f58c16a45b58ee16c06449` |
| Volume snapshot | `9d68eb0591af0a18f5570fd7592ca4edff5d021da62761cb8c256d5699821804` |
| Sparse create | `8e649c238204ab1277682a78868589a2f06c89c61eab39d97d5e27b57218e974` |
| Clone | `744ae56146329c62b7a275fffbdb6541bd3e62f766b55d97b6e5439bb6af7f48` |
| Resize | `ee95148c2dd5fd05f59f4be766c0a11944f110be7bd7e0fcd8d2d4e3baf9e6d7` |

`9055ba90` fixes that rollback refusal on an ordinary single-copy raw Pool.
Rollback uses the existing checkpoint reservation for its fixed-size semantic
root, which points to the map the snapshot already retains. Data writes still
have to pass payload admission. On a copy of the exact 8 MiB member, the
landed binary preserved all 424 acknowledged overwrites across a guest cut
before the rollback checkpoint receipt, then restored and verified the
snapshot through the mounted owner. This does not reclaim overwritten data.

The **unmerged** named-retirement candidate `e884ef94` completed 4,096
unpaced 4 KiB durable overwrites on one mounted 8 MiB raw member after a
real `BLKDISCARD` on the source. The original source and clone descriptors
stayed open. The source returned zeros for the discarded page, while the
clone returned the original bytes. Both raw selectors reached epoch 48.
After killing the guest with both descriptors open, a separate boot verified
the live source and clone and restored the exact snapshot. This does not
establish file-carrier or pack-backend support.

The matched release run used the same Linux host and loop backing, 160
`O_DIRECT` 4 KiB writes each followed by `fdatasync`, and clean reopen with
exact bytes in every arm. `63ca2b96` (the preceding local candidate) reached
92.9–94.0 ops/s and 16.57–16.84 ms p95. With the upstream singleton
receipt-read change, `e884ef94` reached 100.7–103.5 ops/s and 14.06–14.25 ms
p95. Both issued 640 member flushes per arm. OpenZFS reached 309.4–328.2
ops/s and 5.62–5.87 ms p95, with 160 member flushes. These trials do not
isolate the receipt-read change from every intervening commit. The matched
performance gate remains unmet.

`fac1194b` binds each ordinary Pool commit to the recovered per-member
record sequence rather than a byte offset that could move backwards on reuse.
Replay stops at a stale record or a PUT missing its matching footer on the
active tail, and refuses the same damage inside a selected sealed range.
`b84b7ddc` exercised both raw-tail cases and verified ordinary read-only FUSE
import refused a damaged sealed PUT. Restoring it allowed import and exact
readback of 12 MiB; both named ublk recovery tests also passed. The frontier
checks framing, not PUT payload integrity, which remains checked on exact
reads. No power cut or range reuse was exercised. The change leaves the
canonical Pool root selection and named-volume flush barriers unchanged.

`e2f12871` prevents Pool-bound raw members from rewriting the existing append
prefix for space. Immutable data batches check physical payload and receipt
bytes by member before appending, leaving a small tail reserve. In four
Linux 7.0.0-44 two-member FUSE runs, the mount returned `ENOSPC`, then exported
and reopened read-only with each acknowledged file intact (93–107 MiB per
run). An independent run of the same revision on two 64 MiB Linux loop
members preserved all 103 MiB acknowledged before exhaustion, but the next
file `fsync` returned `EIO` and clean export was refused. Read-only reopen
after killing the owner recovered all 103 files exactly. That refusal was
a known Pool capacity error. FUSE now preserves it as `ENOSPC` and still
reports uncertain publication as `EIO`. The clean-export defect remains:
reserve space for the complete pending commit, not just its payload, and
charge it across FUSE and ublk.

Ordinary named ublk passed two-pool identity and recovery. The same build
also refused the 60th fsynced overwrite of a 4 KiB page on one 64 MiB loop
member. It returned `ENOSPC` on FLUSH; after killing the owner and reattaching,
the 59th flushed version and an unrelated guard page were exact, and clean
detach/export succeeded. Neither test demonstrates reuse or power-cut safety.
Require out-of-place placement, checkpoint publication, and reuse of a
retired range on the same live ordinary owner.

`286b64ba` caps mounted data availability and ingress by actual raw append
headroom after the reserve, rather than treating superseded records as free.
The mounted `statfs` regression charges eight fsynced overwrites of a 1 MiB
file and checks the surviving bytes and free-space bound after reopen. This
is not an outstanding-write reservation. `18856109` binds each new ordinary
Pool root to the per-member append ends preceding publication. Cold open
refuses a present member that recovered less than the recorded prefix;
existing record and placement checks still provide payload verification. On
`cb4bbc6c`, the cold refusal regression, mounted snapshot recovery after
owner loss, and both ordinary named ublk recovery tests passed. This check
does not authorize reuse and is not a power-cut test. The changed Pool-root
encoding replaces the previous development layout in place.

`be8fad4f` seals append spans on ordinary raw Pool members. It first syncs
the old prefix and an empty successor, then writes and syncs the seal without
changing the old terminator. The raw-media regression on `144130e1` refuses
a successor behind a missing, torn, or foreign seal. The real two-member FUSE
exhaustion test returned `ENOSPC`, then exported and reopened with all 97 MiB
of acknowledged files intact. Both ordinary ublk recovery tests passed,
including exact recovery of the last flushed page and its guard after owner
loss. These tests do not cut kernel or device power. A span is not free just
because it sealed.

`9cf9edfc` selects ordinary raw member spans from two fixed sectors. Both
sectors must name the successor before new writes enter it; a writable
owner repairs a missing or stale copy before appending, and read-only open
never repairs it. On `119cc1b9`, replay ignored damaged old terminators,
rejected an unpublished descriptor, recovered from one surviving current
copy, and refused corruption in a selected descriptor. Mounted FUSE
snapshot and accounting recovery and both named ublk recovery tests passed.
`318e5af3` also recovers when either selector sector returns an I/O error.
On `f7a3678c`, Linux device-mapper returned `EIO` for each selector in turn;
the ordinary read-only FUSE mount recovered and returned exact bytes from
before and after the span transition. This does not test writable operation
with a permanently unreadable sector.

`74b36419` requires a valid footer and integrity trailer before raw replay
applies a deletion. In `b1f4eee1`, a torn active-tail delete preserved the
preceding value and could not satisfy a Pool root that required the delete's
end. Damage to a selected span's delete instead refused open. The ordinary
mounted accounting, snapshot recovery, and selector read-failure tests and
both named ublk recovery tests passed. No space became reusable.

`165204e1` moves one bounded sealed span under the ordinary Pool retention
owner. It syncs and verifies the copy before publishing both selectors, and
keeps the original record addresses and physical lifetime IDs. `799934ff`
checks both selector commit cuts, stale-copy repair, and a later span change.
At `1412b651`, Pool maintenance moved 8,596,190 raw bytes. The FUSE test erased
the old record range on disposable media, recovered all 12 acknowledged MiB,
then wrote and recovered a new file. Both named ublk recovery tests also passed.

The relocation preserved every record and consumed append headroom. It proved
that old physical addresses can stop serving reads, not that space can be
reclaimed. Do not extend the first-span special case into the allocator. The
ordinary recovery path must select the live metadata and exact physical
placements from a bounded Pool checkpoint, rather than keep every historical
record replayable. Make allocations and exact retirements work for arbitrary
ranges and recycle superseded metadata too. Retain everything reachable from
any recoverable root or open reader. Use the same allocation state for FUSE
and named ublk; the separate reclaimable member fixture does not establish
that behavior. The proposed checkpoint and repeated reuse are not implemented.
Selector cuts in the relocation test were staged, not actual power cuts.

`e2a63e46` replaces the special-case relocation with an exact raw-member
inventory checkpoint under the existing selectors. The maintenance path
compares the inventory with replay of the synced records before it publishes;
reopen uses the selected inventory and replays only the suffix. `122c5147`
recovered all 12 acknowledged MiB through ordinary FUSE after invalidating the
older descriptor, then recovered a later write on read-only reopen. It also
refused to publish over a damaged deletion. Both named ublk recovery tests
passed without enabling reuse. This is not yet a shared allocator checkpoint:
it keeps every put version, publishes no free ranges, and has no power-cut
result. Do not treat its 32 MiB inventory cap as bounded steady-state recovery.

`8b376fe6` drops only obsolete versions of the raw member's reclaim queue
rows from that maintenance checkpoint. It keeps the live row, pending
reclaim references, and explicitly held locations. With `70464e89`, a real
FUSE export and import recovered all 12 acknowledged MiB with 59 obsolete
rows absent from the 51,358-byte inventory. The raw-store test invalidated an
omitted row on media and recovered both the live row and an exact held version.
Rocq checked the projection and selector-cut model, not the media barriers.
The allocator still cannot reuse those bytes. Ordinary reuse still needs
Pool-owned retirement of exact payload and placement generations, followed by
a checkpoint that publishes reusable ranges without exposing them to a
recoverable predecessor. Keep receipt versions needed by interrupted member
replacement; a raw index entry disappearing is not retirement authority.

Shared Pool-root recovery landed in `30c9ec2c`. The exact published
revision with coalesced receipt reads passed three ordinary named ublk
guest cuts, including 16-byte damage to the unreceipted payload, plus
forced checkpoint rollback and all 48 Pool Runtime tests. The cost of the
existing barriers remains open.

Ordinary FUSE writable recovery landed in `d9d850c5` with the whole-VM
regression in `b23c1dfa`. On `3b4ddaba`, killing the Linux guest after the
replacement Pool-root payload's `fdatasync` but before its receipt recovered
both acknowledged files, yet the next file's `fsync` returned `EIO`: its
transaction ID collided with immutable keys left by the interrupted commit.
Mounted publication and intent replay now select a vacant transaction ID in
the correct root-ring slot rather than reusing those keys.

The release `tidefsctl` built at `b23c1dfa` (SHA-256
`b950d7c7a1c18a1920039d7887817d8765650a25e56bb2b5646aaae46478acd3`)
passed that same ordinary named-Pool cut on Linux 7.0.0-44: both acknowledged
files reopened exactly, a new file and its directory synced, scrub passed,
and all three files reopened exactly after export and read-only remount.
The explicit-member rename/ublk crash suite also passed, including torn
publication and corrupt reads. All 50 fault-enabled Pool Runtime tests passed.
Three named ublk tests passed on Linux: idle close in 251 ms, two same-size
Pools reopened without crossing disks, and an 8 MiB Pool returned `ENOSPC`
on write 495 and preserved the previous flushed data and guard after owner
loss. The VM cuts do not establish physical power-loss behavior.

**Capacity-sized named volume map.** `eeaeefb18` derives the radix depth
from committed volume capacity instead of rewriting eight map nodes at
any capacity. Resize and retained snapshot roots use their own geometry;
publication and barriers are unchanged. The existing on-disk encoding
changes in place with no legacy reader. Recreate disposable development
Pools with volumes. The [model](../proofs/local-root/VolumeMapDepth.v)
proves the radix coverage and zero-parent indexing rules; 54 Runtime
unit tests passed, including resize and snapshot restore across the
256 MiB boundary.

The default Nix install from `fdebfb88975b06e8ad154ef6b4147439922e6502`
(CLI SHA-256 `8bb66e74418d64ccc33982f603a94a7a1c3328595f2bb42692bb31db47b4d778`)
passed ordinary ublk recovery after a Linux `7.0.0-44-generic` VM cut with
acknowledged writes on either side of the growth boundary. It verified
holes after shrinking and regrowing, exact snapshot rollback, clean
close and reopen, shared FUSE/ublk checkpoint recovery, repeated mixed
owner loss and standalone sync-error fencing. The map cut log SHA-256
is `78d5f52b3383bd08628cd3d5e08d6a9192fc5a28d1f73db3bc5a5905a081051f`.

In the matched nested-guest comparison, candidate `c7599d1d7` and fixed-depth
parent `72cb7fdbe` each ran two arms of 160 direct 4 KiB overwrites followed
by `fsync`, on fresh 64 MiB volumes using the same 1 GiB loop member size.
Backing writes fell from 9,008 to 7,208 sectors per arm (20%); backing
flushes stayed at 480. The candidate reached 149.7–165.2 ops/s (p95
7.23–8.00 ms); the parent reached 134.3–146.6 (p95 8.07–8.58 ms). The
matched OpenZFS zvol reached 426.4–495.1 (p95 2.22–2.86 ms), with
3,384–3,408 sectors and 162 flushes. All six arms reopened with all 32
updated pages and the independent guard exact. This shows lower write
amplification, not OpenZFS-class durability performance. Comparison
log SHA-256: `3eb463bd2dbb268115c5f50e96b6700b8c120a89a0a67ad2cd4aee7268de04e6`.

**Taken — session six:** reproduce and reduce the cost of a flush-acknowledged
4 KiB overwrite on ordinary named ublk. Compare both throughput and p95 on
the same QA host and media, and verify exact data after reopen. Keep the
successful flush's current recovery guarantee; do not take over physical
reuse, cross-dataset admission, or clustered ublk.
`fd3af0cd8` skips the duplicate receipt-generation ceiling read within a
bounded shared checkpoint. The Pool validates the ceiling before planning;
the exclusive owner does not change it during planning, and the bound
covers every new dependency receipt plus the selecting root. The final
barrier still validates authority independently. Serial paths and marker
extensions are unchanged. The [model](../proofs/local-root/ReceiptCeiling.v)
checks the generation bound. Five focused Store tests passed, including a
damaged ceiling that fenced the owner before it wrote a dependency.

The exact default Nix install from `8d2fe3b20` (CLI SHA-256
`86e009928c2e54e41a96fa7044932326f8cdca62ac40e65a7490cc0cc7b2b287`)
passed the named ublk/FUSE KVM cut before selection, exact recovery and
successor reopen on Linux `7.0.0-44-generic`. It also refused a busy export
with both carriers live, then exported cleanly and reopened byte-exact.
After 1,778 acknowledged ublk writes, filesystem creation refused without
writing member sectors, the pending FUSE descriptor synced, and fresh
import recovered both carriers with the refused name absent. The first
candidate run used software emulation and timed out before guest output;
`8d2fe3b20` makes the named checkpoint gate use KVM. The tests do not
measure a latency or throughput gain and do not establish parity or
physical power-loss behavior.

The canonical checkpoint on an ordinary single synchronous raw member no
longer updates the private raw commit group. The shared Pool still persists
and verifies the exact payload before writing its selecting receipt. Neither
carrier selects a root.

`f2024c34` retired only the singleton canonical checkpoint pair through the
verified raw inventory. `35ed08746` also reuses the selecting receipt's
synchronous append flush when the member has no strict barrier work pending.
In the candidate comparison against `f2024c34`, backing flushes dropped
from 800 to 640 per 160 overwrites; both issued 9,088 sectors and all four
arms reopened byte-exact. Throughput ranges overlapped.

The exact `35ed08746` CLI (SHA-256
`e9bef70641c7e0c98dece68c7c6963fef34fe8c33b996f59d74db25af0b28418`)
passed both existing VM crash suites. `87e0556d` fixed an integration test
that still expected a generic error for an occupied immutable key. The
corrected Runtime gate passed 55/55; the three named ublk checks passed,
including exact last-flushed data after `ENOSPC` and owner loss. In the exact
CLI comparison, TideFS reached 107.4–114.6 durable ops/s (p95 13.83–15.06 ms)
versus OpenZFS 382.2–410.3 (p95 4.54–5.21 ms). All four arms reopened exact.
OpenZFS-class performance is not met.

The raw canonical receipt selector and mirror rollback are on `master`
(`630b08d90`, `6b7feaaf6`). A record append no longer selects a root. Each
raw member verifies its prepared receipt before changing its member-bound
selector copies. A split selection on a complete unchanged roster needs
an exact prepared successor and the same exact predecessor, not the greatest
receipt generation. The unreleased raw layout changes in place; regenerate
development media. See the [writeback design](design/pool-writeback-and-reuse.md#separate-the-canonical-receipts-identity-from-its-selection).

Before the fix, `35ed08746` refused import for the same receipt key and
generation both when the [regression](../validation/power-cut/README.md#ordinary-fuse-damage-the-selecting-receipt)
damaged a prepare and when it damaged a checkpoint after client `fsync`.
First mount also hit a receiptless root and then an occupied transaction
key on intermediate builds. A later mirror candidate refused a split
roster after the first selector had persisted. These are historical failures,
not descriptions of the landed protocol.

The integrated candidate `57dabdaf0` passed nine Linux 7.0.0-44 VM gates:
ordinary FUSE; first publication; pre- and post-acknowledgement receipt damage;
explicit-member FUSE and ublk; the mixed mirror payload cut; and mixed mirror
and `2+1` erasure cuts on either side of first selection in each carrier
order. The damaged lagging prepare refused read-only mount without changing
any image. It also passed nine focused Store tests, 55 fault-enabled Runtime
tests, and the three real named ublk recovery tests. The default Nix install
(CLI SHA-256 `070f7c26815c0da92683d922e67a6806ff72bddb809b741a8bef35de194c4d76`)
passed the ordinary and explicit-member VM suites and the named ublk ext4
shutdown and fresh-owner reopen gate.

That installed candidate measured 95.6–105.7 durable overwrites/s, p95
14.22–15.24 ms, versus the matched OpenZFS zvol's 334.1–428.8/s, p95
4.37–6.32 ms. All four 160-operation arms reopened with all 32 pages and the
guard exact. TideFS wrote 11,648 512-byte sectors and issued 960 backing
flushes per arm; OpenZFS wrote 3,408–3,432 sectors and issued 162 flushes.
This does not meet throughput or latency parity. These are VM/process tests,
not physical power-cut qualification.

The exact landed revision `6b7feaaf6` passed all nine Linux VM gates, nine
focused Store tests, 55 fault-enabled Runtime tests and three named ublk
recovery tests. The full-volume test recovered the last flushed data after
`ENOSPC` on overwrite 533 and owner loss. Idle close took 177 ms. The exact
Cargo CLI SHA-256 was
`dcff5a9238fbd63ffd6fd7d0525f49d29cbe37789c506e3b7e01b77318b2ea96`.
The default Nix install (CLI SHA-256
`5c6fe616a38248fc25bfafbf3fe313405be35674d782e26e48f77eff4f612d41`)
passed ordinary FUSE, explicit-member FUSE and ublk, and named ublk ext4
shutdown and fresh-owner reopen. The explicit-member gate retried after a
QEMU guest IO-APIC timer panic before TideFS started. No physical power cut
was tested.

The independently built default package from `tidefs/tidefs@81d8159e`
produced the same CLI digest and passed four checkpoint decision gates on
Linux `7.0.0-44-generic`. At first singleton publication, a VM cut after
writing the root payload recovered the exact selected bytes. Damaging the
singleton receipt before acknowledgement recovered the predecessor; damaging
it after acknowledgement caused import to refuse. With ordinary Linux FUSE
and named ublk sharing a two-member mirror, cutting after both members
prepared but before either selected the new root recovered the predecessor
in both sync orders. After the first selector, recovery found the exact
successor in both orders. Damaging the lagging member's prepared record in
the file-first case refused import without modifying either member. After
restoring that record, a fresh owner recovered both carriers' exact bytes
and verified them again after clean export and reopen. These were disposable
nested-KVM guest cuts, not physical power cuts.

The exact installed `6b7feaaf6` package reached 63.7–63.9 durable
4 KiB overwrites/s, p95 20.41–22.37 ms, versus the matched OpenZFS
zvol's 267.1–302.8/s, p95 5.29–5.94 ms (2.2.2 userspace, 2.4.1 kernel
module). Linux 7.0.0-44, the same
`loop0` and 1 GiB backing images, a fresh 64 MiB volume per arm, and one
`fsync` after each direct write. All four 160-operation arms reopened with
all 32 overwritten pages and a guard exact. TideFS wrote 11,648 512-byte
sectors and issued 960 backing flushes per arm; OpenZFS wrote 3,384–3,408
sectors and issued 162 flushes. OpenZFS-class performance is not met.

`bd73b3310` lets the second selector sync cover the final Pool barrier
for a shared singleton volume checkpoint. Both selector copies still have
independent writes, syncs and exact readback. The Pool checks receipt
authority, and uses the full barrier if the raw member has pending metadata,
selector repair, or a span transition. The
[model](../proofs/local-root/SingletonPreparePrefix.v) checks the decision;
it does not prove that the Linux device honors the sync.

The exact default Nix install from `bd73b331033956630dd4311c746a36b47745fc33`
(CLI SHA-256 `683f5e357d6c8989316b7788695859b669de95adf5cac4fbc9901ff257eb42fc`)
passed the ordinary named ublk cut before selection, recovery of acknowledged
predecessor bytes, exact successor reopen, the owner fence and retired-slot
recovery, and the ordinary FUSE receipt cut. All four checks ran on Linux
`7.0.0-44-generic` in a disposable guest. This is not a physical power cut.

On the same Linux guest, four interleaved pairs of 160 direct 4 KiB QD1
writes with `fsync` used **480 vs 640** backing flushes against unchanged
`e17bde708`; both wrote 9,008 sectors. The landed build reached 74.75–145.16
ops/s at 8.15–21.77 ms p95; the control reached 90.43–140.04 ops/s at
8.27–14.54 ms p95. Two pairs improved; two regressed. The OpenZFS
`sync=standard` zvol averaged 352.99 and 482.98 ops/s in its two runs
(4.64 and 2.37 ms p95, 162 backing flushes each). All ten runs reopened
with all 32 pages and the independent guard exact. The flush reduction is
repeatable; the timing improvement is not. Log SHA-256:
`516556f5480f0190424303574972192c1bc4985b144aa37c610ad04ce4084d54`.
OpenZFS parity still requires more than the checkpoint flush reduction.

Do not put the two live selector copies behind one flush: a cut can tear
both. Writing a disjoint pair avoids that cut, but must also invalidate
both old copies durably before acknowledgement. Otherwise loss of both
new copies can reopen the old checkpoint instead of refusing. Keep the
current two selector barriers and do not add another pair to the format.

`bb48cb6e` landed shared root/receipt preparation for one clean, synchronous,
direct raw member. Both selectors and the final acknowledgement barrier are
unchanged. The exact landed release CLI (SHA-256
`f0da79952cfc0d346972d6a8d029bb3c815a10a7a754909f00b6575aae2b5984`)
passed 55 fault-enabled Runtime tests, all nine VM gates, and all three
Linux named ublk checks. A full 8 MiB Pool returned `ENOSPC` on overwrite
533; a fresh owner recovered the last flushed bytes and the independent
guard. Idle close took 352 ms. The same source in the default Nix install
(CLI SHA-256 `ce5d963638996a573aed0f256f711f4c0a40a7913bec7429635841d15d23b98c`)
refused a wrong same-size member without changing it, reopened clean ext4
and verified both fsynced files, passed the ordinary FUSE and first-mount
cuts, refused post-acknowledgement receipt damage, and recovered the
explicit-member FUSE/ublk state after VM cuts. These are VM and process
cuts, not physical power cuts.

Four interleaved 160-overwrite pairs on Linux `7.0.0-44-generic` compared
that installed CLI with its exact parent `0b549a5f3` (CLI SHA-256
`fea8abb3df37c2472e2e497967da659470ff846911f36db86e3d4c8e34aec681`).
The change reduced every arm from 960 to 800 backing flushes and from
11,648 to 10,328 written 512-byte sectors. TideFS improved in three pairs
(87.4, 101.4, and 126.3 vs 87.0, 76.8, and 84.2 ops/s) and regressed in
one (34.1 vs 58.7 ops/s; p95 65.03 vs 26.96 ms). The two OpenZFS zvol
arms reached 362.9 and 370.9 ops/s, p95 5.89 and 5.10 ms, with 162 backing
flushes each. All ten arms recovered all 32 pages and the independent guard.
The flush and write-amplification savings are repeatable in this workload;
the timing gain is not uniform, and the OpenZFS performance gate is still
open. Run log SHA-256
`8c48d692a9fcc6715497d0a577aa15da043dc94f96078aa0a84a675bb58971e4`.

An independent default install of `tidefs/tidefs@bb48cb6e` passed the
first-publication and predecessor cuts and refused matching receipt damage
in the acknowledged case. Both FUSE/ublk mirror sync orders recovered at
the intended selector boundary; damage to a required peer prepare refused
without changing either member. These five scenarios used 27 VM boots.

A separate six-arm run alternated named ublk and OpenZFS on one host. Each
arm issued 160 direct 4 KiB overwrites with `fdatasync` after each write
on a 64 MiB volume backed by a fresh 1 GiB loop member. Every arm exported
normally and verified the entire volume after reopen, including the guard
and unwritten ranges. Median write rate was **40.72 vs 448.91 ops/s**;
median run p95 was **38.47 vs 4.36 ms**. Even the fastest TideFS arm
(113.27 ops/s) was below a third of the slowest OpenZFS arm (368.40 ops/s).
Each timed TideFS arm issued 800 backing flushes vs 162 for OpenZFS;
clean export added two vs six. The runs exceeded the allowed noise band,
so they do not establish a stable ratio or pass the performance limit.
The comparison log SHA-256 is
`abe5e6e1d6de5042763f1b9da928f664eb3dd9289e52db974176b846c49f3000`.

**Landed at `81116e91d`: bounded singleton dependency and checkpoint prepare.**
The direct singleton verifies the exact immutable dependency and root receipt
prefix in the active raw epoch before selection. Data admission, both
selectors, the final owner sync and ineligible-carrier fallback are unchanged.
The exact release CLI (`2b7539667e5e707c6c576c8dfb770da699e92893da48e7ef9dab86226a957b36`)
passed 18 closed proof checks, 15 targeted Store tests, 55 fault-enabled Runtime
tests, 11 VM crash scenarios, and three real named ublk checks. The default
Nix package (CLI `8949d919ed38fe304e48ba56c1d96920763ed5f29ea50df844ca7f01aea016bc`)
passed ext4 clean shutdown and exact reopen, wrong-member refusal without
media changes, ordinary FUSE receipt cuts and corruption refusal, explicit
ublk corrupt-read `EIO`, and a named ublk cut after shared prepare but before
selection. After the cut, a new owner recovered the prior acknowledged bytes,
accepted a distinct rewrite, and recovered it exactly again. These are VM and
process tests, not physical power-loss evidence.

The later default package at `tidefs/tidefs@50591b0` also passed on nested KVM
with Linux `7.0.0-44-generic`. It acknowledged a file and named volume,
then lost the whole VM after the next shared dependencies were durable but
before checkpoint selection or a second acknowledgement. A fresh owner
recovered both predecessor images and synced a distinct successor. The final
boot recovered that successor exactly, and both recovery boots exported
cleanly. This checks the ordinary path, not replayable archive recovery or
physical power loss. Installed CLI SHA-256
`a1898433037585d041f87f18a97f6c62825378434cb66dceff654d4e99037ce1`;
run log SHA-256
`dad30016699db6bf5b2d334f1697a4f3fba55c8b390546ebe9672439cd0dc12a`.

With the same Linux `7.0.0-44-generic` guest, 1 GiB loop member, 64 MiB volume
and queue-depth-one 4 KiB direct overwrite plus `fsync`, four interleaved pairs
against exact pre-change `e4159a164` used **640 vs 800** backing flushes and
**9,016 vs 10,328** written 512-byte sectors per 160 overwrites. TideFS reached
113.0, 128.4, 92.6 and 87.4 ops/s, versus 89.9, 72.1, 87.3 and 95.7; p95 was
12.944, 10.850, 15.440 and 17.955 ms, versus 15.118, 19.949, 17.451 and 16.856.
The two OpenZFS `sync=standard` arms reached 303.9 and 342.2 ops/s (p95 5.885
and 5.364 ms; 162 flushes each). All ten arms verified all 32 pages and an
independent guard after reopen. Log SHA-256:
`1017c19aa0bd9a625c27735949345b7688a6f4c5ddf111088f4088d7605e4d76`.
Timing varies by arm; the flush reduction is repeatable and OpenZFS parity
remains unmet. This change does not implement replayable intent.

The ordinary named block owner fence landed in `0817174f1`. The Pool Runtime
now checks its existing reopen fence before accepting a buffered volume edit,
zero/discard, or even a clean flush. Both mounted and standalone block error
translation preserve an uncertain publication as `EIO`, not an invalid range.
The [owner-fence model](../proofs/local-root/VolumeOwnerFence.v) proves three
closed properties about admission, not which root reaches disk. The affected
source passed 56 fault-enabled Runtime tests and 16 named backend tests.

The [installed gate](../validation/power-cut/README.md#named-ublk-refuse-io-on-a-fenced-pool-owner)
failed the final member sync of a live resize on a sibling volume while the
standalone export was clean. The old `81116e91d` build returned success on
both `fsync` and the next direct 4 KiB write; the exact installed `0817174f1`
build (CLI SHA-256
`ec752127c79d775097321cd0009519d403b31319b77fdaabf66d5599c08404c3`)
returned `EIO` for both. After the guest cut, an ordinary mount and export
recovered and released the Pool. A new named attachment recovered both
acknowledged pages, synced a replacement, and cleanly detached. A third
boot verified the replacement and independent guard. On Linux 7.0.0-44 the
same package passed the ordinary FUSE cut and byte-exact reopen, and the
named ext4 check: a wrong member was refused unchanged, `e2fsck` was clean,
and both fsynced files reopened exactly. There is no on-disk change or claim
about the failed resize's final outcome or physical power loss.

**Avoid repeated payload reads in a fragmented named volume.** `c543c15d9`
groups overlapping spans within each leaf by exact object key and digest.
It checks every span's payload length, keeps at most one authenticated
payload at a time, and drops it before the next request. No format,
write acknowledgement, or publication change. The
[`VolumeRanges` model](../proofs/local-root/VolumeRanges.v) checks that
reordering disjoint spans preserves the mapping and that each referenced
identity is needed once. All 55 Pool Runtime unit tests passed.

On Linux `7.0.0-44-generic` in KVM, the
[direct ublk check](../validation/power-cut/README.md#named-ublk-read-a-fragmented-range)
counted eight reads of the same 64 KiB backing payload on installed
`3bace35c5` and one on the exact default Nix install from `7a034cb7a`
(CLI SHA-256 `a68f4d07582a3771cfec26954aa63a6833118291d4dbfa1fa2630ed043154d7f`).
Both packages recovered the synced range, the discarded block as zeroes,
and the independent guard after a fresh boot, then exported cleanly. The
same landed binary passed the named-volume resize/snapshot guest-cut and
mixed busy export/reopen checks on rerun with a longer host timeout; the
original runs did not reach their final assertions. First log SHA-256
`d9d5387b3cc12da28283cf737a14f8d376d49364458ee642a52b91097d34d5df`;
rerun log SHA-256
`7c99044e11f82d02924c6f60d62949a5dbef1e34d2a1a3aa598bd58d434c4310`.
This counts one payload, not every backing I/O, and does not establish a
throughput gain or OpenZFS-class performance.

**Landed at `62d019311`: standalone ublk refuses without activating
Pool labels when receipt recovery cannot authenticate either selector.**
After an acknowledged direct write and abrupt whole-VM loss, the Linux
`7.0.0-44-generic` standalone carrier recovered the exact live pages and
snapshot on the intact image and on separate copies with either receipt
selector erased. Erasing both made two attaches refuse without publishing
a disk or changing any member byte. The preceding `898d35e30` control
also refused twice, but rewrote 33 bytes in the leading label. The
standalone startup now shares the existing deferred label activation
with the mounted path. Takeover failures still retain disk custody.

The tested release code (`28a7c4eda`, unchanged by the docs-only rebase)
passed 132 Pool-import tests, the Coq label-activation check, the two
startup owner-kill cuts, both PID-reuse checks, and 4,096 live synced
ublk overwrites plus a new allocation and exact cold rollback. The
witness test does not erase raw inventory selectors, qualify physical
power loss, or change the write barriers. Output manifest SHA-256:
`5854b6e7d5a9a508daef367982ef97c1d6f43784d1d71c88f7f359e8337f8df4`.

**Taken — session 926a, per-dataset intent for ordinary named ublk.** The
standalone singleton experiment measures the durable-write path; its one
shared window is not the product layout. Bind a log and replay frontier to
each dataset’s stable ID under the existing Pool owner. A shared physical
arena is allowed, but writes or a fold for one dataset must not consume or
invalidate a sibling’s acknowledged prefix. Reserve bounded fold and replay
space. Prove isolation across close, rename, snapshot, reclamation and cold
recovery. Reuse the canonical receipt checks where they agree; do not add a
second owner. Keep native intent, standalone reboot custody and cluster
admission in their own lanes.

On Linux `7.0.0-44-generic`, the `868f6dda8` mounted owner recovered
an acknowledged named ublk overwrite after a VM kill with both fixed
receipt selectors intact or with either copy separately erased. The live
page, guard, holes, and snapshot rollback matched exactly. With both
copies erased, two read-only and two writable attempts each refused
because no selector authenticated. In a separate arm, a torn second
selector sync made the original descriptor return `EIO` on sync, retry,
and a later write. The first selector had persisted: after the VM kill,
a new owner recovered the overwrite and exact snapshot. A failed sync
does not promise that the write was rolled back. This checks the fixed
receipt selectors, not the separate raw span selectors or physical power
loss. Output manifest SHA-256:
`610c0d87ff3136808de847e899dad88236b3e7a10198f079559307e1b8b5b420`.

`6db4b2747` defers mounted Pool label activation until the existing
read-only access probe admits a writer. While probing, the owner holds
the exact import claim and opened members. If the probe fails, it releases
the claim without writing labels. The previous build released the claim
but changed 33 leading-label bytes during activation and unwind. On the
exact landed Linux release build, two writable and two read-only refusals
left the entire member unchanged and reported the original selector error
each time, not a stale claim. The intact, either-copy-loss, and failed
second-sync controls again passed exact named ublk and snapshot recovery.
All 131 Pool-import unit tests passed.
[`MountLabelActivation.v`](../proofs/mount-admission/MountLabelActivation.v)
checks the pending-owner transition and its non-writing unwind; correctness
of the probe, admitted handles and block barriers is tested separately.
No on-media layout, standalone carrier custody or durable-write barrier
changed. Output manifest SHA-256:
`5f76dda292a70132f299827143030de1113fbff2a304f7d33bac0ed8c777db89`.

**Mounted receipt-reservation rollover refusal.** `e56a0ae3f` fences
mounted mutations when a receipt reservation fails to extend. The old
binary returned `EIO` on the triggering flush but still accepted writes
through both original named ublk descriptors. With the fix, after the fault
was removed, those descriptors refused later writes and flushes. The held
FUSE file refused `fdatasync`, and the held directory refused `fsync` and
`mkdir`. Both receipt selectors still identified the prior generation. After
separate whole-guest kills, fresh boots recovered the prior volume and file
bytes in the fault arm and the newly acknowledged bytes in the healthy arm.
Both recovered the snapshot, its unrelated guard and its holes exactly.

The Linux `7.0.0-44-generic` singleton fixture used release CLI source
`bf41784ac` (SHA-256 `35890341a8bf947b63c8f46b758953d3bf8c0121f0d2bca379c85e700b6a4fbd`).
The landed `31e29d082` retains identical local carrier inputs; subsequent
cluster-only modules were not part of this build. The focused Store test,
75 Runtime tests, and [`VolumeOwnerFence`](../proofs/local-root/VolumeOwnerFence.v)
checked the Pool admission path. Output manifest SHA-256:
`f7ce06165d3ae6aa1fdb2768a8dff2ac172ea87013c8c62a14124e416b40e55d`.
This changes no format or healthy-path barriers. It is not physical
power-loss, OpenZFS parity, or live-pack acceptance evidence.

The mounted Pool now refuses buffered edits when its lower receipt-generation
gate closes (`8c34f5f50`, regression and checked model `a2d8feccd`). Before
this fix, an injected receipt-ceiling read error during a clean ublk FLUSH
returned `EIO` but both named ublk handles still accepted buffered writes.
With the fix, after removing the read fault, both original attachments refused
writes and flushes; the held FUSE file and directory refused sync and a new
directory was refused. The healthy control acknowledged and recovered its
new bytes. After separate whole-VM `SIGKILL` cuts, fresh mounts recovered
the expected volume and file bytes, and a fresh snapshot clone recovered
its original bytes, guard and holes. The fault case retained both selectors
at generation 7 and birth 88. This is a raw singleton Linux guest test,
not physical power loss or a change to the format or publication barriers.

The five-boot carrier retest used installed release source `6a314ad4e` on
Linux `7.0.0-44-generic`; output manifest SHA-256:
`d68129a0046ae1e3acc3e05cbc91c8359b91f98b6b2622dd7bbb3e3931980d77`.
The Pool Runtime suite passed 74 tests and the focused raw Store suite
passed four. The focused runtime regression and `VolumeOwnerFence.v` were
rechecked after reconciliation as `53f25a5a4`; the landed Pool/Runtime
sources and proof are unchanged from that recheck. The landed revisions
also retain subsequent member-read and FUSE changes not in the carrier
binary. This check is not OpenZFS parity or a pack acceptance result.

The installed `6db4b2747` release also passed a mixed-carrier selector
error test on Linux `7.0.0-44-generic`. With two named ublk volumes and a
FUSE file open under one Pool owner, the first selector persisted and the
second was deliberately torn before returning `EIO` from its sync. The
first volume refused a sync retry and a new write. The sibling volume and
FUSE file had buffered writes, but their syncs returned `EIO`; so did the
sibling's new write, a clean FUSE directory sync, and `mkdir` through the
original directory handle. Guard reads still returned exact bytes. After
a VM kill, a fresh guest recovered the selected first-volume overwrite,
the prior sibling and FUSE bytes, and the exact first-volume snapshot. A
healthy twin acknowledged and recovered all three overwrites. This checks
the existing Pool-wide fence, not physical power loss or a performance
change. Output manifest SHA-256:
`b05524ca1a556a378daf78aa68bf97cb06745c523cc3586e5c4a908d6a0082b7`.

The ordinary mounted Linux ublk trace at `3c5d08e11` recorded 36 backing
flushes in 12 direct 4 KiB write-and-sync operations: one shared prepare
and two ordered selector writes per operation. An independent 160-operation
trace and on-disk read counted ten framed records per steady-state write:
one data record, three volume map/descriptor records, the Pool root, and
five placement receipts. The prepare requested 10,932 bytes per steady
write; the two selectors requested 80 bytes each. All operations reopened
exactly. Write amplification and ordered waits are separate costs. Trace
output manifests (SHA-256):
`af88639bd4377cd328ad01b8bd7b341ad5724627826ff95bb7a216c3e314c361`,
`8b5ef5cce28aa207a4517b5e6a565f4e16d17b3f17fc528dbc50be29fa5a5cc8`.

In three alternating timing runs on the same Linux ublk and OpenZFS
carriers, the two selector syncs alone took 4.73–4.94 ms median and
7.82–9.11 ms p95. The reference's complete write and sync took 2.83–3.25 ms
median and 6.02–6.72 ms p95. Even subtracting the entire positioned prepare
write and its sync from each TideFS operation (a calculation, not a measured
alternative) leaves 10.17–11.01 ms p95. All arms reopened exactly. Timing
trace manifest SHA-256:
`58ef3843ee189d9a9ab268907ddc7364de4f065d06379d0352e90ba29d6addec`.

Subtracting only the second selector from every trace sample still leaves
11.09–11.59 ms p95. Subtracting both selectors but retaining the prepare
leaves 7.81–8.64 ms p95 and an estimated 197–205 writes/s, below the same
rounds' OpenZFS 241–306 writes/s. Subtracting the entire prepare and second
selector still misses throughput (estimated 220–234 writes/s) and p95 in
two of three rounds. These are bounds from the measured traces with the
other work held fixed, not measurements of a new implementation. Do not
repeat a prepare-only or single-selector-only experiment as the parity fix.

Do not port the tentative two-witness variant as the parity fix. A checked
local model allows a cut to choose the exact old state only while its other
witness is untouched. It still needs a second ordered update before replying:
with only one new witness, loss after success looks like a cut before that
witness was made durable. An unchanged old record cannot distinguish those
histories. This does not rule out a qualified atomic operation or separately
durable freshness evidence. No recovery rule or carrier changed.

The existing standalone canonical replayable carrier is not a substitute
for the ordinary named ublk path. On Linux `7.0.0-44-generic`, the
`848af0d0e` CLI completed a new direct 4 KiB ublk overwrite. A VM kill
before the next checkpoint recovered the write exactly on an intact image
and on a separate copy with one intent mirror erased. In a third cold
boot, deliberately erasing both mirrors of that final intent left no
prefix gap with a later valid record. The attach succeeded and read the
previous bytes; a separate guard and a hole were unchanged in all boots.
The base root stayed valid and gave no independent evidence of that later
acknowledgment. This is post-acknowledgment media damage on a test copy,
not lost data on the unmodified VM cut. Do not use this recovery rule
for the ordinary named path, which refuses when neither fixed selecting
record authenticates. Output manifest SHA-256:
`a25fbdbb8a6412536e2f2cd90f2423064c8fab3e0d673e0d71c9a9ccf4d27011`.

The matched check after the shared receipt-ceiling change (`2fa4e2480`)
completed two uninstrumented, alternating 96-write rounds with the earlier
TideFS runtime (`848af0d0e`) and OpenZFS. Every arm reopened exactly. Both
TideFS builds still issued 288 backing flushes and wrote 4,288 sectors per
round, versus 96 flushes and 1,544 sectors on the zvol. TideFS remained
below OpenZFS in both rounds. Storage pressure varied during the run, so
the timings do not establish the size of the gap or a gain from the ceiling
change alone. A prior attempt did not finish its fresh-owner read because
the ublk node existed before open was ready; the repeat used a bounded retry
and checked geometry and every page after open.

In a separate instrumented round on `2fa4e2480`, all 96 operations crossed
one prepare barrier and two selector barriers. The median wall time in the
three `fdatasync` calls summed to 18.31 ms per overwrite, versus 0.17 ms in
all member reads during the client's sync. Time outside the traced owner
write and flush helpers was 1.25 ms median. These wall times include guest
scheduling and instrumentation: they do not measure CPU time. In this
run, eliminating the remaining positional reads alone was not a route to
parity. Matched and trace output manifest SHA-256:
`4b4c98c457f26d6d8b592b67ecd84a3739ef43f4504330cb3c3dd04520c84238`.

On December 8, 2026 the unshipped integrated candidate `4453e0a8c`
fixed a false `ENOSPC` during an ext4 journal sync at a raw span
boundary. Both timed `generic/263` and `generic/647` passed in both
TideFS and OpenZFS rounds. Timing flipped by run order: TideFS took
153.87/61.94 seconds, OpenZFS 238.85/20.60 seconds. Two separate Linux
ublk VM power cuts, one per torn span selector, recovered the exact
acknowledged bytes and verified snapshot rollback in fresh guests.

The matched 160-operation 4 KiB QD1 durable-write test still failed
parity: TideFS reached 83.16/176.43 writes/s at 31.29/10.23 ms p95;
OpenZFS reached 291.11/336.99 writes/s at 6.73/5.05 ms p95. All arms
reopened with exact bytes. TideFS issued 330 backing flushes per arm
versus 160 for OpenZFS. A separate trace of the two xfstests attributed
2,382 of 6,512 member flushes to the ordered intent copies and 4,124 to
checkpoint work. Batching may reduce checkpoint work for ext4; it does
not remove the two waits from a single durable overwrite. Do not combine
those two in-place copy updates behind one flush: a cut can tear both and
be indistinguishable from losing both copies after an acknowledgement.

The local batch experiment `5b1278f50` kept the two ordered writes and
published up to 16 distinct pages behind the same two barriers. On Linux
named ublk, a cut during the backup wave discarded the entire incomplete
batch; a cut during the primary wave recovered all pages. A fresh guest
recovered an acknowledged batch, refused a batch with both copies of one
row damaged, and verified snapshot rollback in the successful cases.
The batch passed `generic/263` and `generic/647` in both timed ext4 rounds,
but took 46.43/46.52 seconds versus OpenZFS's 25.11/22.67 seconds (6,044/6,053
backing flushes versus 2,434/2,432). Timed parity remains open. The matched
4 KiB direct loop reported zero atomic-write capacity and rejected 4, 8,
and 16 KiB atomic synchronous writes with `EOPNOTSUPP`. Do not substitute
FUA advertisement or a single unordered flush for ordered receipt custody.

A separate local recovery fix `74ce27932` checks the other receipt after a
localized member read `EIO`. The Linux ublk VM retest from an acknowledged
cut recovered exact bytes and snapshot rollback with a transient read
failure on either copy and the failed image erased. Permanent read errors
on both copies, or a repair that could not be read back, refused writable
import. This is recovery evidence, not a change to the acknowledgement
path or a parity result. Neither local candidate is on master.

On matched Linux nested NVMe, a diagnostic build replaced each receipt's
write-plus-`fdatasync` with an ordered direct asynchronous sync write and
kept exact readback. With two 160-write rounds through named ublk, this
reduced standalone backing flushes from 332 to 22 per round. It reached
149/170 writes/s at 11.14/9.27 ms p95, versus unmodified TideFS's 89/130 at
19.86/12.90 ms and OpenZFS's 211/213 at 8.10/8.41 ms. A separate matched
write-through virtio control showed zero standalone flushes for both,
but unmodified TideFS still reached 251/302 at 7.72/5.84 ms versus OpenZFS's
431/467 at 3.72/3.02 ms. Every arm reopened with exact bytes. Lowering
the flush count alone did not close the gap. These are VM diagnostics,
not installed backend changes or physical power-loss qualification.

**Taken — session 926a, named ublk dataset `sync=disabled`.** Durable sync
remains the default. An explicit dataset setting may acknowledge FLUSH and
FUA without persisting the new writes; those writes may be lost in a crash.
Keep background checkpointing, clean shutdown and runtime write fencing in
force. Drain previously acknowledged durable intent before switching policy.
Do not treat this opt-out as durable-write parity. Other carriers must fail
closed on unsupported policy rather than silently changing the contract.

The installed shared-prepare candidate `655345aca` against its exact parent
`8ea37b019` removed one backing flush per durable overwrite without changing
acknowledgement. Four interleaved 160-operation arms per TideFS build on the
same 1 GiB loop backing and a fresh 64 MiB volume measured 107.1–122.1/s
(p95 11.19–14.72 ms) versus 87.4–99.7/s (p95 13.72–17.84 ms). Each arm
went from 960 to 800 flushes and from 11,648 to 10,328 written 512-byte sectors.
The two OpenZFS arms reached 411.2 and 551.4/s (162 flushes each); all ten
arms reopened with all 32 pages and an independent guard exact. The same
candidate passed installed named ublk ext4 shutdown/reopen and QEMU cuts
through the confirmed shared prepare, including first publication and
matched receipt damage before selection and after acknowledgement. These
are candidate results, not exact landed evidence. OpenZFS-class performance
remains open.

The exact release build at `53b98d20` (CLI SHA-256
`426c4e8954095fe8143a5d153a5c2bf42bf5608d32c6181f61411dd511c74904`)
passed both Linux 7.0.0-44 VM crash suites and all 55 fault-enabled Runtime
tests. Three named ublk tests passed: idle close in 352 ms, recovery of two
same-size Pools without crossing devices, and `ENOSPC` on write 504 of an
8 MiB Pool. The last flushed data and the independent guard survived killing
the owner. These are VM and process cuts, not physical power loss.

On an identical parent/candidate pair (`f7c8ca21` and `c6a860ab`), alternating
160 direct durable 4 KiB overwrites per arm reduced the backing flushes from
1,600 to 1,280 and 512-byte sectors written from 13,384 to 11,960. The
candidate reached 66.4–73.0 ops/s and 20.27–22.51 ms p95, versus 55.4–61.8
ops/s and 25.40–28.62 ms p95 on its parent. All arms reopened exactly.

On the exact landed build, the same workload in TideFS/OpenZFS/OpenZFS/TideFS
order reached 97.3–97.8 ops/s at 14.44–14.75 ms p95 versus 488.5–495.2 ops/s at
3.86–4.09 ms p95 for the OpenZFS zvol (`sync=standard`, 4 KiB blocks, no
compression). TideFS completed eight backing flushes per overwrite; OpenZFS
completed 162 flushes per 160 overwrites. Both used the same Linux guest and
loop device and verified all overwritten pages and a guard after reopen.
The throughput target is still unmet.

`c5e9e2d56` reuses the completed immutable batch barrier only for the same
quiet direct member at the exact frontier. Its exact CLI (SHA-256
`f9074d68809ff9c2366adf25c502a2de4d44e4c8c829336505e207bcda08081d`)
passed both VM crash suites, the 55 Runtime tests, and all three named
ublk checks above. A focused test showed that an exact retry or a pending
snapshot pin still takes the full barrier; both payloads and the pin
survived reopen. In the same paired 160-overwrite runs TideFS used seven
flushes per operation and reached 92.3–100.8 ops/s (p95 12.60–14.30 ms).
OpenZFS reached 452.5–524.8 ops/s (p95 3.70–3.89 ms); all arms reopened with
exact data. This removes one flush, not a demonstrated throughput gain.

`f2024c34` moves only the singleton canonical checkpoint pair's retirement
into the verified raw inventory. It leaves dataset-object retirement and
normal reclaim handoffs unchanged. The exact CLI (SHA-256
`90bbb145c09ec8274a17046edd293a9118010b788955031122a0494731d0fe8d`)
passed both VM crash suites, 55 fault-enabled Runtime tests, all three named
ublk checks, and exact checkpoint-inventory reopen. The full 8 MiB Pool
refused overwrite 534 and retained the last flush and guard after owner loss.
The paired candidate comparison against `c5e9e2d56` cut backing flushes from
1,120 to 800 and sectors from 11,960 to 9,088 per 160 overwrites. It reached
148.2–150.4 ops/s (p95 8.76–9.46 ms) versus 93.1–103.1 ops/s (p95 12.10–14.94 ms).
The exact landed OpenZFS comparison confirmed five backing flushes per TideFS
operation and exact reopen in all arms, but timing varied sharply: TideFS
16.6–38.8 ops/s versus OpenZFS 217.0–233.6 ops/s. Repeat on a quiet carrier;
this is not evidence of parity or a stable landed throughput estimate.

At `5b19f6a8`, two paired runs on Linux 7.0.0-44 measured 160 direct 4 KiB
overwrites each, one `fsync` after every write. Both used fresh 64 MiB block
devices, backed by equivalent 1 GiB files on the same host and loop device.
Named ublk managed 13.8–14.1 durable ops/s (p95 91.5–100.2 ms); the OpenZFS
zvol (`sync=standard`, 4 KiB blocks, no compression) managed 596.7–599.7
ops/s (p95 1.86–2.08 ms). TideFS completed about 40 backing-device flushes
per measured operation, versus about one for OpenZFS. Both reopened with
all 32 overwritten pages and a separate guard exact. This is a fixed, short
workload, not a sustained-reuse test or a power cut.

`3ac4cff7` prepares all changed single-copy raw volume chunks and map nodes
in one verified Pool batch without weakening the canonical-root barrier.
For the same workload, the exact landed release binary (SHA-256
`bf18cd197dbdcd9c473f406b073916b162218d86c42d09e713880345df391cb3`)
managed 28.4–30.8 durable ops/s (p95 41.1–43.7 ms); paired OpenZFS runs
managed 570.2–612.5 ops/s (p95 2.26–3.36 ms). TideFS completed 1,800 backing
flushes per 160 operations, down from 6,440. All four runs reopened with the
32 overwritten pages and independent guard exact. The two isolated named
ublk recovery tests passed: the 60th overwrite returned `ENOSPC` at write,
and the 59th flushed write and guard survived owner `SIGKILL`; two same-size
pools recovered on the correct disks. The 44 fault-enabled Pool Runtime
tests passed, including map sharing, snapshot retention, and refusal after
an unresolved root publication. This does not meet the performance gate:
TideFS still wrote about 174 MB to the backing member per benchmark run.
A small overwrite still rewrites its 1 MiB allocation; removing redundant
barriers alone will not close this gap. Keep per-range data preparation at
the volume map and exact placement and retirement at the Pool.

`c6230ce4` gives all named volumes one current range-leaf format. It
stages only changed 4 KiB blocks, preserves exact references for clean
neighbors and retained roots, and does not migrate superseded development
volumes. On the exact landed Linux `7.0.0-44` CLI (SHA-256
`1ca1018f3a12659e31b4acf4c803e098baed7c346af7cbca29281cd73773d3d0`),
49 fault-enabled Pool Runtime tests and both named ublk recovery tests passed.
On an 8 MiB member, write 495 returned `ENOSPC` during the write; write 494
and the guard survived owner `SIGKILL`. The second test verified disk identity
and exact data across owner loss with two same-capacity named Pools.

Two matched 160-op runs reached 81.8 and 82.7 durable op/s (14.52 and
15.12 ms p95), versus OpenZFS 566.9 and 602.9 (3.33 and 2.14 ms p95).
Every run reread all 32 pages and the independent guard after clean reopen.
TideFS now wrote 14,704 backing sectors (7.53 MB) instead of 340,640
(174.4 MB) in the prior batching test, but still caused 1,760 member
flush completions per run versus OpenZFS's 162. The performance gate remains
open. Trace the remaining barriers before attempting to fold a semantic
volume root into the shared publisher; do not extend canonical reserve to
user payload or weaken the recovery frontier. These are owner-loss and
short-run results, not a physical power-cut or steady-reuse qualification.

`c9a9ead3` puts the semantic volume root in the existing immutable graph
prepare batch without using canonical reserve for its dependencies. The exact
Linux release CLI (SHA-256
`0406f54d109e99b62acf7d11f144986a5b0bcb882098dabfa10bc0310e316a74`)
passed 50 fault-enabled Runtime tests and both named cases in the Cargo ublk
recovery target. The pressure case now asserts refusal at the write; write
495 returned `ENOSPC` and write 494 plus the guard survived owner loss.
The separately scoped numeric detach test requires an empty kernel control
namespace at entry; this QA boot had preallocated character slots and did
not qualify that test. No physical power-cut or sustained reuse was tested.

Two matched 160-op runs reached 88.5 and 90.2 durable op/s (15.70 and
15.41 ms p95), versus OpenZFS 571.4 and 626.5 (2.61 and 2.20 ms p95). Every
run reopened all 32 pages and a guard exactly. TideFS wrote 13,384 backing
sectors and issued 1,600 member flushes per run, versus 3,432 sectors and 162
flushes for OpenZFS. One flush per operation was removed; parity remains open.
The next target is the shared raw canonical commit boundary, not another
volume log or an acknowledgment before the canonical root is recoverable.

`05af47d6` stops the ordinary ublk device before waiting for idle fetch
slots to retire. The named release CLI measured 0.35 seconds to close on a
Linux loop member with a 5-second drain deadline, versus 5.14 seconds before
the fix. A fresh attach recovered both an explicitly flushed block and a block
left dirty for the final owner flush. A separate nested guest imported a
crash image, read the recovered volume through the mounted owner, exported
cleanly, and reopened the snapshot with exact data. This fixes graceful owner
shutdown; numeric `block detach` must still not be treated as a clean export.

On the installed `fbb129d4` default CLI, a named 64 MiB Linux ublk
volume first synced and returned the exact 1,052,672-byte test range. With a
separate Linux block opener retained on disk sequence 61, numeric
`block detach` did not return within 10 seconds, and the original disk stopped
serving I/O. The owner logged `STOP_DEV`; the check did not qualify recovery
or a clean export after that attempt. The command reaches synchronous kernel
`DEL_DEV`, which can stop a disk before waiting for its numeric slot to be
released.

On the exact default package from `tidefs/tidefs@598287a8`, Linux
`7.0.0-44-generic` refused numeric detach with exit 1 and left the open
64 MiB disk intact. It accepted another synced write; after the owner closed
and the Pool exported, a new disk incarnation returned all 1,052,672 expected
bytes and exported again. The [installed replay](../validation/named-ublk-busy-detach/README.md)
checks the observed state. A separate live-kernel test refused tagged but
not yet started local and delegated slots, and removed and reused a dead,
untagged slot. Rocq checked the [slot eligibility model](../proofs/host-device/UblkNumericDetach.v),
not kernel behavior or a race with independently issued privileged commands.

On the default install from `tidefs/tidefs@81d8159e`, a 64 MiB named ublk
volume was synced and closed before `snapshot create --devices`. On a fresh
attach, the operator synced new data, held a Linux block descriptor open,
and tried live `snapshot rollback` and `snapshot create`. Both commands
refused without falling back to direct device access. The same disk
incarnation kept serving the exact current data and accepted another synced
write. After clean close, `snapshot rollback --devices` restored the
snapshot. Two fresh attaches and clean exports verified all 1,052,672 test
bytes, including an unchanged guard and a zero-filled gap. This was a
clean-close rollback, not an interrupted restore or a clone test.

An ordinary named ublk volume at `37750462` (Linux 7.0.0-44, 64 MiB volume on a disposable 768 MiB loop member) accepted ext4 format, mount, file and directory fsync, clean detach/export, fresh attach, read-only `e2fsck`, and exact readback. Eight fsynced overwrites of one 4 KiB file block, with a second file as a guard, grew Pool-reported used bytes from 10,497,014 after the first write to 32,540,560 after the eighth, and objects from 99 to 302. These are logical Pool accounting, not media writes. The fixed working set passed clean reopen but did not reach steady space use. Require both a bounded logical footprint and actual crash-safe allocation reuse under continuing load; do not treat a deletion receipt or an in-place full-device rewrite as proof of that gate.

| Origin | Carry-forward work |
| --- | --- |
| #2691 | Use actual ublk, equivalent durable 4 KiB writes and fresh paired throughput/p95 evidence; verify the working set does not exhaust space. Earlier paired 4 KiB durable writes measured 114 ops/s TideFS vs 1,770 OpenZFS. Reproduce at equal durability; measure p95 and verify bytes after reopening. |
| #2731 | The installed local numeric detach refusal and clean reopen are verified above. Numeric cleanup is not Pool export. Delegated stop and handoff remain separate. |
| #2770 | One per-imported-pool transaction/TXG authority orders frontend mutations and pool metadata, with one durable prefix and replay path. |
| #2771 | Bound work by admitted mutation and dependencies, not pool size or current dirty debt; prove real full/in-flight behavior. |
| #2772 | Exercise bounded memory, bytes and jobs under Linux FUSE and ublk pressure before increasing queue depth. |
| #2776 | Prove new allocations reuse retired physical space without detaching ublk and preserve snapshots and cold recovery. |
| #2780 | Measure load and durable staging for sparse 4 KiB writes on named ublk; avoid whole old-chunk amplification. |



### Cluster custody, operator services and recovery

**Taken — release integration agent:** qualify the first quorum-backed
canonical FUSE mutation and readback. Use the same logical filesystem
transaction and canonical member as the local carrier. Scope the first
history to one writable attachment, one supported durable mutation, and
refusal while a replacement lacks fence evidence. Do not change clustered
block or RDMA routes.
Verified seed reporting, offline enrollment, and fixed-roster voter start
and reopen are complete. Next implement committed filesystem rename and
publish the selected namespace root and exact apply stamp together. Ordinary
local access must remain refused. Do not expose a holder or mounted writer
until that path uses quorum authority and can reject a stale replacement.
`FilesystemCursor.v` checks the planned bounded recovery cursor: count,
selected logical root, and a digest over exact applied stamps. The voter
must derive the expected cursor from the committed journal, not accept a
member-supplied count as proof. Bind each append to the exact Raft index,
term, operation bytes, predecessor, and result. A successfully published
rename selects its namespace and cursor together; replay applies only the
remaining committed suffix. A collision-free history digest is a model
assumption, not a proof of BLAKE3 or of real power-cut behavior.

**Installed clustered filesystem prerequisites.** The package from
`b9788312d5f1c6ee0d1203ece2cc0488050198d7` passed the fixtures from `4c77a238ab2514900b0d21bc3d3600196564226f`.
The reclaimable raw follower staged six reused frames while its two prior
roots still verified. The first VM cut preceded the backup root write;
the second interrupted replay after that backup was durable. The next boot
changed only the exact primary root sector. Every reopened member/journal
pair verified the same eight edits, and the original FUSE descriptor and
replacement holder read the exact final bytes.

The separate mounted process test refused reads, writes, truncate,
directory sync and listings with only one reachable voter. After restart,
a retained directory kept its captured name order while a fresh listing
showed the rename. The framed observation stream recovered from disconnect
and idle expiry. Rocq 9.3.0 checked the cluster delegation models and their
assumption audit; the extracted holder test passed.

| Artifact | SHA-256 |
| --- | --- |
| Gate inputs | `bbc976986092c7bbe4b1ed34f1590200925fc0232bea41a6818d5ae4682938d9` |
| Raw reuse and double cut | `d1dcf28ea3b2fadd4bace2edb95cae0584556fd381468090c55b7ff7f99ea2bf` |
| Retained descriptors and minority refusal | `ea92d1d9be9267f506b61a7c3681163291261b0f1fe19fc2fce34d84c07c2233` |
| Rocq and extracted holder model | `a3309efd4890c892e9a4a90f62abd836dd6e22a94a798051e5af7b01367d0991` |

The clustered filesystem queue already provides quorum-confirmed barrier,
lookup, inode read and listing, and committed overwrite, resize and rename.
The virtiofs worker instead opens `AttachedNamespace` on a local member;
there is no clustered virtiofs attachment on this revision. A route through
the quorum queue must preserve the open guest descriptor and stop before
grant return, not expose a voter disk to the worker or materialize a local
copy. The existing queue does not provide clustered space observations,
create, link or unlink. The host-path results above do not establish matched
performance, supply those missing operations, or qualify physical fencing.

**Raw reclaimable filesystem voter VM cuts:** the installed
candidate `a7bced66db6e33fac6b477f2635e1295e504d6b7` staged six reused frames
below the previous allocator frontier before the first SIGKILL of the
follower VM. Both prior root pairs were unchanged and the retained
graph verified on a read-only block device. A second SIGKILL during cold
replay left the new root only in the backup slot. The next boot changed
only the missing 4 KiB primary root sector. The original FUSE descriptor
and a replacement holder read the same fsynced bytes and returned their
grants. All three member/journal pairs verified the same eight committed
records. The append-only full-window and lost rename reply regressions,
Rocq and the focused Rust checks passed on the same candidate.

This qualification cuts Linux VMs. It does not cover independently
powered member media or the FPGA path.

| Artifact | SHA-256 |
| --- | --- |
| Installed CLI staged in the boot image | `746890b30dbb2cdebe41f7c3a8f7489638662a71140ae622087b128c587b31ff` |
| Reclaimable double cut | `d14f3124b964ea4aa6673bd4b9da6750e3e781c6b14d9f0962e4228495023296` |
| Append-only full-window double cut | `b8eb977db51ee6e0d94a06823afdfcd854c27cedc16820a88ec7d2d4282b2dbf` |
| Raw rename after lost reply | `40ffbf4ea0f4ac1cac8855d0c5b56c802a5e83ab84eab80f6ad4e9c9d6a68b02` |

**Installed reclaimable clustered filesystem voter:** the append-only
control `c2645bdb822ee96c79e2728c15a52283dee2e123` acknowledged and synced
write eight with a large leader, but the 2.25 MiB follower could not apply
it or cold-reopen the committed journal. After stopping the large leader,
the other large voter could not form a majority and the held FUSE file
returned `EIO`.

The install from `dc5cfe33881b9aaaf7d8fb13fb5f4aab6b1461e3` used the existing
reclaimable format on the small member. It ran 96 overwrites with `fsync`
on a fixed-size file, including 70 edits while that voter was stopped.
The small member and its original journal caught up. Stopping the large
leader then left a majority that read the exact last synced bytes and
kept writing. All three voters reopened and a different holder verified
the final bytes and returned its grant. Reuse excludes both retained
root graphs and uses fresh allocation generations; it does not rewind
the sealed append window. Rocq, focused Rust tests, append-only ENOSPC
and raw append-only full-window recovery also passed.

This test does not convert an existing append-only member, cover a
follower whose live set cannot fit. An append-only follower can still
be stranded by capacity skew. The separate raw cut check above covers
reused slots in independent Linux VMs.

| Artifact | SHA-256 |
| --- | --- |
| Installed candidate CLI | `b61fce3b5a47932c3922bb57f6fecdd8917668c15bc7c6a7eabfb218592c3ff8` |
| Append-only follower failure | `3819e3cfe446ffb0446af243529e7fbc5aa46063e9fa149e7d28866e570824e1` |
| Loss of quorum after leader cut | `4e6cdcf855d08d3788cc29c18431d68af9ba29a8d63c8200a6746fdf35a9dac4` |
| Reclaim, catch-up and failover | `f967f15bc93e5adceb60e2c2b2e01510a34df6cb82f3e8eb4094098d3615f3ed` |
| Append-only ENOSPC and lost refusal reply | `591054f05b6b4f7d527bfd1357f66948eaab7d537d61e95700002544c4df7452` |
| Raw append-only full-window recovery | `9bea7cc8b992f0f810ad6c7cec9103627faff642ac0b5d1c6c1efec935443371` |
| Mounted rename | `e4dc48b4ab68eb45da629dd72e385878b4a8d8f179502402e7b696a51b305be9` |

**Installed clustered filesystem ENOSPC:** the leader quotes the verified
member's append budget before proposing an edit. A refusal is committed
for that exact operation, without advancing the filesystem cursor. A lost
reply still leaves the operation pending until the holder resolves it.

On Linux `7.0.0-44-generic`, the installed control `7f741c8c5a8f61f31045fc54cc4c0c841a333e0d`
returned `EIO` on the eighth overwrite of a 2.25 MiB member. The installed
candidate `c2645bdb822ee96c79e2728c15a52283dee2e123` returned `ENOSPC` on the eighth
write and subsequent extending truncate. After all replicas mirrored the
prior edit, the fixture verified the complete member images stayed
unchanged through both refusals. Reads, sync, cold readback and grant
return succeeded. With the refusal reply dropped, the holder stayed
pending until `fsync` resolved the original record without proposing a
second one. A lost successful write reply, raw full-window recovery,
ordinary rename, Rocq and focused Rust checks also passed. This does not
establish follower-only capacity admission or reclaim.

| Artifact | SHA-256 |
| --- | --- |
| Installed candidate CLI | `6838a0e8b5a7d9ce231c47e6a358897391c507a1eb6c393b0857fd32589aca18` |
| Installed low-space control | `87f9659a42beb99c6a3e5fd5a0c0edd3fcbed45a36658f04b756d9b8959cb020` |
| Mounted leader exhaustion | `e7ed23ed97ff19703ae3669fcae5b919828e63157a874ed14df8ca07be766923` |
| Lost refusal reply | `cd113b8e79f8e6dc31548c50a5aaee533239ec1fa2c8279cc666b0e44e0511ad` |
| Lost success reply | `5a96b6baf6e25cc33761a7f383f23fc1fef15cf6f91e0ba0b093604cfe83ddb0` |
| Raw full-window cut | `0cdbc48824f9f728742e447dd70d83401a4dc7dcd71048d34f932ddc1db7fef1` |
| Mounted rename | `6fcbf4c2b74b34f254b9115711637491f0678d1e8bb7bd46791420be85182919` |

A cold filesystem voter can finish the exact committed root pair with
no append credit. It rechecks the enrollment, replayed cursor, retained
roots and unchanged append limit before serving. It keeps exclusive
custody; a later mutation still needs ordinary takeover and space.

The installed control `139655182b74cba41923c6902e750e137fa25393` on Linux `7.0.0-44-generic`
reported `NoSpace` when starting the raw follower after the second cut.
The Nix install from `7f741c8c5a8f61f31045fc54cc4c0c841a333e0d` passed the same cut with
2.25 MiB raw members, for both extending truncate and overwrite. Each
replay had durably selected its backup before the second cut and the
sealed limit reached the arena end. A whole-member comparison confirmed
that only the missing 4 KiB root sector changed. The abandoned overwrite
frame survived. Exact mounted readback and committed handback passed,
along with ordinary rename replay, raw lost reply, file-backed acknowledged
cut and the 512 MiB bounded-read row. Rocq and focused root/voter tests
passed. This does not reclaim space or qualify physical power loss.

| Artifact | SHA-256 |
| --- | --- |
| Installed candidate CLI | `4e8d0e396c84bef3b51e988d62dca856d11c0b12c719ff25e986e7d83f36fd3c` |
| Installed low-space control | `a7907ed54db09e40517a63e067e5a36c458cf97f29203a2249a55c81914c0d8f` |
| Full-window truncate | `36a0efdbe1b3cf0916219bda068a1730bce01dcd7eaf933b01d4d9ad2de1af70` |
| Full-window overwrite | `afe27dd8961fd10ff03fae8d801d1cb1d59583de630169e4264a1cc01b2e708b` |
| Rename replay | `e09dc03cab13407b36994ccc883d1833ba619337162649c15eaeca49afd972c1` |
| Raw lost reply | `db5386ff3886dfcf8387b5242214b16d3de9b1cc6bd5ddd0bcb3ee7ce5b05d93` |
| File-backed acknowledged cut | `f133dc01d84ee659162ea43f619ff262ceca3f4a3fc0fae5af4985b683a0e1e1` |
| 512 MiB raw bounded read | `8f6b274a751f60a1942d7d1ae6b0ccfbc76bfe6419d3ce8f64400ccd16ae3f6a` |

Filesystem voter startup now keeps the same projection used to verify the
on-member cursor. The projection preserves the original operation receipts,
reservation table, and membership; only the remaining committed entries
are replayed after attaching the member. The journal's full integrity scan
and retention are unchanged. This is not a checkpoint or a bound on total
startup work.

The Nix install from `a36389b9cc670705de829d1bc4c6ab0b4c43af06` on Linux `7.0.0-44-generic`
passed raw rename and truncate cuts during cold replay, a lost reply on the
raw carrier, and acknowledged cuts on raw and file-backed members. All
cases verified exact FUSE contents after cold restarts and committed
handback. Rocq checked that resuming from the projected prefix produces
the same logical outcomes. The focused voter test kept a duplicate's
original receipt, rejected a conflicting duplicate, ignored the uncommitted
suffix, then applied the suffix exactly once after commitment.

| Artifact | SHA-256 |
| --- | --- |
| Installed CLI | `9bbbc9df036d0e7dee9002aa5dab0baa8da95dad7b92a4d5722397f1254a4773` |
| Rename cut during replay | `f1827d4c1f121562107f1ca1a285d3016d853cc15b063893aad5f7723f51650a` |
| Truncate cut during replay | `aaee0785364da3710d613c736ab33db88a6475f2a536eac39690d3fc4b07c52e` |
| Raw lost reply | `d0e1ef0e66589d8be36e587299e55eabfdd1fba504db02c4981f23551b66f38e` |
| File-backed acknowledged cut | `0124df114fb5cebdac9f45e67bea87d276859297163b63ff3c60d26e52e53847` |
| Raw acknowledged cut | `8833f234cc6307adee8f9dfa56de2fd874acbd37fa376329593bbd5d5742878f` |

An enrolled replacement mount now reports the old holder ID, incarnation,
grant serial, mode and recall flag at a fresh applied index. The query accepts
only the caller's exact recorded `Busy` write attempt and requires a leader
read barrier on the filesystem's authority. It does not queue, recall,
release, or grant. A missing diagnostic is reported as unknown, not as an
empty reservation table or evidence that the old holder is fenced.

The offline Nix install from `e25e165476406101f3143af47740330eb039b399` passed
[the abandoned-reply and exact-retry gates](../validation/clustered-filesystem/README.md#enrolled-voters)
on Linux `7.0.0-44-generic`. After a lost rename reply, unmount could not
return the grant; after all three voters restarted, the replacement
reported the prior writer at applied index 5. All members stayed unchanged
and only the attempted acquisition advanced the committed index. The old
package refused but did not name the holder. In the retry arm, directory
`fsync` resolved the result without a second edit, the minority refused
I/O, and committed handback let the replacement read the renamed file.
The Rocq projection checks and focused Rust authority, queued-writer RPC
and CLI checks passed. This is restart and refusal evidence, not proof
that an external fence can retire a dead holder.

| Artifact | SHA-256 |
| --- | --- |
| Installed CLI | `639699ead9df8f9338401853910dbe67c205b61157b7f468129923ae48f25930` |
| Abandoned-reply gate | `c2ce67e3007d5807fec76d0f28af5cdb25aff788140ed5a83a3dac2a8fb24690` |
| Exact-retry gate | `af09fa8b6e61887da3233bb49101ce938cd8516b9a1f1a002b9269939dec4c07` |
| Old-package control | `d5cc2d1427274048b52c4b92f970b406502a156670b7e47de5737631f7de075a` |

The offline Nix install from `c63a06332d62b08734ef4bdfcdeafc0db5af658b` passed
[the raw clustered filesystem second-crash gate](../validation/clustered-filesystem/README.md#separate-linux-vm-recovery)
with Linux `7.0.0-44-generic`. For both rename and an extending `ftruncate`,
a follower's durable journal contained the committed edit while its member
still selected the old catalog. The surviving pair acknowledged sync. The
follower then stopped again during cold replay, with the new catalog in
backup generation 11 and an old primary, before either service listened.
The final boot retained the exact backup descriptor and mirrored it. All
three original journal/member pairs verified one edit at index 3, and a
fresh FUSE attachment read the expected bytes after committed handback.
The existing raw lost-reply and file-member acknowledged-cut arms passed too.

The delegation proof suite rechecked committed-prefix persistence and exact
cursor replay, and the focused voter test still ignored an uncommitted
suffix. The VM test changed no production code and is not a physical power
cut or a permanently lost holder takeover.

| Artifact | SHA-256 |
| --- | --- |
| Installed CLI | `5960bad64acd8c71ff28c96254925642d5349eaa7d40151b98ba0edbc839c35d` |
| Replay cut: rename | `9bfe6dbeae982922ed63131e0b63a5622880b15ed02bb666576b16f443bfd5d4` |
| Replay cut: extending truncate | `9aea0abb57cf13513c0fde17b0520911bea219c86b09bfdc5fd610f9a60f695d` |
| Raw lost-reply cut | `d459506d19e3e48a140f332865cc06e083cff74a1dc8a4217ecfa0ec9d6259f1` |
| File-member acknowledged cut | `9d9e02d6a0e54048823f14ac26abfbd7e6288f9b57673b59513a85e04212d00a` |

A raw clustered filesystem voter now scans the append suffix under the
held device claim after verifying the journal binding and applied cursor,
before replay or service. The pending owner reuses that scan only while it
holds the same device open and unmodified. Ordinary Pool takeover remains
unchanged.

The installed control read 6,189,056 and 132,018,176 raw bytes on the first
mounted edit with 8 MiB and 128 MiB devices. Its 512 MiB run failed the
mounted rename while voters were still scanning. With the new package,
each 512 MiB voter read about 510 MiB before the edit and the leader's
kernel counted no further raw read sectors in the first mutation window.
The rename and fsync succeeded; all three voters cold-reopened exactly one
committed rename after the VM cut. At 128 MiB with an unreferenced 4 KiB
block after a zero gap, the entire prefix through that block was unchanged
and new frames landed above it. The lost-reply VM cut and regular-file
mounted regression also passed.

The work moved off the first mutation; startup still scales with unused
raw capacity. A durable, format-qualified bound and physical power-cut
validation remain open.

New filesystem voter enrollments seal a bounded append reservation before
writing any of its frames. On takeover the voter starts at the greatest
intact limit, not the selected allocator’s committed frontier. Each refill
syncs and reads back both limits; cold takeover can spend up to 32 unused
frames. Older unbounded enrollments refuse startup and require a verified
unbound seed for this workflow. Member allocation is bounded independently
of unused capacity; journal replay, append-arena reuse and physical power
loss remain separate gates.

The Nix install from `f98100ab978dd7697a97e56affbe0a395a5be7e2` on Linux `7.0.0-44-generic`
read 167,936 bytes per voter before the first mounted rename on both 8 MiB
and 512 MiB raw members. No additional sectors were read from the leader’s
member during the first rename and directory sync. The previous installed
`c63a06332d62b08734ef4bdfcdeafc0db5af658b` read 132,186,112 bytes per voter
on the 128 MiB control. The new package refused another voter’s intact seal
without changing the member. On the second replay cut it appended above an
abandoned frame near the previous limit, leaving that frame intact. Both
replay cuts (rename and extending truncate), the raw lost-reply cut and the
file-backed acknowledged cut verified one commit and fresh mounted readback
after handback. Rocq checked spent-prefix preservation and exact replay;
focused canonical frame and voter tests passed.

| Artifact | SHA-256 |
| --- | --- |
| Installed CLI | `de9fef1498bca96eda3fb4bc3ad6bacff7b81f702c16a27aadb395c97246db7f` |
| 8 MiB raw | `44aaf767e4d446a83494accda4d97dc50fe24b7fbc0ea37e38b84b3f1a424752` |
| 512 MiB raw | `6156ca12ad65b5f9eb264ad71ae59428c4caf9556ced20f17673c2346fb0aa50` |
| 128 MiB old control | `984f62232fa9aa6554544ab98993bb1663f512ce261f0bb667e8049536133e92` |
| Replay with abandoned frame and foreign-seal refusal | `f84902054e406871995a939548acf0d511b7aac5c89094538e9d82acffaed7f4` |
| Replay of extending truncate | `2be379dea5ae53e38c9c043dc7c4b7b74da5031185ddddfc914ac61a632d4d5e` |
| Raw lost reply | `3b0c87f98bebf5cfe80bb38202dd7fc10304e72f1b56e8ced02606a96c76b084` |
| File-backed acknowledged cut | `00ff6be628f7e812712e2705761e29cb1c6c75abca86170d9afd8a345905d86b` |

- Tested package source: `f8de2113c5597d29c059731f3fd97e2e66dd427e`.
- Installed CLI SHA-256: `ccb8ef53ff3dfd1297212fdd7e4e399aac6879c7ef745d8aaf0fcc4ddda2d2a3`.
- Control and replacement regression logs, SHA-256: `0e0f60d582319cebfcbc340fdac80271ae6dcc3700ccbbd6810a6b9ea0720822`.

`cluster filesystem-install-seed` now installs a verified regular-file
seed onto a dedicated blank Linux block device of the same capacity and
preserves the source member ID. It syncs and checks the payload before
publishing the two labels, then verifies the installed member. Enrollment
remains a separate command. Do not attach both copies; there is no device
formatting, force overwrite, or remote fencing in this command.

The previous package had no installer. The replacement copied all three
images byte-for-byte, refused busy/wrong-capacity/wrong-root/nonblank media
without changes, and refused to read a seed after SIGKILL during a payload
write. Retrying on the partial nonblank target also failed without changes.
Voters enrolled from the completed raw installations and cold-reopened
exactly one committed rename after each VM cut (acknowledged and lost reply).
Regular-file mounted regression passed. The installer cut is a process cut,
not physical power loss.

- Tested package source: `a1238684dd4791e1b53bc0b235c5eccc6b02def8`.
- Installed CLI SHA-256: `1d42dbff31386346ce566b303d6b4be98aad51a5ac9319fcb356559ef3f43533`.
- Logs (installer plus acknowledged cut, lost reply, file carrier), SHA-256: `763aee13294a225813a6143c49486dedaeeaa77b53dda55a04bac68ed5016223`.

Clustered filesystem seed, enrollment, and voter startup accept a
preprovisioned canonical append-only member on a dedicated Linux block
node. They hold a local exclusive kernel claim while checking capacity,
sector size, both labels, and the same journal binding and applied cursor
as for a file. They do not format a disk, change ordinary Pool import,
or fence another host or direct device access.

The installed control refused the verified member when exposed through a
4 KiB-sector loop device. The replacement admitted the same seed through
the block device, rejected a truncated view and a second block alias while
a claim was held (without creating a journal), and booted three voters on
separate raw virtio members in Linux VMs. Both an acknowledged cut and a
lost-reply cut cold-reopened the original raw devices, recovered exactly
one committed rename on every voter, and handed the grant back to a
replacement writer. The regular-file mounted regression also passed.

This is Linux block-path and VM recovery evidence, not independent
physical media, physical power loss, hard-loss fencing or FPGA evidence.
The append-only path still scans for abandoned nonzero bytes at takeover;
no large-device recovery bound was established by that admission test.

- Tested package source: `e0ab974a2df732272152a94f9ca2da6afce65d53`.
- Installed CLI SHA-256: `a0fba3d510f1597c0a8ed14bb387c852572eb28b06359ab7f3482a39a70a7307`.
- Logs (acknowledged raw cut, lost raw reply, file carrier), SHA-256: `18b202e334074e1ab3be8bad6db8a513456c5f8284ec4b5ce6d9c957cacac7eb`.

Clustered filesystem observations reuse a bounded TLS connection to the
same authenticated voter. The old EOF-delimited protocol is replaced by
`tidefs-filesystem-observe/2`; holder and voters must run the same package.
The server allows 32 increasing rounds, at most 125 ms idle between frames
and the same three-second total worker limit. The client keeps at most one
idle stream per voter and discards it on cancellation or protocol failure;
a broken reused stream can retry the read once with a new round within
the original deadline. Each request still verifies a fresh majority,
the exact grant and selected root, and the published result. No edits,
block RPCs, kernel pathname TTLs, or media formats changed.

The installed FUSE regression used two new TLS connections for 64 verified
reads, then recovered from a forced disconnect and idle expiry. With fewer
than two voters it refused retained reads and directory operations. Cold
restart, exact rename retry, fenced abandonment, and handback passed.
The acknowledged and lost-reply VM cuts each reopened three members with
exactly one committed rename. Rocq checked fresh observation authority and
that incomplete or recalled observations cannot retain the stream.

| Observation transport | Trial | Durable rename + directory sync/s | Pair p95 (ms) |
| --- | ---: | ---: | ---: |
| One-shot TLS | 1 | 67.644 | 15.496 |
| One-shot TLS | 2 | 66.714 | 15.929 |
| One-shot TLS | 3 | 67.469 | 15.512 |
| One-shot TLS | median | 67.469 | 15.512 |
| Framed TLS reuse | 1 | 97.086 | 11.054 |
| Framed TLS reuse | 2 | 96.922 | 11.185 |
| Framed TLS reuse | 3 | 98.361 | 11.122 |
| Framed TLS reuse | median | 97.086 | 11.122 |

Three alternating 96-pair runs with exact handback and remount verification.
The control and candidate have the same clustered carrier and checked
member path apart from the observation transport; unrelated changes to
local volume preparation and pack creation are outside the workload.
These are VM measurements, not matched OpenZFS parity, simultaneous
holder-ingress saturation evidence, or physical power-loss acceptance.

- Tested package source: `120c455fd4a0362b3989cbd455055207ddc41479` (control `a14a20770b35d7330df3b747d1120a5fb60b35a7`).
- Installed CLI SHA-256: `dd13d170213da9eb45f665d0076d1dfe948779e0532ed88ee38a9516d9da00f0`.
- Trial log SHA-256 (before 1–3, then after 1–3): `33267a8981dd6e7b78a785c4e7c11db136748d24c87d0692c1ea7b0292c058cb`.
- Mounted/VM log SHA-256 (steady, retry, abandon, ack VM, lost VM): `370c6aacec38d27d2ba1341f5f96015b3693e03061b1ea10de52f2a8a811862c`.

On Linux `7.0.0-44-generic`, kernel FUSE request tracepoints accounted
for the pathname part of clustered rename. All 576 measured pairs issued
four `GETATTR`s and two `LOOKUP`s before the rename RPC, including one
verified missing destination. A relative rename using the open directory
FD did not bypass any of these requests. There were no such calls between
successful rename and its return. Each pair issued one `FSYNCDIR`.

| Application call | Pairs/s | Pair p95 (ms) | Pre-rename FUSE requests (ms) | FUSE rename (ms) | FUSE directory sync (ms) |
| --- | ---: | ---: | ---: | ---: | ---: |
| Absolute paths | 67.587 | 15.594 | 5.483 | 8.134 | 1.003 |
| Directory-relative `renameat` | 66.333 | 15.983 | 5.474 | 8.304 | 0.994 |

Each mode used three alternating 96-pair runs (eight warmups excluded),
with exact remount verification after handback. Latency columns report
the median of trial medians except for the median trial p95. Compared
with directory-relative calls, absolute paths did not change the FUSE
request pattern. Do not trade pathname revalidation for a positive TTL:
a new `stat` or lookup would then be able to return cached authority
while a minority is unable to verify it. Investigate keeping bounded,
authenticated observation connections warm while still doing a fresh
leader check and exact-root verification on **each** operation.

- Tested package source: `a14a20770b35d7330df3b747d1120a5fb60b35a7` (installed CLI SHA-256 `33042d05e8bd198cac6c96b84cbaa804586c18eae8fa451975044981f9da4e2c`).
- Logs and kernel events (absolute 1–3, then relative 1–3), SHA-256: `b163dd83452018d007ad6049551f1d88299ae872493f9c7b14c33901c5eb6256`.

**Keep the voter boundary full sync.** The installed `b9788312d5f1c6ee0d1203ece2cc0488050198d7`
package ran five interleaved pairs of the 96-write clustered FUSE workload
on Linux `7.0.0-44-generic` and ext4. Both arms used the same interposer;
only the data-sync arm substituted `fdatasync` for `fsync` on each live
voter's temporary boundary file. All ten runs passed exact readback from a
new holder after restarting every voter. The separate traces confirmed the
substitution and the matching directory sync count on each voter. Entry
sync, rename, and the append and commit sequence were unchanged.

| Boundary file | Pairs/s, median (range) | p95 ms, median (range) |
| --- | ---: | ---: |
| Full sync | 108.810 (101.644–114.150) | 11.582 (10.979–11.900) |
| Data sync | 112.601 (99.882–113.193) | 11.193 (10.545–12.414) |

The 3.5% throughput and 3.4% p95 shifts were smaller than the spread of
either arm. Do not ship the substitution on this evidence. The journal
still pays two file-and-directory publications per edit; any format or
ordering change needs its own recovery model and cut tests. The traced
runs are controls, not part of the timing comparison. This was not an
OpenZFS comparison or a physical cut.

| Artifact | SHA-256 |
| --- | --- |
| Gate inputs | `df1805e4498f05fd5d092ac920b16f977d91a5a23216c54d877e1947cb31aa46` |
| Alternating runs and controls | `ca623bb86cce5b5432cfe37b7bfc390ae83fb9972cdacad2df5ce7cbec9bdf2d` |
| Full-sync control trace | `b9b8ef315abacc612422fc8b17abaec644df0f6faa86b3106ecbbb6895d76951` |
| Data-sync trace | `ec91e59ee9135c8799f759344c0876f3fa2aeb3e1fbd8094cff1694768f944bb` |

**Installed clustered filesystem overwrite cost.** The package from
`b9788312d5f1c6ee0d1203ece2cc0488050198d7` ran three untraced `--mounted --measure-overwrite 96`
trials on Linux `7.0.0-44-generic`. Each timed 96 six-byte `pwrite` and
`fsync` pairs after eight warmups. The trials reached 97.696, 101.258,
and 101.703 pairs/s (median 101.258); p95 was 12.134, 12.304, and 12.050
ms (median 12.134). Each checked inode and guards, restarted all voter
processes, and verified the exact result under a different holder.

In a separate syscall-traced run, each of the 96 `pwrite` intervals
contained five journal sync calls per voter: one entries `fdatasync`,
two `image.next` file syncs and two journal directory syncs. There were
102 new holder connections across the 96 writes. Member syncs overlapped
the write and following `fsync`; no journal sync started inside those
`fsync` intervals. The median union of journal sync intervals overlapped
7.405 ms of a 23.719 ms traced `pwrite`; member sync intervals overlapped
3.081 ms. These are elapsed trace overlaps across concurrent voters, not
additive critical-path time or uninstrumented latency. Tracing lowered
throughput to 38.368 pairs/s.

Target the voter journal's two durable boundary replacements before
adding a carrier. The append publication and committed cursor serve
different purposes; do not merge or skip their persistence barriers
without checking the recovery model and cutting the actual path. This
is not an equivalent OpenZFS comparison or physical power-loss evidence.

| Artifact | SHA-256 |
| --- | --- |
| Gate inputs | `3c0ed3df73fc5e0d58cf53732bd63a204cebc9b9b26323e12c75bbaf5e457b14` |
| Runs | `5f287a6b0dbbf93eb1f26ea89c430fcf67ce59db0071c951d904d523f6a6c79f` |
| Trace attribution | `66cfa2752cf172c832e3d02f321ed4fb244a46050ef34c7753b4b2ff8057d040` |
| Traced syscalls | `9caf9a06da8150d8a177e0ae2bd5453bf79acae9159bc01ae25068e6aa904140` |

Clustered filesystem edits reuse a bounded authenticated TLS stream per
voter. Each frame has a fresh round and still goes through the voter majority
check and existing grant and edit admission. An incomplete or mismatched
reply drops the stream; the existing queue alone resolves the same pending
edit. Voter journal and member persistence barriers are unchanged.

Five paired runs through the installed FUSE mount on Linux `7.0.0-44-generic`
used 96 six-byte overwrites followed by `fsync`, after eight warmups. All ten
runs verified exact bytes and guards after all voters restarted and a distinct
holder acquired the grant. Across five pairs, throughput improved in all five
and p95 fell in four. The spans still exceed 5%; this test does not qualify
OpenZFS parity, timed xfstests, or saturated ingress.

| Edit transport | Pairs/s (five runs) | Median pairs/s | Median trial p95 |
| --- | --- | ---: | ---: |
| One-shot TLS | 111.547 / 105.371 / 99.823 / 117.616 / 100.671 | 105.371 | 11.624 ms |
| Bounded reuse | 117.773 / 110.187 / 118.781 / 120.577 / 131.678 | 118.781 | 10.168 ms |

A separate syscall trace counted 26 to 2 holder connection attempts during
24 measured `pwrite` windows. A Linux VM cut withheld the second durable
overwrite reply on the same connection as the first successful edit and
killed the leader. Linux returned `EIO` and refused a read on the pending
file descriptor. Sync and exact readback on that FD succeeded through the
surviving majority and after all voters restarted. The reopened journals
contained the same two exact edits; the distinct holder verified final bytes
and returned the grant. Fresh-stream lost reply, rename and resize retries,
minority refusal, and the reclaimable follower's double root cut also passed.
Rocq checked per-round fresh authority and exact reply reuse; all ten focused
pool-log library tests passed. No physical power cut was tested.

- Installed candidate `e02a0ed25b7a6f3411743dd6ab6ed844db8d80c2`, CLI SHA-256
  `abdc4e1bad4758ac1084e9f3a84531d6ca1dd73daa9631835edeb6adc053bb6c`.
- Installed control `9ea0f8ec3849e0292c6be6dcb56435209c8b2b52`, CLI SHA-256
  `2a84e510cbec07553e9152e3fa3d82779cfec587eecd0c044194dd7fa7ce1b10`.
- Paired runs and cut inputs SHA-256: `3a7a414babe9e8f5944edf8cbac1e624bbb3532ab320e1ede6a700971014e0f6`,
  `acb0ac8b273d7a59e64195bb1dbf2f02432a369ca10c8675c97812661104f9a1`.
- Connection attribution SHA-256: `7ad2ebb7de6bdc466001faf210546180b8da3618f9c7b282994806c3ad3c18ca`.

Clustered file overwrite and truncate now stage all six immutable frames
under one reserved batch before the mirrored root publication. Rename uses
the same publication routine. The journal and media format did not change.

Three alternating trials per package on Linux `7.0.0-44-generic` timed
96 serial six-byte `pwrite` + `fsync` pairs after eight warmups on the
same three-voter FUSE fixture. Each trial checked the retained inode and
guard bytes, restarted all voters, and verified the exact result under a
distinct holder. This is a TideFS before/after comparison, not OpenZFS parity.

| Installed source | Median pairs/s | Median trial p95 (ms) | Concatenated logs SHA-256 |
| --- | ---: | ---: | --- |
| `a36389b9cc670705de829d1bc4c6ab0b4c43af06` | 71.973 | 16.833 | `0d3cef130b2bfeb85d9e670c7d3860a536e1982db656b6e11903a509dcbaff13` |
| `139655182b74cba41923c6902e750e137fa25393` | 100.436 | 12.562 | `8be29329c61546aed2f61ceae6bea23de99946f68424eb106c5455b1c157afa8` |

The candidate recovered the exact edit once after cutting a raw follower
before publication and again during cold replay (overwrite, truncate and
rename). Overwrite replay left an abandoned frame untouched. Lost protected
replies for overwrite and truncate recovered exactly one edit and handed
back the grant. Rocq and focused Join and voter tests passed. VM cuts do not
qualify physical power loss.

| Artifact | SHA-256 |
| --- | --- |
| Installed candidate CLI | `2cd799b883566e7d73549d5c03b58430af4a701d47f8125859163d67e39d2829` |
| Overwrite replay cut with abandoned frame | `2f634685c31c0519e9d4defdcfd632fd13bee6de3dcbd7837164259ce53b8357` |
| Truncate replay cut | `28f5b77dea869f96bec4c88e0bfa24d57a282e3f52791ec16f63b9fedcf7a17a` |
| Rename replay cut | `e262eb7a4642503ffcf73f7e23a76d97f0dbbc2732607bbb7ca6643f1eca7c8a` |
| Overwrite lost reply | `092168967fb0a11f08edf44104336610a097697f12d51167a8dc1e70d92ea1c3` |
| Truncate lost reply | `be2cbeea2e6e86d9c510019db6b5a1631804e61ef6176924e0b9788e553dd44c` |

Clustered filesystem voters now persist the five or six immutable
rename dependencies in one checked batch, then publish the same backup
and primary descriptors separately. The applied cursor and new namespace
share one selected root; neither staged references nor an incomplete pair
can acknowledge the edit. The ordinary local namespace path, clustered
block path, and voter journal are unchanged.

The focused member test reconstructed cuts with complete and torn leaves
and with neither, backup-only, or both root copies persisted. Before a
valid new backup, reopen selected the old namespace and cursor; replay
then installed the exact committed edit. After a valid new backup, reopen
checked the exact applied prefix and did not publish twice. Rocq checked
credit admission and cut ordering. The installed package passed the
three mounted tests and all six acknowledged/lost-reply VM cuts.

Three alternating installed runs with the same verified 96-pair workload:

| Rename member publication | Trial | Durable pairs/s | Pair p95 (ms) |
| --- | ---: | ---: | ---: |
| Individual dependency flushes | 1 | 54.413 | 20.072 |
| Individual dependency flushes | 2 | 57.441 | 18.923 |
| Individual dependency flushes | 3 | 53.833 | 20.165 |
| Individual dependency flushes | median | 54.413 | 20.072 |
| One dependency flush | 1 | 61.754 | 18.290 |
| One dependency flush | 2 | 66.910 | 15.700 |
| One dependency flush | 3 | 65.995 | 16.081 |
| One dependency flush | median | 65.995 | 16.081 |

A separate 24-rename trace (including startup and handback) measured 171
→ 75 member `fsync`s per voter: four fewer per rename. The journal stayed at
30 entry syncs plus 60 each on boundary file and directory. This is a
local VM result, not a physical power-loss qualification or performance
parity. The next measurement should separate the remaining quorum proposal
and journal costs from Linux pathname revalidation; neither authority nor
publication barriers should be removed without equivalent recovery rules.

- Tested package source: `a14a20770b35d7330df3b747d1120a5fb60b35a7` (control `863bf8dcb738ffc2178a27acd6874d297a45653f`).
- Installed CLI SHA-256: `33042d05e8bd198cac6c96b84cbaa804586c18eae8fa451975044981f9da4e2c`.
- Six trial logs (before 1–3, then after 1–3) SHA-256: `3f7a54e19760d3e2913a8290b5134d475c81660f6331f35fcf58a78cbc3dcaff`.
- After-run voter syscall logs SHA-256: `f75ab14ba8226d4945a64b78adf4a5bfb9e726d9ed4a18c104318cd42af722f7`.

Clustered rename latency attribution: three installed diagnostic runs on
Linux `7.0.0-44-generic`, each with 96 measured pairs and eight warmups.
All three voters applied each of the 104 renames per run; each completed a
verified remount after writer handback. Diagnostic source was `863bf8dcb738ffc2178a27acd6874d297a45653f`
plus elapsed-time probes (CLI SHA-256 `e17ac0dcb47baad1a1a516f1b292f10bd62fb0acad44d780370634b9960a2ffa`).

| Span | Count | Median (ms) | p95 (ms) |
| --- | ---: | ---: | ---: |
| Application rename plus directory sync, excluding warmup | 288 | 18.340 | 20.170 |
| Holder edit: authenticated TCP/TLS connection | 312 | 0.459 | 0.512 |
| Holder edit: send through authenticated reply | 312 | 10.077 | 11.772 |
| Leader edit: fresh majority and applied-floor check | 312 | 0.118 | 0.143 |
| Leader edit: validate and plan | 312 | 0.113 | 0.129 |
| Leader edit: Raft proposal through local apply and receipt | 312 | 9.627 | 11.289 |
| Leader entry file `fdatasync` | 312 | 0.542 | 0.665 |
| Leader append boundary publication | 312 | 0.975 | 1.219 |
| Leader committed boundary publication | 312 | 1.182 | 1.423 |
| Leader canonical member apply (includes verification and publication) | 312 | 4.914 | 6.158 |
| Voter filesystem observations: majority check | 2,628 | 0.123 | 0.154 |

Spans overlap and their percentiles do not add. The 312 edit rows include
warmup; the observation count includes additional validation reads.
A separate 24-rename syscall trace on the unmodified package recorded 171
member `fsync`s and 30 entry `fdatasync`s per voter, plus 60 each on the
journal boundary file and directory. Those totals include election,
startup and grant handback, not just the timed pairs. On this one-host VM,
start with repeated member flushes inside rename apply; do not skip the
leader check, merge journal boundaries, or acknowledge before the exact
root and cursor are recoverable. This is diagnostic evidence, not parity,
physical power-loss, or cross-host transport qualification.

- Instrumented span logs SHA-256: `41b45094fffb34f1e58f2237d9bbcc585200676e977fcbe408c5e0ae4ed29283`.
- Unmodified package sync logs SHA-256: `c1ebb8779718b34350bf989a47d037c584361a8f66451f21a49cf823a14242af`.

Clustered FUSE now classifies both rename names using one fresh, verified
directory view at the selected root. The commit still checks the exact
predecessor. Installed tests verified a hard-link alias no-op, refusal of
an occupied distinct target and missing source without a member or journal
change, minority refusal, exact lost-reply recovery, and a fenced successor
when the request was abandoned. All six rename, resize and overwrite VM
cuts passed. Rocq checked the single-view and no-replacement rules.

Three alternating installed before/after runs of the 96-operation workload
below measured:

| Preflight | Trial | Durable pairs/s | Rename median (ms) | Pair p95 (ms) |
| --- | ---: | ---: | ---: | ---: |
| Two lookups | 1 | 51.651 | 17.829 | 22.067 |
| Two lookups | 2 | 52.920 | 17.965 | 20.136 |
| Two lookups | 3 | 55.456 | 17.021 | 19.230 |
| Two lookups | median | 52.920 | 17.829 | 20.136 |
| One directory observation | 1 | 56.614 | 16.418 | 18.900 |
| One directory observation | 2 | 58.260 | 16.140 | 18.267 |
| One directory observation | 3 | 57.871 | 16.102 | 18.688 |
| One directory observation | median | 57.871 | 16.140 | 18.688 |

A separate 24-pair trace counted two holder connections within each rename
instead of three; directory sync still used one. The four Linux pathname
revalidation requests preceding rename were unchanged. The improvement does
not close the performance gate. Next, measure the remaining leader-check,
transport and durable apply spans before choosing what to change. Do not
remove the fresh majority or exact selected-root checks to reduce RPC count.

- Tested package source: `863bf8dcb738ffc2178a27acd6874d297a45653f`.
- Installed CLI SHA-256: `a8455af147de209b2082810124982287f1dfe0ce0712178acda8420fdf832ebf`.
- Six trial logs (before 1–3, then after 1–3) SHA-256: `d96bad12fc104bed1d17ac620db5ce035e97915ae60fb1aa374a36fe8b278f9b`.
- Traced after-run holder log SHA-256: `eae27357744a7d89ea7cc191c84a19665d08ddc86ee115d02d2a6c42721b69db`.

Clustered FUSE durable rename baseline, installed source `1202f2f4504ac4f09a50ebe2be0b0e880110a16d`
(CLI SHA-256 `2a4ed0e9a48f9f24e05c32bbc85df6d33fac23298e1b92e3e7b5b5d8ca7a557c`), Linux `7.0.0-44-generic`: alternate three runs of
TideFS and a local OpenZFS mirror. In each run, one process alternated one
442-byte file between `source` and `destination`, calling `fsync` on the
same directory descriptor after every successful `rename`. Exclude eight
warmup pairs and measure 96 more. Every run verified the exact final name,
inode and bytes, and then the name and bytes again after grant handback or
ZFS export/import. No cut or parallel workload was run in these trials.

| Filesystem | Trial | Durable pairs/s | Rename median (ms) | Directory sync median (ms) | Pair p95 (ms) |
| --- | ---: | ---: | ---: | ---: | ---: |
| Quorum FUSE | 1 | 55.580 | 17.023 | 1.011 | 19.191 |
| Quorum FUSE | 2 | 51.131 | 18.862 | 1.026 | 21.114 |
| Quorum FUSE | 3 | 52.210 | 17.848 | 1.049 | 20.963 |
| Quorum FUSE | median | 52.210 | 17.848 | 1.026 | 20.963 |
| OpenZFS mirror | 1 | 1492.734 | 0.040 | 0.615 | 0.759 |
| OpenZFS mirror | 2 | 1688.564 | 0.035 | 0.549 | 0.635 |
| OpenZFS mirror | 3 | 1570.509 | 0.041 | 0.584 | 0.727 |
| OpenZFS mirror | median | 1570.509 | 0.040 | 0.584 | 0.727 |

The three TideFS voters used separate 8 MiB member files and journals on the
same ext4 virtual disk and local TCP. OpenZFS used two regular-file vdevs
on that disk, `ashift=12`, `sync=standard`, checksums on, compression off,
OpenZFS userspace `2.2.2-0ubuntu9.5`, kernel `2.4.1-1ubuntu5.1`. This local
mirror lacks authenticated quorum and writer failover. The results locate a
roughly 30× throughput gap to a local reference; they do not establish
performance at equal guarantees. No timed xfstests row was qualified.

In a separate trace of the same installed CLI, all 24 rename pairs did two
kernel `LOOKUP`s and two `GETATTR`s (one holder connection each), followed by
three holder connections inside `FUSE_RENAME` (two source/target lookups
and an edit), then one in `FUSE_FSYNCDIR`. Each observation gets a fresh
leader check; a connection count is not a measured breakdown of TLS,
quorum, journal or media time. First remove or combine redundant preflight
observations without changing the exact selected-root or minority checks.
Clustered file creation still depends on closing the performance gate.

- Workload SHA-256: `f1674421970b310a44190f0101911e71655b5575527afdb92d0644d0c21ea024`.
- Trial console SHA-256: `71c62ca1e6ce97573f76abc378ef9382bdc790a6fd0192d14e281490ceb6fc74`.
- Holder syscall trace SHA-256: `88c6de067b8c607897bc3c14fdc6e9be290819c362bae2b54fd4401674a59c18`.

Clustered FUSE now validates the live root directory handle and uses the
same exact retry and final majority barrier for `fsync(dir)` as it uses for
file sync. The old package returned success in a minority and after a lost
rename reply without unblocking subsequent reads. The fixed package returns
`EIO` in a minority and resolves the original rename without appending or
publishing it twice. Directory capture still preserves the original cookies.
An abandoned unresolved request continues to block the replacement holder.

The packaged candidate passed both rename VM cuts using directory `fsync`,
plus the four file resize and overwrite VM-cut regressions. Independently
reopened journals agreed on exactly one committed mutation per run. Rocq
checked the live-handle and majority obligations and the exact retry rule.
This does not qualify physical power loss or the namespace performance gate.

- Tested package source: `1202f2f4504ac4f09a50ebe2be0b0e880110a16d`.
- Installed CLI SHA-256: `2a4ed0e9a48f9f24e05c32bbc85df6d33fac23298e1b92e3e7b5b5d8ca7a557c`.
- Before-fix minority log SHA-256: `aaa8ec94b0476140720879757add9243bed289751d4afa51f9fffdc2a53c4dde`.
- Mounted lost rename log SHA-256: `71f34b41aabc5bf494397ab2b941bfec3ef09191a36fd0ef4b7b74804ef8b625`.
- Lost rename VM-cut log SHA-256: `188ed84f86dfd54e2ea93245dafc3a5dcc14ad628494d9ac9f4ba9b4dbbdc49e`.

On Linux `7.0.0-44-generic`, a lost reply to a committed growth left the
kernel's old inode size in place even after `fsync` resolved the edit.
`pwritev2(RWF_APPEND)` then overwrote bytes at the old EOF. The regression
fails with the old installed CLI and passes with the fix: after an ambiguous
size change the attachment refuses further mutation with `EIO`. Exact
`fsync` recovery still permits verified reads and clean grant return; a new
mount loads the committed size. A failed delivery on the FUSE request
channel also fences mutation when it would leave the size stale.
This does not qualify atomic append on the clustered mount.

The packaged candidate passed both mounted reply-cut paths and all six
separate-VM resize, overwrite and rename cuts. Each reopened journal
contained exactly one committed mutation. The lost-resize VM test checked
that further writes were refused before reading back the exact committed
contents. These are VM cuts, not physical power-loss tests.

- Tested package source: `6a7b64c7a84a704d0558009279be9330b3d63c09`.
- Installed CLI SHA-256: `f6b8c37a8e81078fdf71d2f6f51a5a5ee347d7c26035470cf7a80c54b408ceed`.
- Before-fix regression log SHA-256: `4359fd594ea0122c03dc1ff0cb7eae457b19b67be0ea91c1d2ec9c73f3335516`.
- Installed regression log SHA-256: `f4e82da3c3e9b411fd08530eacafd4eb9b08a7640d91bd2bdafaa4b4c7858fcb`.
- Lost resize reply VM-cut log SHA-256: `b18aeb39c43cc39a25032d5aa467432b7fcd61e2d124ac93f4f70f8e282d44c7`.

A clustered FUSE writer can extend an existing file with `pwrite` or
`truncate`, shrink it through a path or descriptor, and open it with atomic
`O_TRUNC`. Gaps and extensions read as zeroes; shrink preserves the retained
prefix and inode. Operations beyond the flat frame limit of 4,032 bytes
fail with `EFBIG`. The installed mount refused mutations with a minority
and refused a replacement writer when a resize reply was unresolved.

Both resize VM cuts (after acknowledgement and before reply delivery)
passed, along with four rename and overwrite regressions. All three reopened
member/journal pairs verified exactly one committed mutation per run. The
original descriptor and the next writer read the exact final bytes after
all voters restarted. The mounted retry also verified that `fsync` did not
append or republish the resize. Append, create, and replacing a distinct
inode remain unsupported; VM cuts do not qualify physical power loss.

- Tested package source: `d6d5bb48cf34d238be1251b097d81fb8001f0e3a`.
- Installed CLI SHA-256: `a795d171b7364d9cad347e7db34b6056fd3f1eae7f58ee49b86d6be476a73ed7`.
- Mounted retry log SHA-256: `73ddf3529e4b78f14f887b996bfa9872a8871480c773cd9577e25e19f813dda6`.
- Mounted abandonment log SHA-256: `01fce8a70134835e16bb981243ae7877ded8f0e0259536c412daba6ba495feea`.
- Acknowledged resize VM-cut log SHA-256: `38a35c4ed30d4e810e395e6427282e4ed3fb75e996935c3bc139c761d37c4d88`.
- Lost resize reply VM-cut log SHA-256: `409b27ff2aa3f1267055bb8fa6ff9282f3f012139d1bdb74f6ed23a3510e5d46`.

A clustered FUSE writer can overwrite an in-bounds range of an existing
file. The quorum binds the exact inode, offset and bytes to the issued grant,
operation ID and selected root. An identical-byte write changes the durable
apply history without changing the logical root. The installed mount refused
out-of-bounds writes and writes in a minority. After a lost reply, `fsync`
on the existing descriptor recovered the committed result without appending
or republishing it. Unmounting without resolving the reply kept a replacement
writer fenced.

Both overwrite VM cuts (after acknowledgement and before reply delivery)
passed, as did both rename regressions. All three member/journal pairs
verified exactly one committed mutation after cold reopen. The original
descriptor and the next writer after committed return read the exact bytes.
This baseline predates the size changes above. It does not qualify physical
power loss.

- Tested package source: `b1ac92cc5a3cb0bc4ad20c7e45a635824c373d52`.
- Installed CLI SHA-256: `758f54edfc6f1873e438f310a234320fe73a1c8dd68c9c9b7d8204022e3393f6`.
- Mounted retry log SHA-256: `781a02d635242d0140889f51ac18a26186b6a4182e34607ed6485bda1e09e9ac`.
- Mounted abandonment log SHA-256: `8f144de9cf240c77d414c05342e146a27e3cee75b2892c35f5c53c447ee7bd8f`.
- Acknowledged overwrite VM-cut log SHA-256: `d86f3ee68d50f3065cf94cc5eb6a23dcb9f8a376e60ddb50732b5fec15e3e8cd`.
- Lost overwrite reply VM-cut log SHA-256: `bea33c78acc0a2148f27b968b245d91cd3cac70a87a462f8b65482bc53499c51`.

The clustered FUSE mount can enumerate the verified root. An already-open
directory retains its captured name order and cookies across a rename;
a fresh open sees the new name. Each page still requires a fresh majority.
The installed mount refused both open and fresh directories after losing
two voters, then resumed both views after the voters reopened. The focused
Rust and Rocq suites passed, as did both separate-VM rename cut cases with
this package.

- Tested package source: `85649fc59ac0af3e4c71c2226af45c8ac76277c6`.
- Installed CLI SHA-256: `fc25c7779cfeefb8ef013e2f76102c30811ac34ab5c3f3e6c58031f56fb0604e`.
- Mounted directory log SHA-256: `c05c5d675d2d30160cc24d85b30975dcaa14784a1caac2dcd0521d141dcaa3d2`.
- Acknowledged rename cut log SHA-256: `7ae94df9d7f2f0fd7902468fb01c11860a21804353283470886bb52126424018`.
- Lost rename reply cut log SHA-256: `2fc780eeec764a0541111f82718a3c86a2608e1beffec475328ee5e85b02dc36`.

Three separate Linux voter VMs each owned a canonical member file and
its journal on a private raw ext4 disk (`cache=none`); a fourth Linux VM
held the mounted descriptor. The runner killed the leader after the
acknowledged rename in one run and before the protected reply reached
the holder in another. In the lost-reply run the syscall and a pending
FD read returned EIO, then `fsync` recovered the rename through the
two surviving voters. Both runs cut the remaining voters, cold opened
all three original disks, and read the same inode from the original
mount. A fifth VM acquired a writer grant after committed return and
read the renamed file. Installed offline verification checked all three
member/journal pairs and exactly one committed rename at index 3.

- Tested package source: `d928aff3262cf7ca5c0f9289b8ff3da3e4d31f30`.
- Installed CLI SHA-256: `7061aa6d24146f7dd4aaaeb7e548ca82bef72bf37308a9e8432b3c6e425646cb`.
- Linux `7.0.0-44-generic` kernel SHA-256: `b9bf9d1463a63a53512e473f3589e66097eb6d40981d6059af231b6ef251a3b9`.
- Acknowledged rename cut log SHA-256: `b5abf9dd7ff7f7e154fe18f0faf211e5db6771ca7defe7f506e1cd584b65d6e2`.
- Lost rename reply cut log SHA-256: `5b75998c5838c4c0df5dd0bd468a3ca0f9c76a50e2ad557f60353f31c033ed4e`.

The VMs share one physical host. These checks do not qualify physical
power loss, raw block filesystem voters, or the FPGA participant.

A retained FUSE descriptor can now resolve an ambiguous earlier rename
with `fsync`. A syscall-level `rename` retry alone cannot do this: Linux
can issue a lookup before dispatching it, and the mount refuses lookups
while the write is pending. `fsync` retries only the saved operation,
then verifies the selected root through a fresh majority.

The locked package from `d928aff3262cf7ca5c0f9289b8ff3da3e4d31f30` passed
both mounted lost-reply cases with the fixture from `bc885427a67074f4d4d6843dbd5995a7b258ed9d`.
The loopback relay discarded the protected server response without
terminating TLS. All three member images changed and agreed on the
committed boundary before retry. The retained FD and a different rename
were refused while pending. `fsync` gave readback of the renamed inode
without appending another entry or rewriting a member. In a separate
run unmount without resolution did not begin return, and a second holder
was refused. All voters were separate processes in one guest, so this
is not independent-host, network-partition, or physical power-cut proof.

- Installed CLI SHA-256: `7061aa6d24146f7dd4aaaeb7e548ca82bef72bf37308a9e8432b3c6e425646cb`.
- Mounted retry log SHA-256: `a6a7d6c9f815061c92f8439cc4f8ed290d7f640eef5e939872322cf343c3d2f8`.
- Mounted unresolved unmount log SHA-256: `d9a6bb4696f6a2ae96ee2773ff182125c490f681a66a9998aaf96415d2dc4e76`.

`tidefsctl cluster filesystem-mount` now exercises the first canonical
clustered FUSE workflow. It opens no local member. An exclusive holder
uses verified, uncached lookup and inode reads, and can rename a root
file to a vacant name. The test read the original inode through an open
FD across rename, checked the old name was absent, and fsynced the FD.
After two voter processes stopped, that FD returned EIO. After all
three voters reopened their original journals and members, the same
mount read the renamed file. Clean unmount committed the exact grant
return; a second holder then mounted and read the same bytes. Each
voter's selected member passed exact enrolled replay verification.

The locked package from `e49776cc0a566d6fb0cf269c3441b8536e3ac94b` passed
`validation/clustered-filesystem/voter.py --mounted` on Linux
`7.0.0-44-generic`. These were separate voter processes in one guest,
not separate machine or power domains. The focused member, pool-log
and cluster-delegation Rocq suites passed too.

- Installed CLI SHA-256: `695e34d838bce561490cab8c9ddf9b5fb022595ef37ca183323853e7c0e531da`.
- Mounted workload log SHA-256: `b07f61fb08ffb264ff4a4af02856cadf79350a2c3097042f36242a8c41ad9161`.

This baseline did not yet include directory enumeration. The current
mount now admits in-place file overwrites, but not rename over a different
live inode.
This baseline predates the reply-loss checks above. The full clustered
and FPGA gates remain open.

A holder with the exact open writer grant can now look up a name or
read an inode range over TLS after a fresh majority check. The voter
checks the expected logical root and reads the canonical member under
the apply lock. Only a verified miss becomes a negative lookup. The
test read the same inode and exact bytes at its new name and after all
three voters reopened; stale roots and minority reads did not publish.
Cancellation releases the read-use pin without resolving a pending
write. This earlier test did not use a mounted consumer or return.

The locked package from `aae063db7737c9f179b1369992d808d6ba13920a` passed installed voter restart on Linux
`7.0.0-44-generic`. Readback itself was tested through the three-voter
socket fixture in the pool-log suite, not a mounted client. The focused
member and cluster-delegation Rocq suites passed too.

- Installed CLI SHA-256: `2daa22c61f624ab931528ad55637ed770b06b88b204a5ceb1f88f525d1674a6c`.
- Installed voter test log SHA-256: `ff498e4d59c134630817d9e25e0787d00454ec59a2f04db2514fe253e88e4f31`.
- Pool-log socket test log SHA-256: `92444a8660f30982e6249da9a12d87a16aaf9b092ff8925f0d866e3b75c615c4`.

The filesystem holder endpoint now commits a rename over mutually
authenticated TLS. The client supplies names and a predecessor, never
a successor root. The voter derives the successor from its verified
member; committed apply rechecks the grant and reads back the new root
before reporting success. An exact historical reply also needs a fresh
majority. A three-voter socket fixture confirmed success, exact retry
after cold reopen, refusal for an unenrolled leaf or a different holder
without the grant, refusal of a conflicting retry, and no success on
a minority. The replacement holder remained blocked. The fixture used
three real journals and members inside one Linux guest, not three host
failure domains. This is not a mounted workflow.

The locked package from `b055f6b8add1c14acff25c2a12456d7a465a0598` passed the installed voter restart
fixture with dedicated holder endpoints on Linux `7.0.0-44-generic`.
A missing journal won over a deliberately occupied holder address;
filesystem sockets now bind only after recovery. The focused member,
pool-log, and cluster-delegation Rocq suites passed. At this earlier check readback over
TLS, mount integration, and tested holder return were not yet qualified;
there is no local fallback for an enrolled member.

- Installed CLI SHA-256: `c2b002a2d8918e69f1211863a66f3378e1dd2e53d529af8c91e2e21068121c5c`.
- Installed voter test log SHA-256: `3d25db2ed15064d41c96a13f60dd30c08c34c869c0ed026cf4cfa36a4e15a4f3`.
- Pool-log socket test log SHA-256: `0ef5f4488bd1cc147ddfd85117d5590a4b48d00cafd58947d9b4cade411447ce`.

Filesystem voters now replay the committed rename projection before
listening. They reconstruct the exact member cursor from committed
reservations and rename stamps, then apply only the missing suffix. An
uncommitted but durable log entry did not change media. After commit,
reopen published it once; an exact retry returned the original result,
and altered bytes under the same operation identity were refused. The
first result was not written again during cold reopen. The replay check
used real journal/member files and an injected durable commit position;
it did not submit the mutation through a running network voter.

The locked package from `0e29e4db03648ef37062a48b9cc086d015ffdb55` passed the installed three-voter startup
and cold-election check on Linux `7.0.0-44-generic`. The Rocq and pool-log
suites also passed. At that earlier check no filesystem holder RPC was enabled.

- Installed CLI SHA-256: `f9da510181535f59ca88bff8ec6c9e3340b3ea664328baab31cceeea736f7eb8`.
- Installed voter test log SHA-256: `255c91c6a947a2af952c07ebd2d807da6d91edde77d3c99a2522052d14a05a45`.
- Committed-prefix replay test log SHA-256: `85f8538521720e71f4ad707b56546ec3adbc4de2c3362847abc5124c27ef679e`.

The voter-local member now stages a rename with the canonical directory
planner and selects its namespace and replay cursor in the same root.
The caller must match the cursor to its committed journal before repair
or writable takeover. The member tests injected five descriptor-copy
states. Reopen either selected the old pair and applied the rename once,
or selected the new pair without reapplying it. Local import and a wrong
prefix were refused without changing media. These are injected file
states, not observed machine or power cuts.

The locked Nix package from `c8a1c14beb7711fd67bcff0c421fb46d464a86d2` passed
`validation/clustered-filesystem/voter.py` on Linux `7.0.0-44-generic`
with the expanded lifecycle leaf. The leaf is unreleased; recreate older
filesystem enrollment fixtures. No legacy layout is accepted. At this earlier check the voter accepted only membership and election
entries.

- Installed CLI SHA-256: `1157c200fc645fdd9bfe90f53a919e224f2ae1f2f1f798544e3b7bae9a2b08a6`.
- Installed voter test log SHA-256: `58ff2bfb33bbcd46b3e85522f4f4f62368926b6bc59b8739ab4bf614b2904572`.
- Canonical member recovery test log SHA-256: `a435442b0e585def4fa9316229c83a8673a84c3feb37e72d12e7f375ada1a5ec`.

The locked Nix package from `cdcb42c711464eaae840cb6dba78acb8c2b63d22` passed
`validation/clustered-filesystem/voter.py` on Linux `7.0.0-44-generic` in a
single authorized guest with three independent processes, journals, member
files, and TLS credentials. After a durable initial commit and process
kills, the old leader alone could not confirm a majority. The other two
original pairs elected a leader in a higher term; all three journals then
committed that term. Missing or substituted journals, the control-only
route, and repeated bootstrap were refused. Filesystem media did not
change. Rocq and the pool-log tests also passed. This is process recovery of
membership and election entries, not filesystem-operation or power-cut recovery.

- Installed CLI SHA-256: `08064152f6cc02bc46ff1a760b8c24e898702bd31bf66643c4d2e46c9bfbe99b`.
- Installed voter test log SHA-256: `47a6f977be44fea4a9a777a24ea70bcb9569b82e83db4c2ccec8ec6227d1ab85`.

The locked Nix package from `f78cc789ca803a54f395c4fe3a509c957bd799dd` passed
`validation/clustered-filesystem/enrollment.py` on Linux `7.0.0-44-generic`.
Fresh CLI processes reopened the exact member and journal. With the same
logical seed, the other member's journal was refused, as was a missing one.
A wrong seed created no journal, a bound member refused reenrollment, and
both read-only and edit FUSE mounts refused the bound member. The tested
refusals and cold verification left the member byte-identical. No quorum,
native mount, or power-cut recovery was exercised by this check.

- Installed CLI SHA-256: `b8d7feea04568357587cea2f0552a8a6f218cdec143a5c4d846b3815d167b6a1`.
- Installed enrollment log SHA-256: `da6e731587456688c2b586bb17cad40e7bc58d6877095d78b3086bbcc9c7a06f`.

The locked Nix package from `6d969d538a5f3ac4e67d37f705d89d5b0ae67c66` passed
`validation/clustered-filesystem/seed.py` on Linux `7.0.0-44-generic`. Two
independent FUSE mounts created one name plus a hard link to the same inode;
an extra write-and-restore history produced different physical roots but
identical logical identity. Changing just data or just a name changed the
report. A live writer, wrong dataset, and corrupt payload were refused;
offline inspections did not change media. Rocq 9.3 rechecked the delegation
suite, including the seed transcript. No voter or distributed write was
started by this test.

- Installed CLI SHA-256: `98245673b60a6308733db781d9807790ef8c72a86322afcc616f72b6658fc025`.
- Installed seed test log SHA-256: `a1e3f8e5cbfa6c1e4bc7763ddc67585c61f9ab926b83dc2242ff85b3ae61ea31`.

The locked Nix package from `e340fff1a0f6add12d2eb4e605fbdd781e36f1a2`
installed into a fresh profile. On Linux `7.0.0-44-generic`, the installed
storage node listened with cluster leases and an explicit peer identity.
The installed `cluster pool create` refused at attestation before sending
a create request. The server received no create request, the whole 256 MiB
disposable member was byte-identical by SHA-256, and no FUSE mount was
attempted. The create client starts a `LocalEmbed` transport without a
credential or pinned server identity; the lease-enabled server requires
attestation on its `Control` endpoint. This fails earlier than the
historical mount refusal above.

A separate test used the same installed CLI to create an explicit
canonical Pool and filesystem, then invoked `pool mount` with
`--canonical-member`, `--canonical-edit` and the cluster owner arguments.
The command reported `canonical mount cannot attach a cluster` before
contacting the authority. No FUSE mount appeared and the member was
byte-identical. This result is independent of the provisioning failure.

Fixing the prototype create handshake would not qualify M5. It would
still leave the canonical carrier without a quorum filesystem operation
or a mount-attachment fence. Start with the canonical quorum path, not
by relaxing the prototype transport or routing a canonical mount into
lease-only ownership. Keep provisioning separate from permission to write
the exact member. Follow the [exclusive cache-domain profile](../openspec/changes/design-verified-tidefs/cluster-protocol.md#membership-ownership-and-cache-domains): a replacement needs a
committed return after drain or an external fence, not lease expiration.

- Installed CLI SHA-256: `c572b2a3fa884183076981b96e642b6c8d841831ab0de11f08fe9823ed378a70`.
- Installed storage node SHA-256: `08420aac293f10d1b3964eb12bb43571ff3265c40503636a4a74ba702b49d932`.
- Refusal and whole-member integrity log SHA-256: `38f5ff54dadd238d083cd4b21d43734b9e324e3d0ec07598a1a7c0bf5a9a540d`.
- Storage-node log SHA-256: `d8a2e079f8695cefeb97be791976872183ea404dd14966fb95cb5d392b94aa24`.
- Canonical mount refusal and whole-member integrity log SHA-256: `c521b27d73bcd1e8c051c4851694d8be5682f7a143387b46953d6b286838d8cf`.

Clustered POSIX advisory locking is open: remote FUSE mounts keep separate
advisory lock tables. Before claiming cross-client `fcntl` or `flock`, either
wire a fenced, cancellable shared lock path and verify it through two mounted
clients, or make the unsupported scope explicit at mount admission. See the
[clustered POSIX audit](design/locking-audit.md#clustered-posix-pool-custody-synchronous-rpc-and-local-advisory-locks).

Before enabling shared-media clustered POSIX takeover, verify expiry during
an already admitted raw root append or receipt publication. A local mutation
deadline does not cancel member I/O. Show a downstream fence or confirmed
quiescence and custody transfer that prevents the old owner from publishing
after replacement. See the [checkpoint audit](design/locking-audit-checkpoint-and-recovery.md#mounted-posix-lease-expiry-is-not-a-storage-fence).

Bound remote POSIX handle retention across disconnect and same-incarnation
reconnect. Verify last-close orphan retirement and distinguish a carrier
that stopped with an error from one that still holds I/O custody before
export or lease handback. See the [teardown audit](design/locking-audit-maintenance-and-control.md#stop-cancellation-and-ownership-return).

| Origin | Carry-forward work |
| --- | --- |
| #2710 | `tidefsctl cluster voter` starts and reopens the fixed-roster control quorum. Three Linux CLI processes confirmed a majority, were killed, and reopened the same journals. One reopened voter did not confirm a majority; it returned with its peers. Canonical Pool replication and holder enrollment/attach are not wired. |
| #2713 | Opener-aware delegated stop landed in `d31538c7`; real ublk refused new I/O and held the successor until a separate opener closed. |
| #2719 | **Taken — session nine:** wire the quorum-authorized RDMA frame source from tidefsctl. The source now distinguishes refusal before SEND from an uncertain provider post, which retains the grant. In two five-kernel RXE runs after leader loss, recall before post sent no RoCEv2 packets; in the other run a timed-out SEND kept the source pinned until it polled the same completion queue. The writer waited for both returns. Coordinate launcher integration with the installed canonical attach owner. This does not cover voter provisioning, writer attachment, or voter transport scheduling; physical RNICs remain unqualified. |
| #2724 | Managed descriptor custody landed in `098ef91e`/`89937a32`; real ublk recalled a partial client before the successor read exact data. |
| #2728 | Full CLI routes clustered ublk to the voter quorum. The 1,024-block all-voter machine cut passed on the installed `5670024d0` default package. |
| #2729 | Avoid rescanning all receipts on a monotonic Pool generation reservation |
| #2735 | **Taken — session nine:** archived canonical candidate passed the 1,024-block readback before and after the all-voter kernel restart with bounded fresh-majority transport and typed RPC deadlines. Verify on the integrated carrier. Own transport/readcheck failure diagnosis, not canonical Pool provisioning, voter journal format, or installed writer attachment. |
| #2737 | Numeric `block detach` refuses a quorum-managed ublk slot. Linux tests verify exact I/O after refusal, clean handoff, and successful numeric detach after the same slot is reused for an ordinary device. |
| #2743 | On the 64 MiB `1ffd187d` candidate, an instrumented voter paused after committing a 4 KiB write but before sending its authenticated reply. Killing that kernel left the original Linux ublk writer to settle from a surviving voter's exact receipt (same grant, operation, digest, and commit index). It did not issue another write. After all three voters restarted, a fresh successor verified the write and an older guard. Each recovered journal contained one copy of the operation. Repeat on the installed canonical Pool carrier. |
| #2750 | `df35b30f`/`eb060ae1` stopped rewriting the committed voter prefix; bounded checkpoint, replay and physical reuse still need sustained overwrite coverage. |
| #2756 | Attach usable canonical cluster volumes with bounded authenticated reads |

The foreground frame-source candidate passed two separate five-kernel Linux
cases on a 64 MiB canonical volume. One case read exact cold data through RXE,
read a second exact block after taking a voter offline, then verified the
successor's block after both readers returned. In the other case, cutting the
peer link made a fresh cold read fail without delivering a payload. The older
candidate has its own voter and attachment wiring: port only the frame-source
changes onto the installed canonical quorum, not its older transport, journal,
or CLI. Re-run both cases on the integrated binary. The local candidate commits
`97f7da47` and `1b105b1b` are in `product/canonical-source-service`; the same
completion-queue drain ordering is covered on `master` by `17f99a3a`. These
runs did not qualify physical RNICs or the 1,024-block power-cut workload.

A separate five-kernel RXE test forced the first foreground SEND wait to expire
after a successful post. Only the source command was instrumented, on
`1b105b1b` (binary SHA-256
`df9c9b3dbf19970c8bf9caed3767f4c18300216f13960f5e99da3bdbb1d6838b`).
That command closed its listener, observed recall with the SEND still pinned,
consumed the completion on the same queue, and returned grant 2 at index 10
before exiting with a timeout. The cold read returned EIO and no bytes despite
16 forward and one reverse RoCEv2 packet. The sink returned grant 3 at index
12; the successor then read the exact last 4 KiB block and returned at index
15. This run kept all voters up during the SEND cut. An earlier run combining a
voter stop with the cut hit EIO on the cold read but failed before capturing
the source drain, so it does not qualify the combined schedule. Retained
`source-expireone-serial.tgz` SHA-256:
`d9c6056cabd2499e05ed73755154edfa146c9479f4dc532233726d044712bbf2`.
The canonical voter supplies metadata-only block witnesses (`68661ec94`).
The Linux TLS test (`0553e6261`) checks the two exact frame digests after
reopen and refuses wrong grant indices, old roots, foreign leaves, recall,
and minority reads. Flipping one byte before encoding makes the digest
check fail. The canonical source and sink now use those witnesses through the
existing RDMA lane (`f6464176b`). In one Linux KVM guest with an active RXE port,
closing the second demand after the first SEND left the destination unchanged.
A fresh read completed both SENDs and returned the exact 4 KiB block. A warm
read returned the same bytes with the listener closed (`e70a8591e`). The test
source read a separate Pool copy at the committed root. This is not an
installed reader, a cross-kernel peer cut, or physical RNIC coverage. The
inline fixture is not a fallback for the canonical volume.

**Session nine — clustered block authority cut over:** all socket and
installed block carriers now use canonical Pool media. The old 32 KiB log
projection, root selector, legacy write shape and voter payload-read route
are removed. `cluster voter --control-only`, clustered filesystem voters,
and ordinary local block attachments keep their own paths.

The retired inline cache, frame-use helpers and fixture-only model are gone.
The canonical witness tests cover exact frame identity across pools and roots,
eviction, corrupt fragments, and recall before publication. File-backed
volume projections keep their own cache and grant checks.

The default Nix package from `1b7b6e403131be9b0de255e136605b690f3b2da7`
passed 11 [clustered ublk cases](../validation/clustered-ublk-cut/README.md)
on independently booted Linux `7.0.0-44-generic` guests. The 64 MiB volume
recovered 1,024 exact blocks over RXE after restarting all voter kernels.
The same binary passed two-frame and zero-frame cache checks, elected voter
loss, minority read and write refusal, a peer partition, lost READY after a
posted receive, failed drain with an external Linux opener, lost issuance
with a missed first quorum check, and a leader cut before write reply
delivery. The retained opener and partition each blocked the successor;
the ambiguous write used two submissions for two operations and one receipt
query, with exact cold readback. The delegation proof and 68 ordinary
Linux Rust tests passed. This does not identify the earlier untraced
writer EIO or qualify physical RNICs.

- Installed CLI SHA-256: `ff4e83b9dfbcc0083acd440c0ad2566769bfbbba5188791d5fc21a5f8cc13af3`.
- Installed carrier log SHA-256: `ecf523f5a0f03ef968b4e282b15569773f06a7d5af77b9b5d2aa74e408af526f`.

The locked Linux package from `0dcc57d006d3a751c022dc26400a2c27826ddfdb`
passed the [installed clustered-ublk runner](../validation/clustered-ublk-cut/README.md).
The 64 MiB volume recovered 1,024 exact blocks after all three voter kernels
restarted, with bidirectional software RXE traffic. In `--sink-ready-cut`,
the reader refused the read and flushed the posted receive before the
successor wrote. In `--issue-cut --successor-read-probe-cut`, a distinct
writer verified the exact bytes after the lost issuance reply and isolated
first read check. In `--write-cut --write-leader-cut`, the writer recovered
the committed receipt after the serving kernel was killed; cold readback
matched both blocks. The delegation proof and the pool-log unit and socket
suites passed. Physical RNICs were not exercised.

- Installed CLI SHA-256: `e53e14254cb876aecbca38da17dba3a9c1fd569329ae2baeee780b390ca90c98`.
- Installed carrier log SHA-256: `82141c0ca0cd7b08156ce907ce7545ad76d777fbf03ceedd4e0f8e29b706060a`.

**Taken — session nine (within #2719):** bind one aligned canonical block's
RDMA frame references to the exact live read grant and applied Pool root.
Only the selected block's references go to the sink over holder RPC; cold
payload must go over RDMA. The source must use the same verified references,
and the sink must not publish a partial block if recall, a mismatched frame,
or a failed transfer interrupts it. This slice does not change the stored
Pool format, voter provisioning, writer attachment, or ordinary ublk reads.

The Linux CLI wiring landed in `7fe959878`, with the private KVM/RXE runner
in `7dd235805`. The pre-publication smoke built the full CLI from `e27a7eb61`
(SHA-256 `014756e716f84ff21905798939170ab759e4badc87dd86eab4a2720c02142ab7`).
It wrote and flushed eight blocks, cut all three voter kernels, refused a
lone-voter attach, then recovered every byte via read-only ublk. The link saw
384 forward and 24 reverse RoCEv2 packets; reader and source both committed a
return. The runner was staged on sparse tmpfs with its space preflight adjusted
for eight blocks. This was not a release package, the 1,024-block gate, a
writer-initiated recall, or RNIC hardware qualification.

The integrated `--rxe-cut` smoke dropped 80 source-to-sink RoCEv2 datagrams
while leaving quorum and peer control live. An uncached ublk read refused
without bytes; the sink retired its device and socket and committed return.
The source retained its grant after an unexpected provider completion. An
enrolled writer then received explicit busy and gained neither a device nor
a socket. Same CLI SHA-256 as the healthy eight-block smoke. This does not
recover the retained grant or qualify physical RNIC DMA.

`block attach --cluster --handoff-timeout SECONDS` requests quorum recall;
ordinary try-attach is unchanged. On the full Cargo build based on `1122b15ce`
(CLI SHA-256 `9b37c3243188963fbc06482f2d4dc49e0284bebaf01157d3066956d73a6c83b3`),
the 64 MiB RXE smoke test used ten independent Linux boots. After recovery,
queue ticket 15 recalled both readers without manual signals. The source
returned at index 16 and the sink at 17; the successor verified all eight
old blocks, wrote and flushed nine blocks, reread them exactly and returned
at index 29. With only peer RoCEv2 cut, the source stayed pinned after the
sink returned: one writer refused immediately and another queued, timed
out and committed withdrawal without a device. Console archive SHA-256:
`90014c4da26c697335af114367cfbe859db387af60e7e6cecfc64824eb28c194`.
The focused Rocq checks passed; this is not the final packaged workload,
ambiguous issuance fault coverage or physical RNIC qualification.

Session nine exercised loss of a committed queued writer's reply on the
canonical Linux ublk carrier. With `--rxe-root --issue-cut --blocks 8
--member-mib 192`, the 64 MiB RXE run used eleven independent Linux
7.0.0-44-generic boots. Ticket 15 closed the two read grants; the source
returned at index 16 and the sink at 17. The private switch dropped five
reply packets on one leader connection. The stopped waiter had no device
and returned previously issued serial 4 at index 20. A distinct writer
verified all eight original blocks, wrote and flushed a ninth, verified
all nine and returned at index 32. The runner passed again after integration
with the warm-minority test. The focused `QueueRecall.v` checks passed.
Release Cargo CLI SHA-256:
`205158799d97ca3bea6f0ae8287b783a47658b3d3f9719cef909fe6bab74c115`.
Integrated-run console archive SHA-256:
`0a98de431c927ba6af6b600b69ae90cc1b980658df6de1d8dcd7a7529df69e9b`.
This qualifies reply loss for grant issuance, not ambiguous writes, a
packaged workload or physical RNICs.

A healthy ublk writer once reported an unconfirmed return with TLS EOF
after local drain. The underlying disconnect was not reproduced without an
injected fault. With `--return-cut`, stock `644d491d7` timed out after all
three initial return replies were lost. The fixed CLI kept the drained
permit across route retries, recovered the exact committed return at
index 12, and retired without reopening the device. A fresh writer reread
all eight blocks after restarting all voter kernels. The same candidate
also completed the uncut 1,024-block gate: write and flush 58.406 s,
pre-cut readback 10.462 s, and post-cut exact RXE readback 190.967 s, with
32,896 forward and 2,056 reverse RoCEv2 packets and separate returns at
indices 1028, 1032 and 1034. The `RecallWorker.v` and `ReleaseReceipt.v`
properties passed. This is a release Cargo build, not package qualification.
CLI SHA-256 `f1484321662d3db1dc95204d08aeb2496f9a0c972b1b214fdc7684b68263dc94`;
return-cut console archive `4c6704867760b92e2aeac58aec19c99db1cebd02181e512ce93d90f60d40a8c5`;
full RXE console archive `0b6dec38f5e825a1612c69baa994f375fe923fe4b49f51068e49f66f5010d3e6`.

The canonical `--write-cut` case (#2743) used the uninstrumented full CLI
from `857ee45b4`. The private switch lost eight reply packets on the second
4 KiB write; two data submissions total and one separate receipt query
served both writes and the final flush. The original managed ublk writer
read back both blocks and returned at index 6. After all three voter kernels
were killed and booted again, a fresh read-only ublk guest verified both
blocks over RXE (192 forward and 12 reverse RoCEv2 packets). This loses the
reply without killing the leader during the write; it does not repeat the
older in-flight leader-kill diagnostic on a packaged build. CLI SHA-256
`d649b65d44f50bffed3f9ff6e2c3c98aefdff94583c144a3913f6acc364459f9`;
console archive `5c5851a3b7369cece47a41ef994d7a71abf37dc8568a83535db091929472fbf9`.

The managed clustered block socket now starts its reply deadline after the
admitted ublk syscall completes. In the baseline leader-cut smoke test, the
post-election cold read completed in ublk, but the socket closed without
replying because the dead voter's timeout had spent the socket budget. The
Linux/RXE candidate (CLI SHA-256
`2659162ce7fbb82e920aabcce73aeff402b38f4fda77022c73f4edb93fef3fcf`)
kept the same device open across the elected voter's kernel cut. After the
surviving pair elected a leader, it fetched a previously unread 4 KiB block
with bidirectional RoCEv2, verified all eight blocks and returned both read
grants on that majority. Separate peer-cut, queued withdrawal and orderly
handoff runs passed on the same CLI. The leader-cut console archive SHA-256
is `e02d1bfba2bc0011ddb91dbcb5119dea7ea1f936917bfa7a4c6bc8fb9a7ec2cc`.
This covers reads after election, not availability during lost quorum or
physical RNICs.

The full RXE recovery run passed on `00069985b` using the tracked runner,
Linux `7.0.0-44-generic` and the CLI and seed built from the same commit.
The 64 MiB volume used three 1,536 MiB members. A Linux ublk writer flushed
and verified all 1,024 distinct 4 KiB blocks and returned at index 1028.
After all three voter kernels were killed, a lone voter refused attachment.
With quorum restored on the original members, a fresh read-only ublk guest
verified all 1,024 blocks, the final hole and the past-end error. The private
link carried 32,896 source-to-reader and 2,056 reverse RoCEv2 datagrams.
The reader and source returned at indices 1032 and 1034. CLI SHA-256:
`6c04f727148a7f7ea84210463de1352f93c8199b21904175711001743c81331f`;
console archive SHA-256:
`7d5294632bef311b2f9a073bcee81d30242a2473f5b043de5b37f60dd993f1d9`.
The backing files were on QA-host tmpfs with QEMU caching disabled. This
covers guest-kernel restart after a clean writer return, not host power loss,
an interrupted write, installed package, matched OpenZFS or physical RNICs.

Using the exact same CLI and seed, separate eight-block runs also passed
live cold read after elected-voter loss, orderly queued writer handoff, and
peer-only RoCEv2 cut with explicit busy and queued withdrawal. The peer cut
dropped 80 source datagrams; the reader returned, but the uncertain SEND
kept the source grant pinned. Fault console archive SHA-256:
`973f9d3ee931370b5e4c28ec40da35e0337212ecff56484876bac5f456ba3a2b`.

The same `00069985b` CLI passed the `--failed-drain` case. A separate Linux
opener outlived recall and the reader's 30-second stop budget. The frame
source returned at index 16, but the reader reported that openers prevented
`TRY_STOP_DEV` and did not return. Writer ticket 15 remained queued and
confirmed withdrawal without serving a socket or device. The guest closed
the test descriptor only after this refusal. Console archive SHA-256:
`6f0c410f6fc1485acf0a868b77dd99970dc1a38af0a94c8126b5282c068a2bb9`.
This verifies refusal, not recovery of the retained reader grant.

On the same `00069985b` CLI, the `--minority-read` case first read one block
over RXE, then killed both non-source voter kernels. The live reader's
next, uncached 4 KiB read returned EIO without bytes or new RoCEv2 traffic;
control packets still passed between reader and surviving voter. Neither
read grant returned on the minority. Console archive SHA-256:
`c6e0100293ea5497cb62f17ae3e957b0ff531a0f94e721fd928b0d229deed407`.
That run did not cover recovery of those grants or warm-cache reads.

The [warm minority case](../validation/clustered-ublk-cut/README.md) ran on
an uninstrumented full CLI built from `286a4461f` (SHA-256
`6d91c73e7cf48a1dea7c8300fbbfb97d7e2a9ed8c39090d7bc25233ed04069f0`).
Two of three Linux `7.0.0-44-generic` KVM runs passed. Each pass read eight
exact 4 KiB blocks twice on one managed read-only ublk attachment. The cold
sweeps took 6.480 and 3.399 s and exchanged 352 forward and 22 reverse
RoCEv2 datagrams each. The warm sweeps took 0.129 and 0.258 s and contacted
the voters without new RoCEv2 traffic. Cutting both non-source voters then
caused the last, cached block to refuse without payload or a committed
return. The other run stopped before reader attachment: the writer's
readback returned EIO after its flush. This is not a stable latency baseline,
grant recovery, packaged acceptance, or physical RNIC coverage.

An interrupted canonical witness lookup, or an interrupted pair lookup
before the first receive attempt, now fails the current block without
retiring the attachment. The next request obtains its own fresh witness.
Invalid results and failures after entering the receive path still stop the
reader and preserve the existing drain rules. Rocq checked
`interrupted_lookup_requires_no_receive` and `interrupted_lookup_cannot_publish`.
The [reader control cut](../validation/clustered-ublk-cut/README.md) closed
the previous build's managed socket without a status after a verified warm
read. On the changed build, two runs with working sets of eight and three
4 KiB blocks returned EIO without payload, then read the same block exactly
through the same attachment after restoring control. Both refused again
in minority; neither used RoCEv2 during the control outage or recovery.
A separate cold RXE cut still refused data, drained the reader, and refused
a competing writer while the source retained its grant. Some runs on both
builds failed earlier at writer readback or a cold reader request. This
change does not resolve those failures or establish an availability rate.

A member-fd syscall trace during three exact warm 4 KiB reads found no
new RoCEv2 traffic, but the responding voter issued 99 `pread64` calls
requesting 39,849 bytes. Each block caused 33 calls including a 4,224-byte
record tail. The other voters issued none on their member descriptors.
This measures user-space requests on Linux `7.0.0-44-generic`, not media
reads or parity. Voter console SHA-256:
`7767f971fc8427a085518012d23340fec4da88b2a8dbde5c3b8bd9d536979a41`.

Extending the 1 KiB raw read window to ordinary indexed records kept every
receipt observation and the existing verifier. On matched Cargo builds
from `7aca9430f`, the clustered trace of three warm reads fell from 99 to
69 calls, with the same 39,849 requested bytes; cached reads still refused
in minority. Eight local ublk reads fell from 240 to 176 calls with the
same 601,880 bytes. Both local devices refused damage to a live volume-map
record and read the exact bytes again after restoration. The candidate did
not land. In three longer alternating warm runs (2,048 direct 4 KiB reads
per job), median one-reader throughput fell from 432 to 410 IOPS and p95
rose from 5.0 to 7.4 ms. Origin plus clone went from 672 to 688 aggregate
IOPS, but the slower reader's median p95 rose from 7.4 to 9.2 ms. Guest CPU
steal and individual timings varied. Fewer calls did not establish a
representative consumer win; the receipt-only window remains in place.

The managed clustered block reader accepts `cache_frames` from 0 to 32
(default 32) for retained immutable payloads. A 4 KiB block uses two
frames. A zero limit serves verified private results without retaining
payload; neither policy changes voter or read-grant checks. The model checks
`retain_at_most_limit` and `zero_limit_retains_nothing`.

The managed peer reader currently makes private cache copies of each fetched
frame even when retention is disabled. A candidate deferred the copies until
the existing publication gate and FIFO admission. Ten focused cache tests
and the Rocq checks for refused and bounded copies passed. The candidate
served exact data and refused without a grant return in minority with two
frames on all three tested bases. Zero-frame tests completed on the first
base and once on matched builds at `eebaa6e21`: all three probes fetched
over RXE and the minority probe refused. Other candidate runs failed before
the minority cut, including one at writer readback, where this sink path is
not used. On matched builds at `297af7b4e`, neither of the two zero-frame
runs per build completed: the control failed at reader readiness and cold
readback, and the candidate failed at cold readback and the first probe
after a successful cold sweep. These runs do not establish a regression
or qualify the change. Leave the existing fill path in place until the
healthy cold reader is stable enough to validate zero-frame admission.

On Linux 7.0.0-44 with nested KVM, real managed ublk and RXE, the same
optimized CLI seeded and read three exact blocks. With two frames, probing
the last, first, then last block produced 0/0, 32/2, and 32/2 forward/reverse
RoCEv2 datagrams. With no retained frames, each probe produced 32/2. Every
probe still received voter control traffic. After cutting two voters, both
settings refused the same final block without payload or a grant return.
One run per setting passed the final runner; the preceding attempt in each
case failed earlier at writer readback. This is a per-attachment residency
limit, not a byte charge for transient buffers, a dataset or node quota,
remote-tier admission, or a performance or availability qualification.

The paired durable-write comparison on release build `afd3a1521` missed
the OpenZFS target. On QA Linux `7.0.0-44-generic`, a single client wrote
1,024 distinct 4 KiB blocks at queue depth one (`O_DIRECT|O_DSYNC`) on
fresh 64 MiB devices and finished with `fdatasync`. All six runs then read
back all 1,024 blocks byte-for-byte outside the timing. Each TideFS holder
also retired its ublk and committed its return. Both used disposable files
on the same guest ext4 backing: three authenticated loopback voters and
real ublk for TideFS, and a local three-way OpenZFS mirror with 4 KiB zvol
blocks, `sync=standard`, checksums on, compression off (module `2.4.1`).
This compares the same synchronous client workload, not equivalent failure
domains or independently placed physical media.

| Trial | TideFS MiB/s | TideFS p95 ms | OpenZFS MiB/s | OpenZFS p95 ms |
| --- | ---: | ---: | ---: | ---: |
| 1 | 0.035198 | 150.972 | 0.907069 | 8.556 |
| 2 | 0.030580 | 168.318 | 0.960857 | 8.198 |
| 3 | 0.043582 | 122.401 | 1.276727 | 5.813 |
| Median | 0.035198 | 150.972 | 0.960857 | 8.198 |

Median TideFS throughput was 27.3× lower and p95 was 18.4× higher. No run
overlapped the other system's range. The CLI was built with release Cargo,
not the default Nix package. CLI SHA-256:
`d2ffbf33ec83db28dfdac0e07757b9f2e430a98571bb27e5dd3afa1857d006c8`;
`matched-afd3a152-evidence.tar` SHA-256:
`409397a3f3c9df7fc7d86c7d39390e3803b9be562c1d716459980adc27624cc3`.
Rerun after canonical Pool/journal improvements without weakening any
acknowledgement or media ordering guarantee.

The matched rerun on release Cargo build `857ee45b4` included canonical
receipt flush reuse and used `cluster volume-seed` instead of a test seed
executable. The same host, ext4 backing, OpenZFS versions and QD1 workload
were used, with fresh 64 MiB devices and three 768 MiB members per trial.
All six runs verified all 1,024 blocks; all three TideFS holders returned
at index 1028. The OpenZFS performance gate still failed.

| Trial | TideFS MiB/s | TideFS p95 ms | OpenZFS MiB/s | OpenZFS p95 ms |
| --- | ---: | ---: | ---: | ---: |
| 1 | 0.050425 | 106.966 | 1.830474 | 3.086 |
| 2 | 0.046098 | 112.081 | 1.438534 | 5.020 |
| 3 | 0.042359 | 145.976 | 1.486460 | 5.095 |
| Median | 0.046098 | 112.081 | 1.486460 | 5.020 |

Median TideFS throughput was 32.2× lower and p95 was 22.3× higher. This
compares the two products in alternating trials, not the isolated effect
of the flush change against a contemporaneous TideFS baseline. CLI
SHA-256 `d649b65d44f50bffed3f9ff6e2c3c98aefdff94583c144a3913f6acc364459f9`;
evidence archive `b0eed045a117008a34f9ebaf84e2fa1995baaf21b9d9c25f9602f1bdc7d1c826`.

The [combined clustered ublk matrix](../validation/clustered-ublk-cut/README.md#qualify-one-package-across-the-matrix)
ran on release Cargo build `88ef4b00e`, with separate Linux `7.0.0-44-generic`
KVM guests. Nine of ten cases passed: the 1,024-block restart, leader loss,
cold and warm minority refusal (including recovery from loss of reader
control routes), peer-link loss and withdrawal, orderly handoff, retained
opener, lost return replies, and lost write reply without a second data
submission. The full run recovered every block over RXE (32,896 forward,
2,056 reverse RoCEv2 packets). The delegation Rocq checks passed on that
revision. This is not default-package, physical RNIC, or power-cut evidence.

`--issue-cut` failed after confirming the old unused serial's return at
index 20: the distinct successor attached, then got kernel EIO at sector
16440. This is a read error, not an observed byte mismatch. The same test
had already read all eight blocks over RXE. CLI SHA-256
`a2c43fcbf524160fa61ff4221f008e8fb46e995134895f0c6c5f528f8715181a`;
console archive `938e2a41d2057e98033da15a109193e386257a9cb594bb2627f25853f01fce00`.

**Taken — session nine (within #2735):** diagnose the successor's ublk
writer read EIO after issuance recovery. Observe the exact selected route
and server-side refusal without adding retries to the consumer or changing
Pool/journal apply, read-only peer fills, or the guest block carrier.

A diagnostics-only build of the same revision logged failures at the writer
read client and server boundaries. The full ordinary writer restart run
verified all 1,024 blocks on both sides of the restart. Eight of nine
issuance-cut reruns verified the distinct successor; the other failed
earlier, on the second cold RXE block (sector 16400), before any issuance
packet cut. The diagnostic did not catch the original writer-side failure
or identify the cause of the earlier RXE failure. Neither result clears
healthy acceptance.

A diagnostics-only rebuild of `8b9e0b456` logged read-check and applied-root
refusals, cold receive phases, and ublk user-copy errors. Nine serial
issuance-cut runs passed; none reproduced either EIO. No default timeout,
retry or publication rule changed. The previous failure remains open.

With the same diagnostics on `f9c1ae842`, the installed package passed the
warm read recheck and minority refusal, exact 1,024-block recovery over RXE,
and the 800-block lost-issuance row. The distinct successor verified the
original 800 blocks, wrote the next block and verified all 801. The run did
not reproduce the writer EIO or qualify a fix for it. Console archive
SHA-256 `430c21c5b9a2758655418786d439098cb80bb24b6a7744185b0abcb3893b765f`.

On the installed `8b9e0b456` binary, two 800-block issuance-cut runs
verified the original writer, cold RXE reader and distinct successor. A
third failed before the scheduled cut: Linux returned read EIO at sector
22512 (block 2814), and the socket closed without a reply. The private
switch recorded no forwarding errors and had forwarded 24,592 source
datagrams and 1,537 reverse RoCEv2 datagrams. This reproduces the cold
failure, not the successor-writer EIO. The failed disks were retained;
console archive SHA-256
`a8d4a3fc545486d59ae825c58f3758ff49ab3a47a30c68fc0b3fb13112fe4f88`.

**Taken — session nine (within #2719):** isolate the canonical frame
source's control failure before a peer SEND. Scope: source pair/witness
requests and voter control refusal, not Pool/journal apply, frame residency,
or the guest block carrier. Keep fresh quorum checks and never retry a
posted receive or SEND.

**Taken — session nine (within #2719):** trace the cold-read failure in
`96271eb87` before orderly handoff. The reader got Linux EIO at sector 0
while the source was waiting before SEND. Voter pair and witness lookups,
provider setup and the authenticated READY exchange need separate evidence.
Keep the same grant, timeout, publication and discard rules while isolating
the failure. The seven-case installed run passed six rows; orderly handoff
failed before the writer requested recall. Console archive SHA-256
`4031de5e1eb3d56954765501db6ad6186742ede0451f166bb7ce78f2275dafff`.
The original successor-writer read failure still lacks a correlated trace.
Both lost-issuance rows on this executable passed, including the injected
first quorum check failure on the successor's direct read.

**Not landed — session nine (within #2719):** four paced voter checks
within the existing deadline were not sufficient. Two diagnostics-only installed runs reproduced
an uncut pre-handoff EIO at block 2049, frame 4099. In the fully traced
run, voter 1 failed both checks for block witness round 120; follower
calls timed out at the 100 ms Raft interval, and neither the sink nor
the source posted for that frame. Other logs show simultaneous heartbeat
credit pressure. This locates the immediate refusal, not the underlying
packet or scheduling delay. Diagnostic console log SHA-256
`839b4c77156cf72c4a56774c4b0ebb3a441e54003e3263f8cbe3c3897a4f54bb`.
The candidate passed the same-leader check regression and four of nine
installed cases, including exact orderly handoff, the lost-issuance
successor probe, and both minority refusals. It failed two uncut writes,
source activation before the READY cut, and two reads after leader loss.
Do not treat passing rows as healthy acceptance. Installed log SHA-256
`c7400b06602f1928609c300da8c25039e7353b56ff6e7f3f44444ea179b6e1ff`.

**Not landed — session nine (within #2719/#2735):** a trial with longer
Raft heartbeat and election intervals still failed healthy I/O. The installed
candidate acknowledged all 1,024 writes on the 64 MiB volume, then failed at
sector 20048 during readback: the leader had only its own reply in both fresh
checks, and the other voters redirected to it. One clean RXE run failed its
first cold read at sector 0; a second handed back both readers and wrote
exact bytes. After a lost write reply and leader loss, receipt recovery and
flush succeeded; readback reached both survivors before either knew a leader.
The minority writer refused both I/Os and retired, but a kernel line split
its serial read marker, so the harness did not count that row or check the
restart. Live writer failover, the lost issuance, lost READY, minority reader,
retained opener, and peer partition rows passed. No claim of full recovery on
this build. Carrier log SHA-256
`25bc73ec9a180ae315ef64c7a29928767d879de6e27ca9359b8a08134569e337`;
failure details SHA-256
`f4fbb45007e52d71bcb623ef0be63963dc074b245eb6da746e94d8d1f1930bf4`.

**Taken — session nine (within #2735):** trace failed voter calls by
transport phase and correlate them with writer and cold-source read refusals
on the installed Linux carrier. Use a diagnostic build without any authority,
deadline, or retry changes. Does not cover witness member execution or the
separate writer-election wait. Include test-only observation of
unplanned switch drops and guest request/reply timing; leave injected cuts
and qualification checks unchanged.

The phase-only Linux build at `29706262a` passed both clean handoffs,
the live writer leader cut, and the 1,024-block restart case. Its
TLS-handshake timeouts occurred during restart; there was no failed healthy
read to correlate. Carrier log SHA-256
`939094c3c92cd043bbf10e48d115c45bcb4042f127fc0f16aa87146b7dff0481`.

Unmodified `8cf2bba87` passed ten of eleven installed rows, including lost
write and grant replies, lost RDMA READY, failed drain, minority read and
write, and peer partition. It wrote all 1,024 blocks in the full row, then
the writer's direct read failed at sector 21136 (byte 10821632) before
the restart. The leader (slot 1, holder round 3665) reported only itself
in its fresh check; both followers still reported slot 1 as leader. This
failure does not establish a transport phase or an election gap. Carrier
log SHA-256 `183cfaa66806bfa1a2d35f0bfb3108f92bf2fddec0faf7308a04acb412a467cd`;
correlated guest log SHA-256
`db0c621b887990ee78e8809cf283fb9636096cd82e3cace8c9836ed618ffe5c7`.

The same installed binary passed the live writer cut and 1,024-block
restart with switch tracing enabled. The writer read back all 1,024 blocks
before restart and a cold reader read them after all voter kernels restarted
(32,896 forward and 2,056 reverse RoCEv2 packets). Neither run had a switch
send error on its traced TCP ports. A pass cannot explain the earlier EIO;
the trace records switch socket sends, not delivery inside the guest.
Carrier log SHA-256
`efba447474a03489a0a4dea1aae3c6604a3990714c1ed3cebd3cd835b9ab8ffe`.

A separate diagnostic build on `5f0ae9a34` passed both rows, but TCP
metadata matched two reused AppendEntries calls (rounds 2278 and 2279) to
replies sent after the leader closed both streams on timeout. Both remote
kernels acknowledged the requests before that timeout. The more detailed
build on `be1ef13fa` hit a healthy write EIO at sector 16408; during the run
some durable journal calls took hundreds of milliseconds. Its live writer
row failed on sector 16400 after voter 3 became ready. Both fresh checks
failed on voter 3; voter 2 still named voter 3. The trace showed timeouts
on reused and new connections to voter 2, including TCP and TLS progress
without an authenticated reply before the call expired. It showed no
unplanned switch send error on those flows. The journal timings do not
establish that a journal operation caused that read refusal. Live-cut trace
and consoles SHA-256
`dec862e9e5d34fc4b17c650b7008fa8c058e78087884bd3a71298f9f6841e306`.

The voter transport now retains both streams after two concurrent empty
AppendEntries calls to the same peer complete. The socket regression fails
on the old implementation because a warmed lane opens a replacement
connection. It passes with the fix, still requiring a fresh authenticated
reply for each call and discarding incomplete replies. Peer and lane
admission limits and RPC deadlines are unchanged.

The installed build from `58da19e1f` plus this change passed ten of eleven
Linux rows. These include the 1,024-block writer readback and cold RXE
readback after restarting all three voter kernels, the live writer leader
cut, and the minority and retained-opener refusals. The successor row
failed its cold reader warmup at sector 16424 before the planned lost-grant
and fresh-check cuts. The old writer had written and read back all eight
blocks. The source reported an EOF before SEND; the existing message does
not distinguish pair lookup from the following block witness call. This
increment does not close that refusal or establish that stream reuse
explains all prior healthy writer EIOs. Carrier log SHA-256
`51cf05dd091c6bcc4180724dc053701aad1e36f67aac353f57f2c76799c337fd`;
failed row trace SHA-256
`0b5a31b08683f6d8423af620cec05829b889f7c5582a8ae0b885b7d5f8145fab`.

The installed cold-path diagnostic build passed the lost-grant successor
row, including the first missed majority check and exact successor I/O.
Its full row wrote and read back 1,024 blocks on the writer. After all three
voter kernels restarted, the cold reader failed on block 2937 with a TCP
reset and no reported witness or pair failure. The original trace did not
cover the RDMA frame control socket.

A second full run with the same installed binary and frame-control tracing
failed on cold block 2484. The source acknowledged the TCP ClientHello on
port 19203, with no server TLS bytes before the reset. Before closing, the
source looked up the pair at all three voters: voter 1 received the request
but returned insufficient quorum (`{1}`); voters 2 and 3 redirected to
voter 1. This refusal occurred before a peer receive or SEND. It was not a
witness or member read refusal. These failures do not establish the cause
of every earlier EIO. Trace and consoles SHA-256
`f77fd35a9757febbaf56617a5aeba8092ae6af0aa53094a75d984b4b5233893b`.

**Taken — session nine (within #2735):** trace the two failed fresh quorum
rounds that can precede a peer frame handshake. Separate peer RPC deadline
expiry from voter core and runtime delay; keep the applied read floor,
transport admission, and all recall/return rules unchanged. This does not
cover journal storage format or member I/O execution.

After the bounded-write patch, the uncut Linux writer completed all 1,024
writes but its readback failed at block 2175. The leader saw only itself on
the fresh check; both followers redirected to that leader. All 180,201
packets recorded by the switch were forwarded. This was before restart or
peer RDMA. Console and TCP archive SHA-256
`dc80f358648209e32c21640609bd0427ace67cea7cf3a205244fd8f7b29beb78`.

An admitted canonical block quorum check now retries an insufficient round
within the original two-second deadline. Rejection still stops the check.
The controlled comparison used three canonical voters and refused both
followers for two complete checks. The old implementation returned
`WouldBlock`; the new one completed a fresh third round on the same leader
and timed out when the leader was cut off. `QuorumCut.v` checks that the
last round must supply its own majority and applied floor before expiry.
The native comparison log SHA-256 is
`ac7ce10a1df74ac4bf6aa758c4eb4d8007455dcd7e91caa51b5e31ded28c698c`.

An independent replay with the installed default `tidefs/tidefs@0ddaf677`
passed the 8-block setup check and the [1,024-block all-voter cut](../validation/clustered-ublk-cut/README.md#read-the-recovered-volume-through-rxe)
on Linux `7.0.0-44-generic`. The original Linux ublk writer flushed and read
back all 1,024 distinct 4 KiB blocks before returning its grant. After all
three voter VMs were killed, a lone voter refused a fresh attachment without
creating a block device. With the three original media reopened, a fresh
ublk reader verified all blocks, the unwritten guard, and the volume bounds.
The switch observed 32,896 forward and 2,056 reverse RoCEv2 packets; the
reader and source completed grant return. This is not a hardware RNIC or
physical power test, a matched performance result, or a root cause for every
earlier intermittent EIO. Sustained run log SHA-256:
`15a09f95dd79b0e7f22be52ff33fb31f0a710e89d082c35f492cf113a5862ed7`.

The installed `c06d0443c` plus patch build (CLI SHA-256
`5860c708151d6278cfcdd1bc48fe804d8ecc936f1d5360f75736f6eea30b2388`)
passed nine separate-kernel Linux ublk cases. It wrote and verified 1,024
blocks on a 64 MiB volume and recovered all 1,024 after restarting all
three voter kernels, with 32,896 source and 2,056 reverse RoCEv2 packets
over RXE. It also passed the warm and successor read cuts, minority write
refusal, leader loss before a write reply, peer partition and withdrawal,
retained opener, orderly handoff, and loss of all first return replies.
The old build also passed the warm two-stream cut: only the controlled
comparison proves two failed checks. Console and TCP archive SHA-256
`80c1c1f6681f30767911cc190832042bc5324e751438289f8751a571257ca8ed`.
This verifies software RXE, not physical RNICs, and does not explain every
earlier uncut EIO.

The installed Linux package from `f11a6e9c7` passed all 17 clustered ublk
runs. The uncut canonical 64 MiB volume accepted and flushed all 1,024
blocks; the original writer verified every block, then a fresh reader
verified all 1,024 over software RXE after the three voter kernels were
restarted. The fault runs covered live writer and reader leader loss,
minority refusal, interrupted write routes, ambiguous write, grant issuance
and return, and peer partition with no payload fallback. An unsettled SEND
kept its grant and barred a competing writer; a retained reader opener
forced a queued writer to withdraw. Loss of READY produced a confirmed
receive flush before return. Recall between fragments returned no bytes
and the successor waited for drain and both grant returns. The focused
cluster-delegation Rocq checks also passed on `f11a6e9c7`.

CLI SHA-256 `caaabc26c4a40ec6474077f5f5338b5067e131473789f24619b4444adf0fdd2e`;
`block-integrated-evidence.tar.gz` SHA-256
`48a5b78bb0caae638a4966876aeefba1c46ed33fc540aa471c63bc5dc1fafff1`.
Reproduce with `validation/clustered-ublk-cut/README.md`. These were
separate Linux guest kernels on one host, not physical RNICs or a hardware
power-cut qualification. No performance comparison was run.

The same installed package passed the separate `--writer-handoff` check.
With a real Linux opener on the recalled writer, ticket 5 was waiting and
the successor had no block device. After the opener closed, the old
device retired and returned its grant at index 6. The separately enrolled
successor verified both old blocks, performed one write RPC, flushed the
third block, verified all three, and retired and returned at index 10.
The first attempt ended in the runner before sending the opener command
because the new guest modes lacked serial input. The verified runner fixes
that harness error; no product binary change or I/O retry was involved.
`block-live-handoff-v2-evidence.tar.gz` SHA-256
`2d3075dbaacd799bd71e5c8fca5ad41893c3f3f8f3a312db0da09cacb75b52f0`.

The canonical Linux ublk and clustered guest writers now share the bounded
saved-write path. The old Linux writer returned EIO after all three initial
write handshakes were withheld. The candidate kept the same attachment,
finished and verified both writes, then returned its grant; a new reader
verified both blocks over RXE after all three voter kernels restarted. In
the separate lost-acknowledgment case it completed two write submissions
with one receipt query and no resend. In minority, both direct read and
write returned EIO, the local device retired without a grant return, and
the restarted majority refused a distinct writer as busy.

These are installed results from `3d52caabd` plus the bounded-write patch
(`149c80712868716217b45358f70c35341384173e25a60232b9e5cff847fd0679`);
CLI SHA-256 `9f1631d6f08e4bf1a91f3705acd8fecda6677fa51a556451b7bc9d3714746987`.
Route-cut evidence SHA-256
`974e84988938e78b4b1b59b08c4e112a1d095ed0f3ed7f30730e3af0d52be0ac`;
lost acknowledgment and minority evidence SHA-256
`65a1c8bb8820dc15e9fa4419374300aab7d0b36d9e3ea336da2d9db1296ca183`.
`DeviceDrain.v` checks that retry uses only the pending operand and that
recall blocks a resend. This does not explain every earlier uncut error or
qualify physical RDMA.

The lone-voter check no longer requires the final route to time out. It
requires the switch to forward an acquisition handshake and the client's
half-close to the sole live voter, and the CLI must refuse without serving
or leaving a device. The separate competing writer still needs `Busy`.
The installed election-wait build passed both checks: two writes, one
receipt query after the write reply and leader were cut, exact readback
before and after all-voter restart, and a distinct writer refused after
minority teardown. This validates the runner, not the election-wait change
as a whole. Carrier log SHA-256
`68dcc26f5062f85134ff06dc6dad22716d6e48ace61b43604010f0dd9598b52f`.

The minority-writer carrier now reports the direct read refusal after the
writer exits. The consumer still requires Linux `EIO` and an unchanged read
buffer; the switch still requires correlated voter and holder logs. The
repeat with the same timing binary passed: the write was refused, the local
device retired without returning the grant, and the restarted majority
refused the competing writer. That row does not read data after restart.
Carrier log SHA-256
`7ec1697c6e4736c07292e547c51a04e5667624525c3f8d73c0d43b54e846b770`.

**Taken — session nine (within #2719):** keep an admitted block-writer
read alive through a short election after recovery of a lost write reply.
The installed timing candidate recovered both writes and flushed; the first
read then reached both survivors before either knew a leader and no bytes
were returned. Limit the change to writer-read authority and its tests.
Keep the exact grant/root and local pin, demand a fresh majority before
reading, and preserve the caller deadline, receipt and RDMA paths.

The first installed election-wait build passed three of six rows. The
lost-write row read back both exact writes and returned the grant, then
hit the unrelated lone-voter check described above. The live-writer row
lost a fresh check after the successor was ready. The lost-grant row
never reached its injected successor check because the source grant timed
out. No timing or election-wait code was landed on this evidence. Guest
log SHA-256 `bc85cde6d599c2d4de52bc54fc7745f9af0bde5cc893a68b3cb66d9c40ac20a9`.

The controlled socket test recovered an exact committed receipt on a
survivor, held its election, then let that same voter gain a fresh majority.
The baseline closed the admitted read during the hold; the candidate kept
it pending and returned exact bytes, without reopening or resubmitting the
read. On Linux ublk the revised candidate passed only two of six rows. It
still failed reads with a known leader (second block after leader cut and
sector 17320 in the full row), cold reader recovery after reconnect, and
the distinct writer's committed `Busy` check after the minority write
(EOF instead of the expected decision). It did not attach the competing
writer. Keep the candidate off `master`; the socket result isolates an
election gap but does not explain failure with an already elected leader.
Carrier log SHA-256
`b1ea6cd88dc67c7a66b053e6d39e713eeae16a1118153d471603e0f608553fb4`.

The clustered ublk handoff and lost-issuance rows now verify the old
range, write and flush only the new block, then verify the entire range
and require a clean return. The switch requires exactly one successor
write connection. On the installed `8b9e0b456` binary, the 800-block
lost-issuance run completed within the existing deadline: the successor
verified all 800 old blocks, wrote one new block and verified all 801.
The previous runner had timed out during readback after 801 writes. Two
short rows failed before handoff: one got EIO reading the last-block hole,
and the other lost its reader device before the geometry check, following
kernel read errors. Neither failure is cleared by the long run. Console
archive SHA-256
`cd60163a8c14f38ed0809ee3534b3a34653813efbd14ee4ad0bf03975c210752`.

A diagnostics-only build completed three 800-block issuance-cut runs and
failed on the fourth before the cut: the source logged a quorum-control
TLS EOF before SEND; the sink received EOF before posting the first half
of block 2435 and Linux reported EIO at sector 19480. The switch logged
no forwarding errors. The source currently reports the same error for
pair and block-witness lookups, so this does not distinguish the two or
explain the original writer EIO. Console archive SHA-256
`7a9196f88c0755c01b916edbb5d19bf3e011ebca83428d8b521ffa9e326ff767`.

A second diagnostics-only build of `8b9e0b456` ran four 1,024-block
cold-read rows without an issuance cut. Three recovered every block; the
fourth got Linux EIO at sector 22480 (block 2810). This time the sink's
next pair lookup failed after it had already attempted the first fragment.
Voter 1 reported `QuorumNotEnough` with only itself confirming that check;
voters 2 and 3 deferred to voter 1. All three kernels were still running.
The switch reported no forwarding errors. This identifies a failed
fresh-majority check, not why the voter confirmations failed, and not the
cause of the earlier source-side EOF. Console archive SHA-256
`68abe556553ff952dd8ece7387a3fdd19ff831f77f294a38fa42a5610e9075c0`.

An interrupted sink pair lookup after a completed fragment now refuses the
block without retiring the canonical ublk reader. With `--fragment-control-cut`,
the switch delivered one frame and blocked the next pair lookup to all three
voters. The installed `5cb39a769` reader shut down after Linux EIO. The default
package built from `27c619c13` plus the sink fix returned EIO without payload,
then fetched both fragments for a new exact read on the same attachment.
It verified all eight committed blocks after restarting all voter kernels,
and both readers returned through quorum. Uncertain receives still stop the
reader. This cut does not explain the earlier source-side EOF or writer EIO.
Runner log SHA-256 `cd50f51305eb75f01c9aa267fd0e43259f6a0dac17d78c9a18225e1b5338081f`.

`4d332f46b` landed the shared voter recheck. The clean default Nix install
at test pin `5cb39a769` (same recheck patch before rebase; CLI SHA-256
`9a095c147ac79cf301a306f74d694fcd556765e7f4160f4081d7ad7e4d526364`)
passed the flow-scoped fault: six dropped response packets from one peer
and four from the other, one holder call, exact cached bytes and no new
RoCEv2 payload. It refused the same cached block after two voter kernels
were killed. The same package wrote and verified all 1,024 blocks and
recovered them over RXE after all three voter kernels were killed and
restarted on the same disks. Console archive for those two rows SHA-256
`ba9c0d0f1b065e6f5d0116183a3ff322048b3c217501e52d1d9b0f36f4d94608`.
This closes the injected single-round fault, not the unexplained healthy
writer EIO, matched OpenZFS gate, or physical RNIC qualification.

The full 13-row matrix then passed on that same `5cb39a769` executable.
It includes minority read and write refusal, elected voter loss, recovery
from dropped reader control routes, RDMA partition and writer withdrawal,
orderly handoff and failed drain with an external opener, and lost issuance,
return and write replies. Both write-reply rows recorded exactly two data
submissions and one receipt query; one killed the elected kernel. The
1,024-block row read exact in 173.113 seconds after the restart, with
32,896 forward and 2,056 reverse RoCEv2 packets. Matrix console archive
SHA-256 `810247b0e88189909f4a5d0bd24fe305eb288879a9af2130aa76fe2a7fbfef2a`.

On the identical executable the tracked matched comparison verified all
1,024 blocks in all six trials. TideFS median throughput was 0.044815 MiB/s
and median trial p95 was 130.022 ms; the local three-way OpenZFS mirror
reached 1.404708 MiB/s and 5.157 ms. This fails the performance gate on
both measures. It compares three authenticated loopback voters and ublk
with a local zvol on the same ext4-backed host, not equivalent physical
failure domains. Comparison log SHA-256
`eda8cde34414a4f8a0826c78dc533b4233a2c7e3b021e0a892399a29e1981a05`.

A third diagnostics-only build of `8b9e0b456` passed three eight-block
lost-issuance rows and three 1,024-block all-voter restart rows. Per-peer
heartbeat admission sometimes refused on one lane while cold reads still
succeeded. With one provision and all-voter restart, the same diagnostic
binary then completed 32 exact 128-block sweeps on one live reader, with
bidirectional RoCEv2 on every sweep and committed returns from both readers.
Neither run reproduced the EIO or identifies the cause of the failed
confirmation above. Console archives: six rows
`4d1f9a168e8e398642a4f6902d68946570209ef59d7b502d8e3a1dbe2b8e45a5`;
repeated sweeps
`dc9bd25832b87fc363c3f7df068169350180c9bbde4d7bc4541fa0ea990ca51c`.

The installed `8b9e0b456` binary also passed the counted orderly handoff
at 8 and 800 blocks. At 800, the old reader verified every block over
RXE, both read grants returned, and the distinct writer verified all old
blocks, submitted one new write, flushed, verified all 801 and returned.
Console archive `0f5cd5400570953b8105d989db96c2746f22014f697ffc90b82e4548bf48079d`.

In the `--read-probe-cut` A/B test on the same baseline, the switch
dropped four response packets from each follower on one TCP flow per
peer. The original CLI tried all three holder routes and returned Linux
EIO on cached block 2056. With the bounded voter recheck, the read
returned exact bytes through one holder call to the original leader,
on the original ublk attachment and with no new RoCEv2 packets; killing
two voter kernels still forced refusal on the same block. The test stops
before drawing any conclusion about the cause of the earlier uncut EIO.
The focused Rust quorum tests forced both probes in the first check to
fail and confirmed same-term recovery and sustained minority refusal.
`QuorumCut.v` checks that the result needs one fresh quorum and its own
applied floor inside the shared deadline, and cannot use a rejected check.
With the earlier time-window filter both binaries returned EIO; that run
does not isolate one failed check. A/B runner log SHA-256
`7242d354facc6da4a1d5f5633315bb8779bac5dc53463894f9e1e6d2993706a8`;
baseline and candidate console archives
`569a1a82a1b3c5d8d208eb2df6ac88bce61a01e2494fbf9bab4643cb347b4437` and
`31e6fa6a2b31e011f3803e5edaebc4bfe574faf24af761da90b970f644c8e535`.

The default Nix package from `8b9e0b4567f04b9c1ef2e27a091a9b9f1173dcd6`
passed all ten rows of the clustered ublk matrix in one serial run on
Linux `7.0.0-44-generic` KVM guests. The runner at `1347ff46e` staged the
package's RXE provider and configuration without replacing the executable.
On the 64 MiB volume, the original writer verified 1,024 acknowledged 4 KiB
blocks. All three live voter kernels were then killed. After the lone-voter
refusal and full restart on the original media, a fresh ublk reader verified
all 1,024 blocks over RXE (32,896 forward and 2,056 reverse RoCEv2 packets).
The lost-write-reply case recorded two data submissions total (guard and
target) and one receipt lookup; both blocks matched after restart. A real
retained opener blocked handoff, and after the separate RoCEv2 partition a
competing writer was refused while the source still retained its grant.

CLI SHA-256 `70684421996b0d5c563b8695a663943c6e8798b2b0202eab01ce44efe9540cb8`;
console archive `cf9fff6e4bef8e3916db90271e41689424b4e589082bf65ff3447251a5963ebf`.
The delegation Rocq checks passed on the same package source. This run does
not explain the earlier healthy EIO, establish OpenZFS parity, or qualify
physical RNICs.

On the same installed binary, `--write-cut --write-leader-cut` killed
voter 1 at the first response payload of the second write, before the
switch forwarded it. Surviving voter 2 confirmed a majority. The original
ublk writer flushed, read both blocks and returned: two write submissions
total and one receipt lookup. After killing the survivors and reopening
all three media, a fresh ublk reader verified both blocks over RXE. The
reply-only control passed as well. This cuts the leader after the write
committed, not during persistence. The delegation Rocq checks passed;
console archive SHA-256
`eff1f2578eb81969c0c3081fd691ab8276cc8e25e85205febc1408ba0981bba8`.

On that same installed CLI, `--minority-write` isolated two live voters
after a guard write, flush and exact readback. The reachable voter received
the next write, Linux `pwrite` failed with `EIO`, and the CLI retired its
device and socket without returning the unsettled grant. After all three
voter kernels restarted on the same disks, a fresh majority reported busy
to the distinct writer without creating a device. The separate lost-reply
leader-cut control still verified both blocks over RXE after the restart
with two submissions and one receipt lookup. The focused delegation checks
passed (`QuorumCut.v` and `DeviceDrain.v`); the minority case does not
inspect a write interrupted within a media append. Console archive SHA-256
`377f279f399b35b153a79f4d47e9c3cb463d2b353f43b0dcd146ef70096c03f7`.

The same installed CLI missed the matched OpenZFS gate. Both paths used
Linux `7.0.0-44-generic`, fresh 64 MiB volumes on three ext4-backed member
files, and the same 1,024 shuffled 4 KiB direct synchronous writes at queue
depth one followed by a timed sync and exact readback. TideFS used a real
ublk device and three TLS loopback voters; OpenZFS used a local three-way
mirror zvol (userspace 2.2.2, kernel module 2.4.1). All six runs verified
all 1,024 blocks.

| Trial | TideFS MiB/s | TideFS p95 ms | OpenZFS MiB/s | OpenZFS p95 ms |
| --- | ---: | ---: | ---: | ---: |
| 1 | 0.050351 | 103.232 | 1.567890 | 5.043 |
| 2 | 0.052346 | 106.321 | 1.802938 | 4.209 |
| 3 | 0.062271 | 81.655 | 2.112825 | 2.884 |

Median throughput was 34.4× lower and median p95 was 24.5× higher on
TideFS. This is a package baseline, not a comparison of individual patch
effects. Run log SHA-256
`41c39020d5d379e6c5946468a9f6e30da719c6f2fa433b3aa43ed3c9b755d92f`.

The [matched zvol runner](../validation/clustered-ublk-cut/README.md#compare-durable-writes-against-an-openzfs-zvol)
reproduces the comparison from the pinned installed CLI. All six trials
again verified 1,024 blocks each. Median TideFS throughput and p95 were
0.066134 MiB/s and 84.916 ms versus OpenZFS at 1.869040 MiB/s and 3.887 ms.
The gate still fails. Rerun log SHA-256
`ac0ba8bf017f008bf6d1114e1d1fd9f6fd56a6f36de041d630dc4300026a5e82`.

`cluster volume-seed` now reports the exact committed root, Pool and dataset
IDs, and capacity of an exported, complete, unbound Pool volume. It reads
and verifies the volume without binding it. The machine-cut gate now uses
only the CLI for provisioning; the test-only seed executable is gone. On
the Linux 7.0.0-44 KVM candidate (CLI SHA-256
`ab5857c59afe23920e02d890d210e6bf3e2bd0e14b9812c3c46b8efc45fe8ca3`), the
three CLI-provisioned voters served a 64 MiB volume. A real ublk writer
acknowledged and verified 1,024 distinct 4 KiB blocks, then returned its
grant at index 1028. All three running voter kernels were killed. One
restarted voter alone refused a writer; after the full roster reopened its
original media, a fresh ublk reader recovered every block over RXE (32,896
source-to-reader and 2,056 reverse RoCEv2 packets). Reader and source
returned separately at indices 1032 and 1034. A separate seed inspection
left the member hash unchanged and refused a wrong Pool name and missing
volume. Console archive SHA-256:
`30c8512126b555582536e6de09ddac9497f4b6f1bdbb1a21aa27a251a6d34679`.
This was a release Cargo build, not a package, physical power cut, or RNIC
qualification. See [the reproduction](../validation/clustered-ublk-cut/README.md).

### Unreleased cutover and removal of unused paths

Full cutover is the standing repository rule: switch every active caller and
remove the superseded path in the same change. See the
[Unreleased Authority Policy](UNRELEASED_AUTHORITY_POLICY.md#core-rule).

TODO (parked): Remove the unused hash-partitioned B+tree wrapper left by the
retired namespace package. Keep the shared tree and on-disk formats.

Removed the unused cache-core userspace prefetch prototype. Pool reads,
kernel readahead, and cache budget categories are unchanged.

Removed the unused directory-listing cache from `tidefs-cache-core`.
Directory iteration and cache budget categories are unchanged.

Removed the unused scrub repair scheduler and its direct durability-layout
dependency. Existing repair admission and execution are unchanged.

Removed the unused scrub token-bucket limiter. Scheduler budgets and cursor
behavior are unchanged.

Removed the unused scrub corruption collector. The scrub worker and durable
suspect log are unchanged.

Removed the unused membership seed-discovery helper. Configured peer
connections and the join flow are unchanged.

Removed the unused multi-hop transport routing table. Direct peer-session
routing and dispatch are unchanged.

Removed the unused object-to-chunk send-stream writer. The wire format,
object framer, and transfer paths are unchanged.

Removed the unused `SegmentCleaner` planning wrapper. The cleaner service,
driver, and liveness queue format are unchanged.

- TODO: Investigate the existing `segment_store_free_segment` test failure on
  Linux. Its directory-backed fixture reports 65,536 free segments after the
  free operation instead of 65,537. The same assertion failed before and
  after removal of the unused wrapper.

Removed the unused segment cleaner ledger codec. The cleanup queue, its
recovery, and receipt-bound reclaim are unchanged.

Removed the unused segment cleaner pressure model. The design thresholds
remain documented, and current reclaim behavior is unchanged.

Removed the unused liveness scanner from `tidefs-segment-cleaner`. The
cleaner's selection and reclaim paths are unchanged.

Removed the unused segment cleaner candidate list and its direct dependencies.
The receipt-bound snapshot pin check is unchanged.

Removed the unused segment cleaner victim selector. The driver's selector
and receipt-bound reclaim path are unchanged.

Removed the unused post-heal placement model from `tidefs-partition-runtime`.
Healing and placement convergence paths are unchanged.

Removed the unused transport reorder buffer. The receive loop, flow control,
and session framing are unchanged.

Removed the unused transport vectored-write helper. The send drainer,
queue ordering, and backpressure are unchanged.

Removed the unused transport dedup filter. Live session replay checks and
dispatch paths are unchanged.

Removed the unused fio CRC32C wrapper from `tidefs-validation`. Registered
fio runners and job files are unchanged.

Removed the unused GitHub issue triage module from `tidefs-validation`.
Validation results and failure reporting are unchanged.

Removed the unused `QuorumOutcome` type from `tidefs-witness-set`. The
membership epoch result type is unchanged.

Removed the unused witness quorum advisory module. The acknowledgment
quorum and receipt verification are unchanged.

Removed the unused frame scheduler from `tidefs-tdma-scheduler`. The slot
allocators and transport gate are unchanged.

Removed the broken standalone Kbuild setup script. The documented direct
Kbuild workflow and the `k7-kbuild-toolchain` Nix app remain available.

Removed the stale witness convergence patch file. The current witness tests
and patch provenance coverage are unchanged.

Removed the unused directory-backed segment scanner from `tidefs-pool-scan`.
Device discovery, label scanning, Pool import, and mounted scrub are unchanged.

Removed the unused block adapter range validator. The ublk control runtime
still performs its own range validation and completion handling.

Removed the unused membership failure escalation prototype. The active
failure detector and eviction path are unchanged.

Removed the unused dataset lifecycle voting prototype. Lifecycle transitions,
mount protections, and the destroy worker are unchanged.

Removed the unused chunk-shipper dispatch, flow control, and orchestration
model. Kept ticket and receipt handling, session pairing, and all stream
loopback tests.

Removed the unused in-memory epoch log and its private snapshot helpers.
Roster persistence and the transition journal are unchanged.

Removed the unused ublk descriptor handler from the daemon. The live queue,
dispatch, and durability paths are unchanged.

Removed the unused transport delivery-confirmation prototype. Session
acknowledgments, framing, and close receipts are unchanged.

Removed the unused replica-health polling task and its Tokio dependency.
The tracker's staleness checks and health transitions are unchanged.

Removed the unused score-based liveness tracker from `tidefs-membership-live`.
Heartbeat handling and the active failure detector are unchanged.

Removed the unused liveness-to-epoch dispatcher from `tidefs-membership-live`.
The live liveness tracking, epoch coordination, and eviction paths are unchanged.

Removed the mock-only liveness tracker from `tidefs-replica-health`.
Authenticated probes, quorum checks, and repair-evidence tests are unchanged.

Removed the unused peer-health scorer from `tidefs-membership-live`.
The live peer tracker and membership decisions are unchanged.

Removed the test-only excess-retirement helper from placement runtime.
Excess detection and receipt-backed cleanup are unchanged.

Removed the unused chunk-shipper framing prototype. The aggregate digest and
active transfer paths are unchanged.

Removed the test-only Pool label writer from `tidefs-local-filesystem`.
The CLI still uses `PoolCreator`, and the label format is unchanged.

Removed the unused stream multiplexer from `tidefs-transport`. The channel
layer and active wire framing are unchanged.

Removed the mock-only shard dispatcher from `tidefs-placement-runtime`.
The separate placement dispatch path is unchanged.

Removed the unused bandwidth throttle from `tidefs-placement-runtime`.
Placement budgets and recovery throttles are unchanged.

Removed the test-only reservation counter wrappers from `tidefs-space-accounting`.
The tests now use the underlying accounting operations. Mounted reservations
are unchanged.

Removed the unused root-dataset scrub wrappers. Active scrub still takes the
dataset keyspace explicitly.

Removed the unused engine type parameter from `ConnectionManager`.
Connection lifecycle and membership teardown are unchanged.

Removed the test-only path dispatch for local filesystem xattrs. The tests
now exercise inode dispatch. The public path APIs are unchanged.

Removed the unused `tidefs-intent-log` segment trimming planner. The mounted
commit and intent retirement paths are unchanged.

Removed the unused `tidefs-intent-log` replication bridge and its optional
transport dependency. Active replication and intent replay are unchanged.

Removed the unused directory-segment compactor from `tidefs-intent-log`.
Replay, checkpoints, and trimming are unchanged.

The standalone intent-log `kernel-io` build now passes with and without the
default features. The reader and writer import the test-only type in tests.

Removed the obsolete loopback integrity envelope and its tests. Live message
framing and authentication are unchanged.

Removed the unused reclaim threshold and cooldown settings. The batch-size
limit and compaction policy are unchanged.

Removed the retired reclaim scheduler and the unreachable compaction branch
from directory-backed segment rotation. Space-pressure reporting, reclaim
planning, and receipt-bound reclaim are unchanged.

Removed the unused compaction liveness setting. Compaction admission still
uses the explicit write-amplification cap.

Removed the unused block relocation prototype from `tidefs-segment-cleaner`.
The compaction handoff and receipt-bound reclaim paths are unchanged.

Removed the unused reconnect wrapper from transport keepalive. The reconnect
state machine and its integration tests are unchanged.

Removed the no-op TDMA grant validator. The ring still checks the epoch and
slot holder; the separate slot integrity verifier is unchanged.

Removed the unused `DegradedReadResolver` from `tidefs-quorum-write-runtime`.
The coordinator still uses `DegradedReadProtocol`.

Removed the unused `PoolAddVdev` prototype and its tests from `tidefs-pool-scan`.
Pool device management and label handling were unchanged by that removal.
See the sealed label checksum fix above for the separate test failure.

Removed the test-only ungated reclaim drain. Batching and free-error tests now
exercise the gated drain. Production reclaim entry points are unchanged.

Removed the unused kernel mount helper that returned a zero-filled root
anchor without validating the superblock. Active mount validation is unchanged.

Removed unused snapshot message helpers and request decoding from
`tidefsctl`. The snapshot push client still handles acknowledgement and
error replies; the storage-node protocol implementation is unchanged.

Removed the local filesystem checksum wrapper and its unused alternate
implementation. Content reads and scrub use the same object-store checksum
directly; the checksum format and verification rules did not change.

Removed the obsolete FUSE fio package definitions. The supported development
entry point is `nix run .#fuse-fio-benchmark`, which runs QEMU outside the
build sandbox.

Removed four unregistered VM runners for readdir pagination, kernel crash
recovery, pool-device fixture setup, and ublk crash recovery, plus the guest
script used only by the removed kernel crash runner. The registered flake and
CI runners are unchanged.

| Origin | Carry-forward work |
| --- | --- |
| #2709 | Documented the standing full-cutover rule. Each affected product change must still verify its active callers and remove its superseded path. |
| #2768 | Removed detached Rust modules and stale reclaim source checks, including the unbuilt inode-attribute test file and the unused block-kmod Cargo stub and feature. The active property tests and Kbuild entry point remain. |
| #2769 | Remove test-only statfs projection from the block allocator |
| #2773 | Delete the unstarted local filesystem writeback worker |
| #2774 | Removed the retired Forgejo aliases and the remaining GitHub issue-based worktree validators from xtask. The release-evidence checks remain. |
| #2778 | Remove the detached DataCleaner reclaim prototype |
| #2779 | Remove no-op legacy segment drain from local object store |

## Candidate code from closed pull requests

Keep the original branches. For each candidate, compare its head to `master`
and port only still-needed changes. Run the relevant carrier checks above.
Two candidates already have implementations on `master`: #2763 (buffered
truncate and regrow, head `e2654f8e67a5d1722f9a83c4ff5caf9362a86f94`) and
#2765 (immutable root batching, head `5eb9ad171ff0388fe52f823f9d6a26c46f3085b2`).
The #2760 and #2755 rows record their carrier checks; neither pull request
was merged.

| Origin | Candidate | Head commit |
| --- | --- | --- |
| #2645 | local-fs: batch prepublication content receipts | `4c01859960030f83c7e0e64695acaac6fcba5878` |
| #2648 | validation: fail closed mounted crash recovery setup | `3a7a7d99d1616a1704bf938cbd29b3ef52324ce3` |
| #2649 | fuse: dispatch mounted tmpfile requests | `39bb2ded53ba20f9c4f6608c41e9ac704d515675` |
| #2651 | local-fs: restore commit-group rollback state | `0f7aeca5d5c8a917c359036b2d4adca0e1b56c5e` |
| #2653 | live-owner: keep pool status truthful after admin online | `7fa5afb482096dec08fc838f4da566655b45416e` |
| #2655 | WIP rebuild: ignore detached predecessor fallback | `0de58ad35cfebe8e7b3e2f8a4ce2f074dfde1f00` |
| #2781 | Remove allocator-only statfs projection | `2b99379ed41ec16821f4c4e81c959830f3d73e69` |
| #2782 | Delete the unstarted local filesystem writeback worker | `01a2d3726e09aec1784e8f06ce51ea1122d2528f` |
| #2783 | Remove retired Forgejo command aliases from xtask | `8fff79425cc3a0ef516548526f2047058840c486` |
| #2784 | Remove the detached DataCleaner reclaim prototype | `1c681dc5460a2089553941148454091f66ac108d` |
| #2785 | Remove detached Rust modules and stale reclaim source checks | `f84e32a05bd66c19adfd39133427514166d6203a` |
