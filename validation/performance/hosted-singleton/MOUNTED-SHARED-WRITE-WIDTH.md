# Shared write capacity across mounted Pools

Two separate Linux FUSE Pool owner processes used one host provider's
write lane during a 64 KiB buffered write to an empty file on each
mount. Each Pool had its own fresh 128 MiB disposable file member and
its own import record. The provider was stopped before the first Pool's
marked frame entered `fdatasync`. The fixture then started a fresh
writer on the second mount. Only the provider's write worker limit
changed between the two runs.

| Provider write workers | While A was held | After release or cut |
| --- | --- | --- |
| Two | B's actual frame reached B's member. B's `write` and `fsync` returned, and B exported and cold-reopened with exact bytes before A was released. | The fixture killed A's owner. Read-only takeover of A refused without changing its image while the provider still held A's import record. After the provider stopped, A reopened at its empty predecessor. |
| One | B's write reached its FUSE owner but did not reach its member during the hold. Native guard reads on both mounts returned exact bytes. | Releasing A let both writes finish; both Pools cold-reopened with exact acknowledged bytes. |

B's provider frame was 65,804 bytes at member offset 133,685,248. In
both runs, changing one byte inside that exact frame made B's cold
read-only mount refuse without altering the damaged image. A separate
ordinary append copy could not satisfy recovery. This test stopped a
process, not the storage device or host; it is not a power-loss test.

The private runtime did not change for this trial. It still admits only
marked first chunks into its one-use slots. The guard reads never entered
the provider's read lane. This qualifies shared write capacity across
two mounted Pool processes, not a general allocator, sustained node
fairness, shared mounted read capacity, or matched OpenZFS performance.

| Item | Revision or SHA-256 |
| --- | --- |
| Private runtime and diagnostics | `4ab31f9098c9723a20a9278041debf99f669827c` |
| Private cross-Pool fixture | `0653dd793d40cd8233fce9ed59926f536e49f45a` |
| Linux `tidefsctl` | `933d45660c5415c6eca4e9a36d7c0b004bc05f8af22c3d2d90aca867ab13891f` |
| Linux provider | `1a7fce8578966769e7e2415a28d4ff2cc96f6f6930e3bbf691fe5da3f48a06ab` |
| Retained log manifest | `3d5f6d5674a3888f8ba0ec6b76be9beeff0ea08bf9ea654f33a79de4a2ce5507` |
