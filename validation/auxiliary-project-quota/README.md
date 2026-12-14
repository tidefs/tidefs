# Kernel project limits on canonical auxiliary packs

Run only in a disposable Linux guest with ublk, loop devices, and ext4
project quotas. The test requires root with `CAP_SYS_RESOURCE`,
`unshare`, `mkfs.ext4`, `chattr`, a C compiler, and Python 3. Use a new
scratch path on admitted local backing and a pinned `tidefsctl` binary:

```sh
TIDEFS_TEST_ISOLATED_UBLK=1 unshare --mount --propagation private \
  sh validation/auxiliary-project-quota/run.sh \
  /absolute/path/to/tidefsctl /absolute/path/to/new-scratch
```

The runner creates a private ext4 loop image for two auxiliary pack
directories. The authoritative members live outside that image. Each
directory has its own project ID and hard limit. The runner checks that
the TideFS process leader still has `CAP_SYS_RESOURCE`. The worker, not
the launcher or device owner, must give up its quota override.
It unmounts the loop image on exit; the scratch files and logs remain.

The first directory's 16 KiB ceiling covers one 12 KiB pack plus the
directory block, but not a replacement while the first pack remains.
On quota refusal the worker withdraws its stale installed copy and leaves
the refused view uncached. Holding that old pack open keeps the project
charged at 16 KiB after unlink. Closing it lowers the charge to 4 KiB;
the same committed root installs at the same limit without a new write
or reattachment.
The second directory can refresh its pack on the same filesystem.
Holding its retired pack open keeps the project's charge at 28 KiB
after unlink; closing that descriptor lowers it to 16 KiB. Both devices
return exact direct reads while attached and after independent read-only
reopen. The first worker reports `EDQUOT` on clean detach, not an error
from the authoritative write path.

The runner then kills a follow owner while its direct descriptor is open
and its verified pack fills the project. A fresh device must serve the
member's data with zero pack hits, leave the old pack's inode and bytes
unchanged, and report `EDQUOT` without crediting a retirement. The other
attachment stays live and refreshes on its original device. Both members
must reopen with the latest exact data. This is a process kill, not a
power cut or a filesystem remount.

This verifies an external allocation boundary on one ext4 configuration.
It does not configure or attest quotas inside TideFS, measure the effect
of a saturated shared device, or qualify physical NVMe.

## Commit during quota refusal

Append `race` to the same `run.sh` command to select the focused test.
The shim lets the kernel reject the first allocation against the 16 KiB
project limit, then holds the actual `EDQUOT` before it returns to the pack
worker. The test publishes a successor through the same ublk descriptor
and releases the worker. The sibling, on the same ext4 filesystem, must
keep reading from the same pack and must not report a quota bypass.

On Linux `7.0.0-44-generic`, optimized CLI `81d98c15c` reported two quota
bypasses and did not install the successor. With `3193ca83b`, the worker
reported one bypass, retired its stale pack, and installed the successor
without raising the limit or reattaching. Both arms committed the same
two roots and reopened both authoritative members with exact bytes. This
checks a specific ownership race under external kernel quotas, not shared
device throughput or native TideFS accounting.

The worker now requires the refusal to match the current root before it
withdraws a placement. In this overwrite case, the next attempt also
receives `EDQUOT`, this time on the current root, before retiring the
changed pack and installing its replacement under the same limit.

## Keep the first verified pack under quota pressure

Run the same `run.sh` command with `first-prefix`. The cold attachment
starts with two committed ranges and a 16 KiB ext4 project quota: 4 KiB
for the directory and 12 KiB for one pack. The second pack hits real
`EDQUOT`. The first pack must keep serving direct reads, and reads of the
uncached range must return exact member bytes. After the test raises the
limit to 28 KiB, both packs must serve reads on the original device, with
the first pack still on its original inode. The sibling keeps its own
pack, and both members reopen with exact bytes.

On Linux `7.0.0-44-generic`, the unchanged CLI at `tidefs/tidefs@b7a1fc5c4`
discarded the first pack (`first-prefix-control`). The fixed build kept it
through repeated refusal. `first-prefix-new-root` holds the first quota
error while a write changes the root. The old prefix must not install;
the same device must read and later cache the successor. This checks local
quota enforcement and read routing, not throughput, physical NVMe, or a
cluster-wide tier limit.

## Keep a verified pack when growth reaches quota

Append `growth-refusal` to run the append test. A 16 KiB project limit
fits the original pack and directory but not a second pack. The worker
must keep the original inode through repeated `EDQUOT` and serve the
appended data from the member. Raise the limit to 28 KiB in the test to
verify that the new range becomes cached without another write or
reattachment. The sibling must keep its own pack, and both authoritative
members must reopen with exact bytes.

Run `hole-refill` to fill a hole before the existing pack. With the same
16 KiB quota, the original inode must keep serving the unchanged range
while the member serves the new data. After raising the quota to 28 KiB,
the worker caches the new range without replacing that inode or reopening
the device. Use `hole-refill-control` with the old binary to reproduce
retirement of the unchanged pack.

Run `growth-retry` to count opens of the existing pack between the
first and second refusals, without foreground reads of that pack. The
worker must not reopen it while retrying the same root. Run
`growth-retry-stale` to publish a new root while the quota still blocks
allocation. The worker must reopen the pack to verify it for the new root,
then cache the new bytes after the limit increases. Both variants check
the project charge, the live sibling, and exact cold reopens.

Run `growth-refusal-new-root` to hold the first actual `EDQUOT` while the
same ublk descriptor syncs another write to the appended range. Unlike
`growth-retry-stale`, the newer root is already committed when the worker
receives that first error. The unchanged prefix must keep its exact inode
and remain readable from the pack. The worker reevaluates growth on the
new root and installs the tail after the test raises the project limit.

On Linux `7.0.0-44-generic`, the `tidefs/tidefs@2e3e437df` control withdrew
the prefix after the held refusal was released. The fixed build from
`tidefs/tidefs@f34480a19` kept the prefix inode, served verified pack
reads on both original devices, and cached the tail after the limit rose
from 16 to 28 KiB. Both members reopened with exact bytes. The fixed
build also passed `race`, `growth-retry-stale`, and `selective-pressure`.
This verifies routing under an ext4 quota, not device performance or
cluster-wide accounting.

| Artifact | SHA-256 |
| --- | --- |
| Fixed CLI | `ac7bd2842a5458be4eb8f1797ec960454d9f2a69fda6bb35d71909d9731b8a7f` |
| Control growth race | `6087cd55c806db04c1da7c858bacffaef890850338977e81ab896bd000fa3a9f` |
| Fixed growth race | `100d38cee478f462d9c87275bef0d788030f766810f848618be9da026dd071f9` |
| Fixed overwrite race | `7032a4e347e76e9570a7d9a531d006b35ee722bd7da2d2ccc81c7b683716e6f6` |

Append `mirror-growth` to test an already mirrored pack. At a 16 KiB
ext4 project limit, a disjoint append hits `EDQUOT` twice. The original
pack keeps its inode and serves the unchanged range. The member serves
the appended bytes, and the loopback S3 fixture observes no PUT for
the incomplete view. Raise the limit to 28 KiB: both packs then serve
exact reads and the mirror holds byte-identical objects. The sibling
keeps its own pack and both members reopen with exact bytes.

Set `TIDEFS_TEST_MIRROR_GROWTH_CONTROL=1` with the preceding binary to
observe retirement of the unchanged pack. The `mirror-capacity` case
still checks that a cold, incomplete view never uploads. This fixture
checks requests signed by the real client and exact mirror readback;
it does not qualify a production gateway or remote capacity limits.

## Reuse a complete pack on refresh

Append `reuse` to the same command. One volume starts with two 12 KiB
packs and a 40 KiB project limit. It changes one range on the same live
ublk device. The worker must keep the original inode for the unchanged
pack and replace only the changed pack. The test verifies direct reads
from both packs, a live sibling on the same tier, and exact read-only
reopens. The old worker ran out of quota trying to rewrite both packs.

Append `reuse-damaged` instead to corrupt a body frame before committing
the change. At a 52 KiB limit, the read must fall back to the member and
the next refresh must replace both packs. These are external ext4 limits,
not native cache accounting or physical NVMe performance results.

Append `reuse-short` to start with a 12 KiB pack that is smaller than the
16 KiB target. Append data through the same ublk device. At a 28 KiB
project limit, the old inode and a new 12 KiB pack fit, but the old inode
and a full 16 KiB batch do not. The test checks that direct reads use
both verified packs, the sibling stays readable, and both volumes reopen
with exact data after detach.

Run with `reuse-boundary` to add an overwrite of the first pack after
the append. At a 40 KiB project limit, the worker can write a 12 KiB
replacement beside the two existing packs, but a 16 KiB batch would
exceed the limit. The test checks that the later pack keeps its inode
and both packs serve exact reads on the same ublk device.

Run with `selective-pressure` to repeat the overwrite at 28 KiB. At
that limit the first replacement cannot fit alongside both existing
packs. The worker must recover after one quota refusal by retiring the
changed pack, keeping the later inode, and retrying on the same device.

Append `selective-pressure-s3` and pass `TIDEFS_TEST_VERSITYGW` through
`sudo` as the absolute path to the executable. This runs the same local
quota pressure with a signed S3 mirror. The changed inode still occupies
quota after unlink while a descriptor holds it. After close, the same
ublk device uses the replacement without another write. The test checks
all remote objects and restarts the member separately with the gateway
stopped to check live and snapshot bytes.

## Keep unchanged packs when a write removes a cached range

Run with `removed-pack` to fill a 28 KiB ext4 project with two packs and
the directory. One synced direct write removes the first pack's ranges
and adds data in a new range without changing the second pack. The test
holds the removed pack open through unlink and a second real `EDQUOT`.
The second pack must keep serving exact reads from the same inode while
the unlinked pack still counts against quota. Closing the held descriptor
must let the same ublk device cache the new range without another write.
The sibling volume and separate reopens must also return exact data.

## Share one project limit across two Pools

Append `shared-project` to give both auxiliary directories the same ext4
project ID and a combined 20 KiB hard limit. The directory blocks use
8 KiB. One 12 KiB pack uses the remaining capacity, so the second Pool
must serve exact direct reads from its member. The test pauses the
first real `EDQUOT` while the first Pool detaches and unlinks its pack.
Another open descriptor keeps that inode charged at the limit. The next
allocation also gets `EDQUOT` before the test closes the descriptor.

On Linux `7.0.0-44-generic` with the optimized Cargo build
`tidefs/tidefs@0842ae0af`, the second worker reported two quota refusals
and then installed a verified pack on the same ublk attachment, without
a write or a quota change. Both members reopened with exact bytes.
This verifies an aggregate limit configured in ext4, not a TideFS
quota, a latency guarantee, or a physical NVMe result.

## Share an inode limit across two Pools

Append `shared-inodes` to use one ext4 project with a three-inode hard
limit and a separate 64 KiB block limit. The two directories and the
first verified pack use three inodes but only 20 KiB. The runner uses
`strace` to observe real `EDQUOT` from the second worker's anonymous
create. It does not inject the error. After unlinking the first pack,
an open descriptor keeps its charge and the kernel refuses another
create. The second ublk device reads exact member bytes throughout.

Closing the last descriptor lets the same ublk device install and read
a verified pack without a write, reattach, or quota change. The two
members reopen with exact bytes. This tests an existing ext4 inode limit,
not CLI admission for inode ceilings, physical NVMe, or cluster-wide
accounting. On Linux `7.0.0-44-generic`, the optimized Cargo CLI from
`tidefs/tidefs@10c101e23` had SHA-256
`d6c1f7cf68f3961d0a8b76a80b337af7d025ce6b130a866f0907c47195e3ea82`.
The inode quota run log had SHA-256
`c075f744b63efcdd9074e7aa67e64694433b50264625f51bc51f2cc489896a8a`.

## Combine dataset and shared tier limits

Append `layered` to test two independent canonical volumes on one ext4
tier. Each pack directory has its own project ID and hard limit (16 and
40 KiB). Both directories pass the same group ID to new pack inodes and
share a 32 KiB group limit. The authoritative members are outside the tier.

The first volume reaches its project limit with 12 KiB still free in the
group. The second volume reaches the group limit with 24 KiB still free
in its project. Both allocations return `EDQUOT`, and both devices serve
exact bytes from their members. The test verifies both kernel charges
after unlink: an open descriptor keeps each old pack charged until its
last close. Releasing the first descriptor lets the second volume install
and use its replacement pack on the same ublk device, without a write or
reattach. Both members reopen with exact bytes.

This verifies limits configured in Linux ext4 on one node. TideFS does not
provision these limits, enforce them across hosts, or infer them from pack
retirement counters. The test does not qualify physical NVMe performance.

## Check the pack directory's quota identity

When attaching a canonical volume with `--pack-copy-dir`, you can pass
`--pack-quota-identity PROJECT:GROUP` to check the destination against the
IDs assigned to that volume. Use nonzero numeric IDs. The directory must
have project inheritance and its set-group-ID bit enabled. TideFS checks
the locked directory before export, checks the new pack inode before
writing its payload, and checks the directory again before linking the pack.

Append `quota-identity` to run this test. It checks refusal before export
for a swapped directory, a wrong group, and missing inheritance. It then
clears group inheritance while a synced pack is still unnamed. TideFS
drops the staged pack and stops copying; both live devices still return
exact bytes. Closing the unnamed inode releases its charge. After restoring inheritance, a fresh attachment can
install a pack again.

This option alone checks IDs and inheritance, not whether limits are active.

## Require enforced hard block limits

To reject a misconfigured auxiliary tier before export, use
`--pack-quota-max-kib PROJECT_KIB:GROUP_KIB` together with
`--pack-quota-identity PROJECT:GROUP`. Both ceilings must be positive
integers in KiB. TideFS checks that the filesystem of the locked pack
directory enforces both quota types, and that both IDs have nonzero hard
block limits at or below their respective ceilings. If the kernel cannot
report the quota state or limits, strict admission fails. An attachment
without the new option still uses the existing identity checks, if requested.

TideFS checks the limits at attachment, before creating an anonymous pack,
and again before linking the synced pack. A failed check stops that copy
worker, not the mounted volume. The kernel enforces quotas during
allocation. These observations do not make a quota change atomic with
allocation or linking. Stop the pack worker before changing quota
identities, raising limits, or disabling enforcement.

Append `hard-limits` to run the check on Linux with an ext4 scratch tier.
The test verifies that excessive, unset, and accounting-only limits prevent
export without changing the member. It then uses strict admission for the
two-volume pressure test: the first volume hits its 16 KiB project limit
with group capacity free, and the second hits the 32 KiB group limit with
project capacity free. Both devices serve exact reads. The unlinked pack
stays charged until its last descriptor closes, after which the second
device installs a verified pack without a write or reattachment. Both
members reopen with exact bytes.

Run `strict-reserve` to compare where the kernel refuses an anonymous
pack that cannot fit. For the control build only, set
`TIDEFS_TEST_STRICT_RESERVE_CONTROL=1`. The control expects `EDQUOT`
after a payload write; the reservation build expects it before any
payload is written. Both arms keep the limit in place until the failed
inode's charge is released, then raise it within the configured ceiling
and check that the same ublk device fills and reads the pack. They also
check the sibling's original pack and reopen both authoritative members.

Append `live-hard-limits` to raise a 16 KiB project hard limit to 28 KiB
after the anonymous pack has synced, then repeat before the next staging
attempt. The synced pack must stay unnamed and release its charge. The
next staging attempt must fail before creating an inode. Both cases check
exact reads on the original device, and a fresh attachment can build a
verified pack after you restore the original limit.

| Artifact on Linux `7.0.0-44-generic` | SHA-256 |
| --- | --- |
| CLI | `1f82fe5c170529e20afbc69efe8667bfe570fe055db4431f5fc6e06327a60f51` |
| Strict admission and quota pressure log | `17a6c997cdf0a462747d3c8475356e62ff6dda012e3e8fb22ef5b2d605ccf558` |
| Identity-only regression log | `56994e25c1eb940426255f3be9c531e4fc90ed80a5b3142a955d4bdc4be40308` |

This is a local quota and recovery test. It does not qualify physical
NVMe performance, other backing filesystems, or cluster-wide accounting.

## Require enforced hard inode limits

To check inode limits in addition to block limits, add
`--pack-quota-max-inodes PROJECT_INODES:GROUP_INODES` alongside
`--pack-quota-max-kib` and `--pack-quota-identity`. Both inode ceilings
must be positive counts. The filesystem of the locked directory must
enforce both quota types and report nonzero hard inode limits no higher
than the requested ceilings. TideFS checks this before export, before
anonymous creation, and before linking. If it cannot lock the directory,
it refuses the attachment rather than silently disabling the copy worker.
This option verifies existing kernel limits; it does not set them.

Append `hard-inode-limits` to test strict admission and live drift on
ext4. With the block limits unchanged, the test raises the project inode
limit from two to four after the anonymous pack syncs. The worker must
discard the stage and release its inode charge. Raising the limit before
another fill must stop the worker before a new allocation. The open ublk
device still serves exact bytes. Restore the limit and reattach to resume
copying. Stop the worker before editing quotas in production; the checks
are not atomic with allocation or link.

| Artifact on Linux `7.0.0-44-generic` | SHA-256 |
| --- | --- |
| Rebased CLI, `tidefs/tidefs@db627f9ff` | `68a07b983db69dbdf597320c45f29ee82e81150ab7958833fce7f1f7215c9273` |
| Inode admission and drift log, rebased CLI | `b357399db7861e9ec8babbc6f2f88686cc4d715ce3c0e0f1a8451de09966b736` |
| Attach-only control log | `d44f76342ad220dfd78165bdc25f7a2db88818fdd8c296f46858e9ce29e52bab` |

## Bind a pack directory to one volume

With the pack worker stopped, set the owner marker on the pack directory:

```sh
setfattr -n user.tidefs.pack-quota-owner \
  -v "v1:$POOL_ID:$VOLUME_ID:$PROJECT_ID:$GROUP_ID" "$PACK_DIR"
```

Use the canonical Pool and volume IDs as 32 lowercase hexadecimal digits
each. Use nonzero decimal project and group IDs without leading zeros.
Pass the same quota IDs to `--pack-quota-identity PROJECT:GROUP` and add
`--require-pack-quota-owner` to reject a missing marker. To check the
enforced ceilings as well, pass `--pack-quota-max-kib`.

TideFS reads the marker from the locked directory inode before it opens
the member. A marked directory requires matching IDs even if you omit
`--require-pack-quota-owner`. An unmarked directory remains compatible
unless you require the marker. TideFS rechecks the admitted marker state
on the same descriptor before creating an anonymous pack, linking it,
accepting its receipt, and installing its placement, even when you omit
quota IDs. Adding, removing, or changing
the marker, or an error reading it, stops the copy worker without taking
the volume offline. Renaming a directory preserves its marker; a
replacement directory does not inherit it. Allow
for the marker's disk charge when provisioning quotas. It used 4 KiB in
the ext4 test.

Keep the directory and marker under operator custody. This check prevents
accidental reuse by another volume. It does not protect against a user who
can replace the marker, reserve a project ID exclusively on the whole
filesystem, or restrict older TideFS binaries that do not check the marker.
Stop the copy worker before changing the marker. The checks are not atomic
with allocation, linking, or unlinking.

Append `receipt-quota-owner` to change the marker after the linked pack's
directory sync. The worker must complete its readback but refuse the
receipt, keep serving from the member, and leave the linked pack and its
quota charge intact. The test also checks an uninterrupted sibling and
reopens both volumes.

Append `receipt-quota-limit` to raise the project hard limit from 20 to
28 KiB after the linked pack's directory sync. The worker must complete its
readback but refuse the receipt and placement, serve exact member bytes, and
leave the linked pack charged until normal detach retires it. The same test
keeps a sibling pack live and reopens both volumes. This observes current
ext4 quota limits; it does not
make administrative changes atomic with pack publication.

Append `receipt-quota-charge` to move the linked pack’s 12 KiB charge to
another group after directory sync without changing the quota directory or
limits. The worker must refuse the receipt, serve exact member bytes, and
leave the sibling pack in use. The moved charge persists until detach
retires the exact inode. Both members reopen with exact bytes. For the
unfixed control only, set `TIDEFS_TEST_RECEIPT_CHARGE_CONTROL=1` to expect
the worker to use the pack despite the changed charge.

| Linked-charge check on Linux `7.0.0-44-generic` | SHA-256 |
| --- | --- |
| Control CLI, `tidefs/tidefs@9a9e12e67` | `ea452f950cc002e4d98113e8dfb32d635efba26e620c7bbc1d13a6f518bb58bc` |
| Fixed CLI, `tidefs/tidefs@bfaed5c57` | `444ab3397603e418a5403f757cdce6588315727b8a1c8e283f34c6066217e8c0` |
| Control log | `8f4a2b7e766c05549807f86f6c0008d1d74c8a38d916565856ed58bbf29ece17` |
| Fixed log | `eb2cd6296ab525856d1d8d38876f2d45e92b627ba4dfbb7bb7a9e232da507264` |

Append `install-pack-charge` to move a pack's 8 KiB charge after its
receipt was accepted. The fixture pauses the directory sync for the
second linked pack, changes only the first inode's group, and lets the
second pack finish readback. The worker must refuse the whole placement.
The original ublk device must still read exact member bytes, and the
sibling must keep using its own pack. The fixture checks both inodes and
the moved charge until detach, then reopens both members. Use
`TIDEFS_TEST_INSTALL_PACK_CHARGE_CONTROL=1` with the unchanged binary to
reproduce the old installation.

On Linux `7.0.0-44-generic`, the unchanged build served 38 pack-frame reads.
The fixed build served none and reported the changed group. Installation
checks one pinned inode per pack when a quota identity is configured. The
worker does that scan outside the shared owner lock; it checks the exact
root and directory policy under the lock before installation. This is a
handoff observation, not a fence against later quota changes. The test
does not measure installation time or physical flash performance.

| Final-placement check | Log SHA-256 |
| --- | --- |
| Control, unchanged runtime at `tidefs/tidefs@9971c09f6` | `b8a38cc29364d0b65acea589661314aedd74c96cb0c929c5379dd9803c296670` |
| Fixed, `tidefs/tidefs@a3fb4aa8a` | `d3512caaf329d58624bdb2fa4a240c586dcbc55d452deecfb0ee1c12f90a0d7f` |
| Existing receipt-charge regression, same fixed binary | `183d6f1c58fd4d1da4f10e04727539f089c91294509f0dfb883188ceb5f5e853` |
| Existing hard-limit regression, same fixed binary | `2f3d4a4e81625c9e7263531306719857bde10ff27735dae45d604cfedc7538e3` |

Append `retire-quota-owner` to change the marker while a verified pack is
in use. The worker must stop retirement on detach without unlinking or
crediting the pack. The test checks the inode, bytes, and quota charge,
then reopens both volumes and checks their data. If a prior unlink already
succeeded, retrying its directory sync does not unlink again.

Append `retire-quota-charge` to move the pack’s group charge without
changing the directory marker or inode. Detach must preserve the pack
and its charge, report zero retirements, and leave the sibling serving
from its own pack. Both volumes must reopen with exact member data.

Append `live-quota-owner` to replace the marker after an anonymous pack
has synced, then test removing the marker before a new staging attempt.
The original volume must keep serving exact data in both cases. After you
restore the marker, a fresh attachment can build a verified pack.

Append `unmarked-quota-owner` to start with quota IDs and hard ceilings but
no owner marker. The test adds a foreign marker after the anonymous pack
syncs, then tests adding it before the next staging attempt. A fresh
attachment refuses the foreign marker. After restoring the rightful marker,
the worker can build a verified pack and the members reopen with exact bytes.

Append `legacy-quota-owner` to run the same test without quota options on
the initial attachment. Keep the kernel quotas active so the test can
verify that the anonymous stage's charge is released. The fixed worker
discards the synced stage and makes no new anonymous create attempt
after observing the marker. The open ublk device keeps serving exact
member bytes. To reproduce the old behavior, run the same fixture against
the old build with `TIDEFS_TEST_ATTACH_ONLY_OWNER=1`.

Append `quota-owner` to run the Linux ublk test. An unmarked directory
first accepted another Pool using the same quota IDs. After marking,
it refused that Pool, another volume in the original Pool, and a missing
or mismatched quota identity. It also refused oversized or unknown
marker formats. The rightful volume still served verified pack reads
after a rename, and both authoritative members reopened with exact bytes.

Append `stage-quota-identity` to change the group of the anonymous pack
after it syncs, without changing the directory, owner marker, or limits.
The test checks that ext4 moves the pack's 12 KiB charge to the other
group. TideFS rechecks the staged inode before linking: it discards the
pack, releases the charge and keeps the open ublk device serving exact
member data. A fresh attachment creates and reads a pack charged to the
configured group. These checks are not atomic with linking; keep the tier
under operator custody and stop the worker before changing quota metadata.

| Artifact on Linux `7.0.0-44-generic` | SHA-256 |
| --- | --- |
| CLI | `fb59a25c9c1907b519963952e1110d27b298937aae9d7b0f1d7606457dd6c866` |
| Owner marker and inode rename log | `a0693f49697516992a61334d6966224ab8f2cd7bfa183e2ff3261affbdd45d95` |

## Lower a live shared project limit

Append `shared-contract` to start with a 32 KiB ext4 project limit shared
by two independent ublk attachments. Two 12 KiB packs and the two
directory blocks fill the project. Lower the limit to 20 KiB while both
attachments are reading from verified packs. Existing allocations stay
charged and both packs remain readable.

A synced overwrite on the second member needs a replacement pack. The
test pauses the first real `EDQUOT`, detaches the first owner, and checks
that unlinking its pack leaves usage at 32 KiB while a descriptor pins
the inode. After releasing the worker, the old second pack retires, but
the pin still holds usage at 20 KiB and a retry gets `EDQUOT`. The second
attachment serves exact member bytes throughout. Closing the pin lets
it install a verified replacement on the same ublk device without a new
write or another quota change. Both members reopen with exact bytes.

This passed twice on Linux `7.0.0-44-generic` with the optimized CLI at
`tidefs/tidefs@98825692b`. The fixed-limit `shared-project` test passed
with the same fixture. A lower ext4 limit prevents growth; it does not
immediately evict existing bytes. This tests that filesystem behavior,
not a TideFS quota or a cluster-wide limit.

## Keep the disk charge after pack owner loss

Run `node-quota-loss` in a fresh disposable Linux guest using
`tidefs/tidefs@163619dc8` (`experiment/auxiliary-tier-death`). Do not
initialize the node policy beforehand; the fixture first tests refusal.
The optimized CLI SHA-256 was
`118235ead02d6964d689f09d2e3c3163937b026eb0f43ee5d01aad24d30bb22d`.

The experimental `--require-pack-node-custody` option requires a following
auxiliary attachment, hard project and group block ceilings, and a
matching Pool and volume marker. Without an installed node policy, it
refuses before device allocation and leaves the member and disk charges
unchanged. The fixture then initializes a three-page node policy. The
separate ext4 projects have 20 and 40 KiB limits and share a 28 KiB group
limit. The marked directories account for 16 KiB of that shared charge.

Two Linux ublk owners read exact data. The first uses all three node
pages. The second keeps serving from its member. After `SIGKILL`, the
second can acquire that same node range, but ext4 returns `EDQUOT`: the
abandoned pack's 12 KiB still fills the shared group. Unlinking the exact
abandoned inode leaves its charge intact while a descriptor is open. The
next allocation still refuses. After final close, the second device
installs a verified pack without another write or reattachment. Both
members reopen with exact data, including the first volume's saved
snapshot. The fixture does not adopt or automatically remove abandoned
packs.

| Linux `7.0.0-44-generic` carrier | Log SHA-256 |
| --- | --- |
| Node and disk ceilings, first owner loss | `d35672b58b429dd4f52b8550b62b079d66cd4a4fce334ae6ed30e9993a3b5a9f` |
| Node and disk ceilings, repeat | `490f2be3e714c12e863b893c77ef7345f01df8173a633d4be1ebdbb8ec1fa63c` |
| Node custody with uncertain retirement | `3e59a5279cf6b5e9e0bf16cc146e3e581809e435601e7540a19aa9d2cd2d2581` |
| Node custody with independent disk quotas | `fb3e6adc7a959491d6b8fc74ee777b321b4be432629b30c58071a6839a71b961` |
| Guarded node policy changes | `4c87214ee09b7a60533f53c03b6af3d38c65e77feb0f6b0b589fb41ded0ba317` |

The live-pack Rocq suite also checked the abstract rule that releasing
node credit cannot release disk credit. This test covers local Linux
quota allocation and pack custody. It does not cover physical NVMe,
shared limits across filesystems or nodes, or an OpenZFS performance
comparison. The runtime remains experimental.

## Charge a synced pack before it has a name

Append `anonymous-sync-eio` or `anonymous-write-eio` to inject two Linux
`EIO` failures while the follow worker writes or syncs an unnamed pack.
The original pack and sibling remain readable, the authoritative member
serves the new range, and the same ublk attachment must install and read a
verified replacement after the fault clears. `anonymous-sync-eio-control`
runs the sync case on the previous executable and requires the copy worker
to stop after the first error. No name or receipt exists at the injected
boundary; post-link failures use the separate custody tests.

Append `anonymous-stage` to share a 20 KiB project limit between two
auxiliary directories. The test pauses the first worker after a successful
sync, before it links the pack. The unnamed 12 KiB inode fills the project
with the two directory blocks. The other worker receives a real `EDQUOT`,
but its ublk device still returns exact member bytes.

On Linux `7.0.0-44-generic` with the optimized Cargo build
`tidefs/tidefs@c2cfa135b`, killing the first owner left no pack name and
returned usage to 8 KiB before the other worker could retry. The surviving
worker then installed and read a verified pack on the same device without
a write or quota change. Both members reopened with exact bytes. This
checks a process kill and ext4 allocation accounting, not power-loss
recovery or physical NVMe.

## Attach with a busy auxiliary directory

Append `busy-directory` to give two canonical ublk volumes the same
auxiliary directory. When the first owns its lock, the second attaches
without an auxiliary worker if you requested local `--pack-follow`
without S3, hard ceiling checks, or a required owner marker. The second
keeps serving member data for the life of that attachment, even after the
first releases the lock. A fresh attachment can then create and read packs
normally.

With `--pack-quota-max-kib`, a busy directory now prevents export rather
than skipping the requested quota checks. The ext4 fixture holds the
destination lock with a live ublk volume and verifies that the contender
leaves both block and control device lists, its member image, and the
project and group charges unchanged. After the first owner drains, the
same quota-checked attachment opens and uses a verified pack. This does
not change quota enforcement or the read path.

On Linux `7.0.0-44-generic`, the control `tidefs/tidefs@0842ae0af` refused
the second attach with `MemberBusy`. With `tidefs/tidefs@c2cfa135b`, the
second device read, wrote, and synced exact data while the first kept
reading its original pack. One-shot copying, S3 mirroring, and a missing
directory still refused attachment. Both members reopened with exact
bytes. This does not qualify an authoritative pack tier or physical NVMe.

## Recover after a read-only remount

Run the same fixture with `readonly-tier`, with `strace` available and
tracefs mounted at `/sys/kernel/tracing`. The fixture remounts its
disposable ext4 tier read-only and records real `EROFS` refusals from
unnamed pack creates. It writes and reads the new contents on the original
direct ublk descriptor, then remounts only the auxiliary tier writable.
The same device must read from the verified pack without another write.
The fixture checks the project charge and reopens both volumes separately.

Append `readonly-tier-s3` and pass `TIDEFS_TEST_VERSITYGW` through `sudo`
as the absolute executable path to repeat with a signed S3 mirror. The
bucket stays empty until the local view is complete, then contains only
the byte-exact new pack. The fixture kills the original owner and verifies
live and snapshot data separately with the gateway stopped.

Follow retries only if it has no staged pack rows. One-shot copies, with
or without a mirror, report the create refusal without retrying. This
does not test a read-only fault during pack write or link.

## Recover from a pack payload I/O error

Run the fixture with `payload-fault` on an isolated Linux guest with
`dmsetup`, `strace`, and the linear and error device-mapper targets. The
fixture mounts ext4 on its own disposable mapping; the authoritative
members stay outside that mount. It identifies the initialized extent
for one published pack frame and makes only that 4 KiB block return `EIO`.

In two runs on Linux `7.0.0-44-generic`, the affected ublk device returned
exact bytes. The trace showed a successful pack header read, an `EIO`
on the selected frame, and one 4 KiB payload read from the canonical
member. The other frame in that pack and the sibling volume's pack
remained readable. Restoring the mapping restored exact reads from the
original pack without another member payload read, write, or reattach.
Both pack inodes, disk sequence numbers, and project charges were
unchanged. Both authoritative members reopened with exact bytes.

| Artifact | SHA-256 |
| --- | --- |
| CLI | `fb59a25c9c1907b519963952e1110d27b298937aae9d7b0f1d7606457dd6c866` |
| First passing run | `447a2d546072524b26873583f4c3e7275cdefcc362fa4fa40418a267a5ce370a` |
| Second passing run | `0d3767dea3f8bcc4cfe062b4debf92a35e7a14b4fd11f716eb513e7ee821c59c` |

This verifies the local fallback and recovery path for a bounded I/O
error. It does not simulate loss of the complete tier, separate physical
devices, or an NVMe performance comparison.

## Reject a substituted pack once per block read

Run `wrong-inode-read` on isolated Linux ublk with the ext4 project quota
fixture. The test renames an installed pack and puts a byte-identical file
with a different inode at its old name. It counts opens of that inode
across eight direct 4 KiB reads while a sibling Pool keeps its verified
pack installed. The test expects one rejected open per request, two
verified member frame fallbacks per request, and the original inode to
serve the first request after its name is restored. Clean detach retires
only the original pack; both members reopen with exact bytes.

Set `TIDEFS_TEST_WRONG_INODE_CONTROL=1` for the preceding build, which
reopens the rejected name once per frame. This tests request-local retry
work and pack identity, not throughput or physical NVMe performance.

## Retry unlink after the tier becomes writable

Run `readonly-unlink` or `readonly-unlink-s3` with tracefs mounted. The
S3 variant also requires `TIDEFS_TEST_VERSITYGW` as above. The test
remounts the auxiliary tier read-only after the first pack is serving
reads. A flushed discard queues that pack, and tracefs observes real
`EROFS` returns from the worker's `unlinkat`. The original ublk
descriptor stays usable. After the auxiliary tier becomes writable, a
separate open file descriptor keeps the unlinked inode charged against
the project limit until closed. The same ublk descriptor then reads from
a replacement pack without another write. Separate cold attaches verify
live and snapshot data with the gateway stopped.

## Resume a partially staged copy

Run `readonly-prefix`, `readonly-prefix-s3`, or
`readonly-prefix-stale-s3` with tracefs mounted. The S3 modes also
require `TIDEFS_TEST_VERSITYGW`. The fixture pauses the worker after the
first linked pack's directory sync, remounts only the auxiliary tier
read-only, and observes real `EROFS` returns from the next creates.
While the view is incomplete, the carrier still serves exact bytes and
the mirror contains no objects. The same-root cases keep the first
inode and complete the view after restoring write access. In the
stale-root case, a flushed write invalidates the waiting plan; the
worker retires the old inode and mirrors only the replacement view.
Separate cold attaches check live and snapshot bytes.

## Interrupt the live ublk queue wait

Run `wait-interrupt` or `wait-interrupt-s3` with tracefs mounted. The S3
variant also requires `TIDEFS_TEST_VERSITYGW` as above. The test process
catches `SIGUSR2` without restarting syscalls. A private tracefs ring
observes three actual `EINTR` returns from `io_uring_enter` on the serving
thread. After each interruption the same direct descriptor must return
exact bytes. It then flushes a replacement write and reads from a newly
allocated pack under the original project limit. A separate attach after
owner kill verifies live and snapshot bytes with the gateway stopped.

## Fill the shared filesystem

Append `full` to exhaust the disposable ext4 tier without exceeding either
project's limit. An overwrite on the first live ublk device must still
commit to its member. The worker withdraws its stale pack, but the project
still counts that inode while an independent descriptor holds it open.
After space returns, a bounded retry installs a pack for the same root
on the same live device without a new write. The sibling stays cached and
both members reopen with exact bytes. The detach report counts the filesystem refusal
as `space_bypasses`, not `quota_bypasses`.

## Refuse the pack link

Append `link-space` to the same command. This test needs `strace` to
inject `ENOSPC` on the second pack `linkat`, after the anonymous file has
been written and synced. A held descriptor keeps the retired old pack charged until close. The
worker retries the refused root on the same device without a new write.
The sibling stays cached and both authoritative volumes reopen with exact
bytes. This tests link
failure handling, not whether a real full filesystem fails at that step.

## Recover live after a failed link sync

Append `link-sync` to hold and fail the directory sync after a pack has
been linked. A write advances the authoritative member while the sync is
held. After releasing it, the same owner must retire the failed pack
without reading from it or needing another write. An independent pin
keeps the inode charged at the 16 KiB quota even after unlink. Closing
that pin allows a replacement allocation through the same ublk device.
The test kills the first owner and separately verifies the live page and
saved snapshot; a sibling stays attached and exact throughout.

Append `link-sync-s3` and pass `TIDEFS_TEST_VERSITYGW` through `sudo`
as the absolute executable path to repeat with a signed S3 mirror. The
failed inode must never appear in the bucket. Only its byte-exact
replacement appears there, and cold recovery runs with the gateway stopped.

## Retry the header read before unlink

Append `retire-header` to fail the retirement worker's reads from its
held inode before unlink. The original ublk device accepts a synced
overwrite, and the old pack remains named and charged during retries.
Once the full header matches, the worker can retire the pack. An
independent descriptor keeps the quota full until close, when a new
allocation fits on the same device without another write. The test kills
the owner and separately verifies live and snapshot bytes.

Append `retire-header-refusal` to damage the header while retry is
pending. A complete mismatched read must not authorize unlink or count
as reclaimed space. Both cases keep the sibling attachment open.

Append `retire-header-s3` and pass `TIDEFS_TEST_VERSITYGW` through `sudo`
as an absolute path to the VersityGW executable. This runs the retry with
an actual signed S3 mirror. It checks that both objects remain exact and
that the same attachment reuses its local quota only after the last open
inode descriptor closes. The separate member recovery stops the gateway.

## Reuse a control slot after the canonical owner exits

Append `canonical-slot-reuse` on an isolated guest with no existing ublk
control slots. Keep one canonical attachment live and kill a second owner
four times with its direct descriptor held open. Each fresh attachment must
serve a new disk incarnation, preserve the last synced bytes, and leave only
one control slot per live disk. Read both volumes exactly on the final reopen
and require no remaining slots after clean close. This checks restart after
owner loss, not ublk request reissue or an infrastructure power cut.

## Retry the sync after unlink

Append `retire-sync` to exercise a directory-sync failure after the follow
worker has unlinked a pack. At the unchanged 16 KiB quota, the unconfirmed
inode remains charged. The same worker retries with backoff; when sync
succeeds it releases the inode and installs a replacement at that quota
without another write or attachment. The other ublk disk stays open and
reads its unchanged pack. The test kills the first owner after observing
live reuse, then separately checks exact member data and the saved snapshot.
It injects the directory-sync error, not the kernel's allocation accounting.

## Stop detach retirement when pack custody is unconfirmed

Run `detach-missing` and `detach-refused`. Both start with two verified
packs on one attachment and keep a second attachment serving its own
pack. The first test removes the first pack's name; the second changes
its header so retirement refuses it. Both faults are confined to the
disposable auxiliary tier. The volume still reads exact bytes and
completes its final member flush on detach.

The old CLI at `tidefs/tidefs@98825692b` continued and unlinked the next
pack in both cases. The fix tested at `tidefs/tidefs@fe20a3eca` on Linux
`7.0.0-44-generic` stopped retirement, reported no retired pack on the
affected detach, and left the next inode named and charged. The sibling
stayed cached, and fresh read-only attachments verified both members.
The stopped pass intentionally leaves unprocessed files in place;
detach does not scan or adopt them. Retired bytes count what was unlinked,
not how much the filesystem has freed.

Run `live-refusal-detach` to test a refusal that happens before shutdown.
The test holds a live retirement header read until it can damage the
header, then waits for the follow worker to exit. The old CLI at
`tidefs/tidefs@fe20a3eca` still unlinked the later pack during detach.
The fix tested at `tidefs/tidefs@1726f3f6e` leaves both inodes named and
charged, completes the final member flush, and reopens both volumes with
exact bytes. Retryable header I/O and directory sync failures do not set
this stop state.

Run `unlink-refusal-detach` to queue two installed packs with one synced
write. The fixture marks the first pack immutable so ext4 refuses its
unlink without changing its contents. Detach must leave both pack inodes
named and charged, flush the member, and preserve exact bytes on the
other live attachment and on both read-only reopens.

## Stop a stalled mirror transfer during clean ublk shutdown

Run `mirror-stop-put` and `mirror-stop-get`. The loopback server holds the
response to a real curl request after receiving the signed pack body or
its subsequent GET. Before the response is released, the original ublk
descriptor must read exact bytes from the verified local pack, not just
find the pack's name. It must still accept a synced write. Clean shutdown
must reap the curl child within three seconds,
without crediting an unverified object. Stopping during PUT must not
start a GET. With the endpoint stopped, separate cold attaches verify
the live and snapshot bytes while the sibling remains open.

## Replace a local pack while its obsolete mirror is stalled

Run `mirror-stale-put` and `mirror-stale-get`. Keep the initial signed
request held while overwriting and syncing through the original ublk
descriptor. The worker must reap the obsolete curl, replace the old inode
within the unchanged 16 KiB ext4 project quota, and verify the replacement
through both signed readback and original-descriptor reads. A stale PUT
must not start a readback. The server may already have received the old
conditional PUT; the worker does not try to undo it. Separate cold attaches
check live and snapshot bytes while a sibling keeps serving.

## Recover all failed packs after a signed gateway outage

Run `mirror-overflow-s3` with `TIDEFS_TEST_VERSITYGW`. With no listener at
the signed endpoint, the follow worker installs twelve one-frame packs.
The test confirms foreground pack reads, then starts the gateway without
writing to the volume. It checks all twelve exact objects and the original
attachments before killing the owner. With the gateway stopped, separate
cold live and snapshot attaches check every seeded sector.

## Retry after a newly linked pack cannot be read back

Run `link-readback-s3` with `TIDEFS_TEST_VERSITYGW`. This arm completes the
real link directory sync, pauses, and fails the first body read of the
linked pack. It uses the same quota, open inode pin, unchanged attachments,
and signed gateway checks as `link-sync-s3`, which fails the directory
sync itself instead. The gateway must contain only the exact replacement.

## Mirror the verified bytes despite a local media change

Run `verified-payload-s3` with `TIDEFS_TEST_VERSITYGW`. The fixture pauses
the worker after the complete pack read and changes one byte on the local
inode before releasing the upload. The signed gateway must store the
original bytes while the on-disk bytes still differ. The fixture then
restores that byte, checks same-attachment local quota reuse and exact
remote contents, and verifies live and snapshot bytes on separate cold
attaches with the gateway stopped.

## Recheck the local quota before retrying a mirror

Run `mirror-quota-retry` on an isolated Linux ublk host. The loopback
mirror accepts a conditional PUT but holds its first GET. Raise the ext4
project hard limit from 16 to 28 KiB, then let that GET fail. The next
attempt must send neither PUT nor GET while the limit exceeds the
admitted ceiling. Both live devices must still read their original packs.
Restoring the 16 KiB limit must let the same receipt retry and verify its
remote bytes, without replacing the local pack or reopening either device.
Both canonical members must also reopen with exact data after detach.

To reproduce the unchecked retry, run against a build without the
pre-transfer quota check and set `TIDEFS_TEST_MIRROR_QUOTA_CONTROL=1`.
This check does not enforce a quota on the S3 service or retract a PUT
that already began.

## Verify a mirror without buffering a second pack

Run `mirror-readback` on Linux with glibc. A signed loopback receiver
returns a short object with HTTP 200, an object with the last byte changed,
a truncated transfer, and an exact body with HTTP 206. The worker must
reject all four and credit only the final exact HTTP 200 response. Both
live ublk descriptors must still read their local packs, and a fresh
read-only attachment verifies the whole original member range.

A preload probe counts the carrier's `malloc` and `realloc` requests of
512 KiB or more after release of the final GET. The candidate must make
none. For the buffered control, pass `TIDEFS_TEST_BUFFERED_READBACK=1`
through the same isolated runner; that arm requires at least one such
allocation. The probe does not measure total process memory, kernel
buffers, or curl's upload memory.

## Mirror a complete view after capacity returns

Append `mirror-capacity` to the same command. A signed loopback receiver
counts conditional PUTs. At 16 KiB, the first pack fits and the second does
not. Two observed prefix retirements must produce no PUT. Raising the
project limit to 40 KiB lets the same root seal and mirror exactly two whole
objects without a new client write or attachment. Both packs must serve
direct reads, the sibling stays cached, and fresh read-only attaches verify
the exact member data. This does not test remote garbage collection or an
external gateway.

## Share node RAM for auxiliary placement maps

Compare full CLIs from `tidefs/tidefs@60259ab3e` and
`experiment/auxiliary-map-ram` at `tidefs/tidefs@0e07c226b`. In an isolated
Linux `7.0.0-44-generic` guest, use the experiment's runner with `map-ram`.
The runner creates a private `/run` and disposable ext4 project quotas
for two canonical ublk volumes in different Pools.

Each admitted pack worker uses one 128 KiB node RAM cell for its exact
Pool and dataset. With a configured policy, it accepts up to 128
canonical rows per map or plan. The charge allows four row copies per
entry: the captured placement, accepted receipt row, installed row, and
replacement row. This is a logical charge, not a process memory limit.
The budget does not include staging buffers, the authoritative volume
map, or kernel page cache. Without a configured policy, the legacy row
limit is unchanged.

With the only host slot occupied, the old build installed and read an
auxiliary pack. The candidate kept serving exact writes without retaining
an auxiliary map. With room, both volumes held their own cells. Growing
the first volume past 128 canonical rows refused its replacement plan;
shrinking it let the same ublk device install a new map. The sibling kept
its own pack and exact hits. Both workers released their cells on detach,
and cold read-only attachments verified the final data and the hole.
The existing unconfigured quota-reuse fixture also passed.

The 37 member tests and the Rocq checks for refusal and overlapping row
charges passed. This test does not qualify performance, physical NVMe,
or cluster-wide accounting for auxiliary maps.

| Artifact | SHA-256 |
| --- | --- |
| Previous CLI | `53812f4198c0b49a81400d50baeff0a58e6ed9d881b1f307090347ba73167b26` |
| Candidate CLI | `cc14b3300dd60edb46e95663d06c121027c6b7d16e022250582d863b021034c7` |
| Runner shell script | `a49615a7be3624345cda85bd69f49a8c420a80b3a05d07c9311ea1c5cb0161aa` |
| Runner Python source | `a13bc167ee5bcebfb2f4fb448bcc88fd789c3e7ad65859cd3864e652548bcdc5` |
| Previous build console | `9c8da19b905c4a314a01b1a58c6265cdb0e232e0f468c9d61102f71615de9757` |
| Candidate console | `db2012f5def30ce71ba648a958f49fe9c4b84f5d040037c9f3d02906e64cd021` |
| Candidate unconfigured quota-reuse console | `65df19c29cdb8a2e39f8f2e0815bae335df0302056657a55618242c09f31ce80` |
