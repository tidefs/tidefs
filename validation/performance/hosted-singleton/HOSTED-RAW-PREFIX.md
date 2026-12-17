# Share the mounted raw checkpoint transfer across Pool owners

On the ordinary local FUSE overwrite-and-`fsync()` path, two Linux Pool
owners used the same WRITE service to install their staged checkpoint
prefixes. With one worker, the second Pool waited while the first worker
held its member. With two workers, the second Pool returned from `fsync()`
and its normal selector pair differed from the predecessor before the
first transfer was released. The Pool owners still ran the barriers and decided which
root to select. The prototype stays off `master`.

## What the worker takes

The Pool plans the append and lends its exact member and open import
record together with a sealed buffer. The buffer includes the staged raw
records and the zero stop header at the end of the range. The worker
copies that range and drops its descriptors before replying. It cannot
select a root. The [Store seal](../../../crates/tidefs-local-object-store/src/store.rs)
still owns the prepared witness, barrier, exact readback, and activation
check. If a posted transfer fails, the seal fences the old in-memory
indexes rather than submitting the same range again.

This path moves the positioned write, not the full seal. The owner waits
for the transfer with its mutable turn held. The prototype makes a sealed
memory-file copy and uses `splice` for the worker transfer; it does not
establish a lower copy count or a throughput gain. Admission covers only
selected, bounded prefixes on local file-backed singletons. Fixed worker
width and a maximum frame size do not bound queued bytes across a node.

## Disposable Linux checks

The fixture used two fresh raw singleton images, ordinary buffered
128 KiB overwrites, a disjoint guard file, and a retained snapshot on each
Pool. It held the first worker before the positioned write. At the hold,
the separate prepared witness had changed; the two normal selector copies
had not. A pilot that required all three sectors to stay byte-identical
failed for that reason. The final fixture tests the witness and normal
copies separately.

| Arm | Observed outcome |
| --- | --- |
| Flag off | Both writers used the existing path and reopened exactly. |
| One WRITE worker | The second writer did not reach a worker or change its selector copies before release. Both writes then synced. |
| Two WRITE workers | The second writer synced before release. The first remained unacknowledged with both normal copies unchanged. |
| Worker process killed | The held writer got `EIO` and did not select a successor. The peer's acknowledged write survived. |
| First Pool owner killed | A fresh read-only import refused while the worker still held the import record. After release the worker wrote the unselected range and dropped custody. The predecessor reopened exactly. |

All ten read-only reopens in the final matrix verified exact live file,
guard and snapshot bytes. The successful hosted peer also exported while
the service was alive. These are process cuts, not power cuts or injected
short transfers. The model checks authority transitions only; it does not
prove correspondence to Rust or replay after a partial raw write.

## A transfer deadline does not release the member

A follow-up takes a claim on the Pool's raw mutation gate before lending
out the member. A successful worker reply lets the Store accept the
transfer only if its member identity, active span epoch, selector
predecessor, next record sequence and staged byte range still match.
Failure after posting fences that owner. The Store does not use a timeout
to retry locally or infer that the worker stopped touching the member.
The Pool still owns the barrier, stable readback and publication.

In two mounted deadline runs, the worker held the prefix before its
positioned write until `fsync()` returned `EIO`. The live owner refused
a later mutation to a disjoint file. The held range and both normal
selector copies stayed unchanged. After the owner was killed, a
read-only import refused while the same worker held the import claim.
The worker then wrote the unselected range. After it dropped custody,
reopen returned the exact old file, guard and snapshot. The peer Pool's
acknowledged write survived. The final matrix repeated all five earlier
arms and added both deadline runs, for 14 exact read-only reopens.

The runtime stays private. The Store now separates posting from joining
but still calls both under the same mutable owner turn. Neither the live
receiver nor the Pool mutation path parks the original request yet. In
particular, the current Pool conflates a busy raw gate with a reopen fence
at some callers; an async caller must keep these states distinct. The
Rocq model checks claim transitions, not Rust correspondence or recovery
from a partial write.

| Item | Revision or SHA-256 |
| --- | --- |
| Private runtime and model | `c5c02d3e0df31888ed36e047cd17d88a1578eb26` |
| Private fixture | `ca2c939d132b9a25f598e2e8cff3ed4d81e12f63` |
| Linux `tidefsctl` | `b5fcd2b677e640839a6964f5cb701cea6ae2eb0378caa910a491b879e5fd7571` |
| Linux WRITE service | `0ca5e283a4eafd40f54d153c01292664828ff99411f1ec731d207e408e89319d` |
| Fixture | `d78ee0ca102d156580e7735a79bf11564a67c825a33820fe9006b03aaf2c2af3` |
| Seven-arm matrix | `d994d5b269dbb6880d6f38dfe2489522f64d16de87e1a93023c9228a55248e71` |
| Rocq compilation and assumption check | `f0532d0e8a885018e887fe9f2fc1415078fabe8f12825919a931ee3c625a3996` |

## Next gate

Carry the active raw-prefix claim out of the mutable owner turn into an
owned checkpoint continuation. Keep the staged range and accounting
unavailable to later publishers until completion. Distinguish a busy
publisher from uncertain publication. A pending transfer must let the
FUSE receiver admit a disjoint request and dispatch a clean read without
letting a later writer overtake root selection. Test that
boundary on the same mount and across independent Pools, then measure
matched foreground and recovery cost against stock TideFS and OpenZFS.

| Item | Revision or SHA-256 |
| --- | --- |
| Carrier base | `d6b329606c6816f98556a494df54336d798387ef` |
| Private runtime and model | `1ad4ff5a82c7a580c96765ec31ea8a5f997ec8fb` |
| Private mounted fixture | `abb621f6504c7f955500317c4ed24a3bbf06fb04` |
| Linux `tidefsctl` | `814ce49c67001d0b577c5119493546ad8e5b610d145cd8e3199b07b1f8dd8a4f` |
| Linux WRITE service | `5fca5fc542d16a71ff659f6ba2ea83591781d867b38aa5c80c2ae86dc167909b` |
| Fixture | `4033863f5bf10410ab145fb780053ba9d2d6b58032fea3243aff00b5c8fe4100` |
| Final matrix | `ac960330efe6019e7fd6f27242cb76a2873d33fbad6a509c1edf5de673b881ff` |
| Selector-sector pilot | `76e6bbdd3f7167d003e7c9e631f690924ce3bdc1f932ff1e5a4c568bfd45f181` |
| Rocq compilation and assumption check | `f0532d0e8a885018e887fe9f2fc1415078fabe8f12825919a931ee3c625a3996` |
