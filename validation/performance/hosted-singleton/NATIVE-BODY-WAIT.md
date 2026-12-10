# Native FUSE dispatch stops at the file-body barrier

Holding the file-body `fdatasync` inside an ordinary `fsync` stopped
userspace from taking an unrelated open or the first FUSE request of an
unrelated write on the same mount. A second Pool completed `fsync` and
close during the hold. That second Pool ran its own native owner, not a
shared executor. This is a control for the hosted placement path.

## Locate the wait

Build `89d64ab0f` with no runtime changes. Mount a disposable Linux
file-backed raw singleton through foreground `pool import`; do not launch
a host provider. After precreating 16 files, each writer opens its file,
writes 64 KiB, calls full `fsync`, and closes. Each run also syncs the
directory and checks 1 MiB twice on clean read-only reopen. The directory
sync and reopens are outside the traced application window.

Every successful owner member sync in the table matched both a dirty
`fsync` stack and exactly one FUSE `FSYNC` ingress-to-reply interval. The
adapter enters `SharedPoolDatasetOwner::sync_open_handle`, takes the
selected owner, and runs `sync_inode` under it. The bounded file-body
batch can run through `publish_sparse_patch_batch`, or through the
small-file batch under `flush_all_write_buffers`. Both issue member I/O
before selection. The FUSE receive loop does not read the next request
until its inline callback returns. The other syncs include checkpoint
dependencies, selectors, accounting, reclaim, and the final Store tail.

| Clients | Timed owner member syncs | File-body batch `fdatasync` calls | File-body elapsed time | Portion of window inside any owner member sync |
| ---: | ---: | ---: | ---: | ---: |
| 1 | 222 | 16 | 402 ms | 73% |
| 4 | 143 | 15 | 242 ms | 80% |
| 4 | 128 | 13 | 391 ms | 86% |
| 4 | 130 | 15 | 339 ms | 70% |

These are syscall windows, not exclusive disk time or CPU cost. The
instrumented guest had 33–37% steal. The counts do not estimate the
performance of a proposed change, or show that a barrier can be skipped.

## Hold before the body reaches its durability barrier

On the same CLI, the fixture stopped just before the real `fdatasync`,
matching both `publish_sparse_patch_batch` and the raw member's sync
call-site PCs on the admitted member descriptor. A's ordinary WRITE had
already returned. The fixture sampled both selector copies after that
WRITE and before asking for `fsync`; both copies stayed unchanged during
the hold. This does not claim that the body has not been written to the
host cache.

While held, a writer with a pre-opened non-`O_DIRECT` descriptor waited
in the kernel's `GETXATTR` privilege check on its write; another writer
waited in `fuse_send_open`. The target owner had not read either actor's
request from `/dev/fuse` and none of the three actors returned a success
reply from its blocked operation. The independently owned peer Pool
wrote and synced normally in both runs.

| Ending | Observed reply and recovery |
| --- | --- |
| Release the exact body barrier | All three files on the held Pool synced and closed; its two selector copies advanced. Both Pools were killed without export and reopened with all expected bytes. |
| Kill the owner at the hold | No blocked operation succeeded. Both selector copies stayed at the predecessor. Read-only reopen returned all three predecessor files (empty) and the exact guard. The peer was killed after its acknowledgement and reopened with its exact new bytes. |

Read-only reopen compared each file twice. This is process-loss evidence,
not power-cut recovery or an assertion about later selector stages. An
initial fixture sampled the predecessor too early. The retained pair
repeats both arms with the corrected cut and stops owners before waiting
on blocked kernel actors during cleanup.

## Candidate gate

Use this control against the same ordinary workload on the hosted lane.
Moving a blocking call to a worker and joining it in the callback fails
the gate. While A is held, B must get through the kernel's real ingress
(including the privilege check or open) and reach a verified body on the
same member. B must not retire A's reservation or acknowledge an
unselected `fsync`. With both Pools using the **same** provider, verify
independent peer capacity with spare write credit, then hold all write
credit and show the separate read lane still serves the peer. Keep
completion and import custody until terminal release. Check exact bytes,
root and accounting on reopen for preselection, first-copy and
postselection cuts before making a runtime claim. The older private
[hosted barrier result](CHECKPOINT-PREPARE.md) does not qualify this native
file-body call site or current head. Keep selected accounting, reclaim
and raw allocation policies outside this diagnostic change.

The [paired private hosted control](HOSTED-BODY-WAIT.md) now distinguishes
spare write capacity from a saturated shared write lane and tests recovery
with only the second file selected. It used the older hosted runtime; the
current-head port remains open.

## Reproduction pins

Run `compare.py ... native 1` or `native 4` with `--routing --phase-trace
<new-directory> --sync-stacks` inside a disposable Linux namespace with a
private `/run/tidefs` tmpfs. For causal rows run `native_body_hold.py <cli>
release|cut <new-directory>` at the hold fixture revision. No provider
or runtime feature overrides are enabled.

| Item | Revision or SHA-256 |
| --- | --- |
| Runtime source | `89d64ab0f4dca9a2677d68d0ca358871c55ff6af` |
| Workload and tracing fixture | `0ef89de8aa84ed47520b4132443097258e8268c5` |
| Exact hold fixture | `0f500f73608c834870ca70005a0b216f4a4b2bc2` |
| CLI | `79a39f53bddfc7cb9f2afdddb7c4b23a54479a9b68e568a702e2094a73446ce2` |
| Retained log manifest | `4a54e31fc6a1e0935801abf2c0e6aff779115a9b4acd56e9b00d3d4162ff7555` |
