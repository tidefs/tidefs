# Refuse a damaged replacement root after a split selector

Use this test before changing missing-mirror rebuild, canonical receipt
selection, or replacement topology publication. It runs the mounted
recovery-only owner and reads back the recovered block volume through ublk.

Run on a disposable Linux host with Python 3, QEMU with KVM, BusyBox, `jq`,
`cc` with static linking support, `cpio`, and `gzip`. Pass a dynamically linked
release `tidefsctl` built with `block-volume`, a Linux guest kernel with FUSE
and virtio block support, and its uncompressed `ublk_drv.ko`. The output
directory must not exist. The runner creates its own sparse members and uses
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
