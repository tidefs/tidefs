# Refuse a damaged replacement root after a split selector

Use this test before changing missing-mirror rebuild, canonical receipt
selection, or replacement topology publication. It runs the mounted
recovery-only owner and reads back the recovered block volume through ublk.

Run on a disposable Linux host with Python 3, QEMU with KVM, BusyBox, `jq`,
`cc` with static linking support, `cpio`, and `gzip`. Pass a dynamically linked
release `tidefsctl` built with `block-volume`, a Linux guest kernel with FUSE
and virtio block support, and its uncompressed `ublk_drv.ko`. Pass `builtin`
for a kernel with the ublk driver built in, such as the packaged kernel. The
output directory must not exist. The runner creates its own sparse members and uses
only those images; it does not take live device paths.

```sh
python3 validation/split-replacement-root/run-survivor.py \
  "$cli" "$kernel" "$ublk_module" "$new_output_directory"
```

The host kills QEMU after both members have prepared a new root, but before
either has selected it. It then tests each original member separately, without
its original mate. It kills QEMU again after the first selector readback
while rebuilding onto a blank candidate. In one run the survivor selects
first; in the other the candidate selects first. The runner checks the raw
selector pages to distinguish the two cuts.

From each split, the runner takes two paths:

- On a copy, flip one byte of the candidate's canonical root payload and sync
  the image. Require the mounted owner to refuse the rebuild and leave the
  topology uncommitted. Neither member may change its selected receipt; the
  first member may repair a duplicate of the choice it already made. With the
  candidate absent, a fresh read-only boot must still see the pending
  replacement and read the exact surviving FUSE file and snapshot.
- On the untouched images, retry with the same candidate and require topology
  commit. A separate boot verifies all 64 MiB of the prior live volume, then
  rolls back to the saved volume snapshot and verifies all 64 MiB of that
  view as well.

The test exercises the refusal and success cases of the split-receipt decision
in [`MissingRebuildRead.v`](../../proofs/local-root/MissingRebuildRead.v). The
model assumes authenticated Store observations. The VM test checks the actual
carrier with one damaged payload; it is not a hardware power-cut test or a
throughput measurement.

Both orders passed in KVM with Linux `7.0.0-44-generic`. The release CLI
from `tidefs/tidefs@a375062d5` had SHA-256
`3c15677bf7f15cc8482e31033fb0076920333cb0ecd74b1a99567f108f733168`.

## Signed install on Linux 7.3.8

The exact `tidefs/tidefs@149c5fa8f` package passed all 14 boots after a
fresh disconnected reinstall. Both normal selectors on each original
member stayed at generation 38, birth 433; each prepare witness reached
39, birth 444. The ublk writer did not acknowledge the unselected overwrite.
Each isolated member passed read-only inspection without changing its
image. When rebuild split, the survivor-first choice was generation 39,
birth 448; the candidate-first choice was generation 1, birth 6. In
both orders damage to the candidate root prevented topology commit.
Both intact retries restored the old live volume and its separate
empty snapshot, all 64 MiB of each, through ublk.

| Artifact | SHA-256 |
| --- | --- |
| Installed CLI | `bdad7968d1a2b133eb1c6bdc4ab9c6c6bb045ef1d84f5f2605725d25688ec24a` |
| Linux 7.3.8 (built-in ublk) | `5843baea027dd51e94cf0c0bdafb1eb7dcc0d1d31ea6c48898dff48ab54b3bcc` |
| Evidence and cut image manifest, `m2-signed-original-prepare.Cz7qbW` | `742259bf2d0d7521a1d732c9302d152564e16faee9dab644acd2faf789398ae1` |

This test does not qualify rebuilt-pair grant activation, an independent
fence, or a physical power cut.

## Controls before replacement selection and after acknowledgement

Append `controls` to the same command to run these two cases instead of
the split-selector cases:

- Cut the guest after both original members prepare but before either
  selects. On each isolated survivor, cut the rebuild after the append
  barrier restores the old canonical root, while the candidate has no
  selected receipt. Require a fresh read-only inspection to leave the
  survivor unchanged. Retry with the same candidate and verify the full
  predecessor volume and its separate empty snapshot through ublk.
- On separate members, cut after 64 successful direct 4 KiB ublk writes
  and `fdatasync` calls, before closing the live descriptor. Both
  original members must have advanced their selectors. Isolate each
  member and rebuild it onto a blank candidate. Verify the full
  acknowledged successor and its empty snapshot through ublk.

All 19 boots passed on a fresh disconnected install of the same signed
`tidefs/tidefs@149c5fa8f` package. At the restore cut, both survivors still
selected generation 38, birth 433. The old root reappeared at birth 449,
above the shadowing prepare at birth 443. Both prior-volume and both
acknowledged-volume checks read all 16,384 pages, plus the 64 MiB snapshot.
Evidence and cut image manifest, `m2-signed-restore-control.9Av8sV`:
`69b09be2cfebbc123bbc648087c64e849385d2ca7ad8f82cdbbbab2a2ecc4953`.

## Distinguish prepare from acknowledgement after one erasure

Append `erasure` to the command above. The runner forks one seed and
submits the same direct 4 KiB overwrite and `fdatasync` to both copies.
It kills one guest after both members finish prepare, before either
normal selector changes. It kills the other after `fdatasync` returns,
while the descriptor remains open. On each member the prepare witness
must match byte for byte between the two histories. Both normal copies
must keep the prior choice at the first cut and match the new choice at
the second.

For each cut and each original member, erase the first or the second
normal choice on a separate copy. Boot with only that survivor for
read-only inspection and verify its image hash does not change. Rebuild
onto a blank replacement and boot the rebuilt pair. Read every page of
the 64 MiB volume and of a clone made from its seeded snapshot. The
prepare-only arms recover the old bytes; the acknowledged arms recover
the overwrite. All eight arms retain the same exact snapshot bytes.

All eight arms passed in KVM on Linux `7.0.0-44-generic` with the release
CLI from `tidefs/tidefs@5d0fde431` (SHA-256
`e91233cab537b7c511316c513e5d380b88c57544095eefbbd5279de12f1d458f`).
The normal choices stayed at generation 39, birth 435 at the prepare
cut; both members' witnesses already held generation 40, birth 448.
This exercises the [two differing locations in the checked model](../../proofs/local-root/MirrorCheckpointPrepare.v)
through real ublk and rebuild. It does not qualify loss of both normal
choices, a different publisher, physical power loss or write speed.

## Rebuild from either member after 12,288 writes

Append `sustained` instead of `controls` to test the acknowledged cut
with the sustained 4 KiB QD1 workload. The fixture takes the volume
snapshot after seeding, so the snapshot contains data and a guard.
The whole-VM cut leaves the original descriptor open after its last
`fdatasync`. The seed has inventory generation 1; both selected
inventories reached generation 18 at the cut.

The release CLI from `tidefs/tidefs@99419bb2d` ran on Linux
`7.0.0-44-generic` in KVM. Read-only inspection left each isolated
survivor's disk unchanged. Each rebuild to a blank member verified
49,323 receipts before committing the replacement. Separate cold boots
using the rebuilt pairs checked every page of the 64 MiB live volume,
then rolled back to the snapshot and checked every page of the seeded
64 MiB image. The existing `controls` run also passed. This is a VM
recovery test, not a physical power cut or an OpenZFS timing result.

| Evidence | SHA-256 |
| --- | --- |
| Release CLI | `936b3feb57944c5bc23f40c570eed1a1a732d4e3059e6493de8decf66b241622` |
| Fixture and eight guest console manifest | `1a391ecb7251b870a77011a18a60077df1f08abe973327ee5dc61a4a4e6f8363` |
| Sustained recovery log | `22d76158be95ab2bb45f61d5ed633309ed9eebe4cefe390c311271f3521c43ab` |
| Short recovery controls log | `47cd5b8ba2cd0c12f5312df4cd4802c2b488df8bda8efc3112d6d8454963992f` |
