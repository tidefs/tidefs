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

## Next gate

Separate the active raw-prefix lease from the mutable owner turn before
posting. The lease must keep the staged byte range and its accounting
unavailable to later writers until terminal completion. A pending transfer
must let the FUSE receiver admit a disjoint request and dispatch a clean
read without letting a later writer overtake root selection. Test that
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
