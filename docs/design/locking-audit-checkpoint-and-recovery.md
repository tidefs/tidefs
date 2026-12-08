# Locking audit: checkpoint selection and recovery

This pass of the [locking audit](locking-audit.md) traces the ordinary raw Pool
at `0199be249`. It covers a synchronous directly attached singleton, a healthy
replicated mirror, and the mounted POSIX lease boundary. It does not derive
an erasure-coded degraded-write, native guest, or voter recovery contract
from these paths. The [Pool writeback and reuse design](pool-writeback-and-reuse.md)
remains the authority for intended ordering.

## One publication order, several separate waits

The durable catalog composition is one Pool root under a stable key. The
filesystem and named volume publish typed dataset roots; neither decides that
an appended raw record, by itself, is the committed Pool. Ordinary mounted and
standalone carriers still hold their respective owner guards across the calls
below, including the member barriers. The need to order the selected Pool root
does not show that unrelated request preparation needs that same guard.

| Stage | What the code orders | What can succeed or fail here |
| --- | --- | --- |
| Prepare dependencies | Filesystem fsync can flush intents and call `do_commit`, then the [filesystem persistence path](../../crates/tidefs-local-filesystem/src/persistence.rs) submits typed filesystem and snapshot roots to the runtime. On the raw filesystem path `publish_root_with_required_dependencies` plans a combined append, including successor root capacity. Named-volume flush prepares its dirty range graph and typed root; on the single-copy raw batch path it stages those dependencies before `publish_prepared_dataset_root`. These are distinct callers of the same Pool authority, not two on-disk catalogs. | Dependencies may be durable without being reachable. A quiet singleton can reuse the batch's verified seal at the exact member frontier; pending Pool-wide work, unsupported topologies or missing seal still require the applicable barrier. This is not permission to skip the root's selecting receipt or final sync. [Runtime](../../crates/tidefs-pool-runtime/src/lib.rs), [placement batch](../../crates/tidefs-local-object-store/src/pool/mod.rs) |
| Write the candidate | The next Pool generation composes the prior catalog plus typed updates and records member frontiers **before** its own root record. The replicated placement path retrieves the rollback bytes, then writes the root payload to its targets. The directly attached synchronous singleton uses the receipt-only fast path: write and verify the exact prepared root without another private raw commit-group record for that root. | A power cut or error after payload append need not make the candidate reachable. Every still-selectable predecessor must remain readable, including when a newer raw append shadows its key. A same-key retry with different bytes is not equivalent to exact reuse. [Root planning and placement](../../crates/tidefs-local-object-store/src/pool/mod.rs) |
| Select through placement authority | The immediate receipt path checks receipt replay authority and generation reservation, writes the receipt to the authority roster, syncs its members, and verifies the published copies. On returned error it attempts restoration of the previous copies, including the failing write slot. A host crash need not execute that restoration. | The earliest cold selection of the successor is when the required durable receipt and exact payload/graph are present, not when a host learns the result. A verified prepared root is not the selection point. A healthy mirrored reopen with incompatible current receipt versions refuses; it does not vote for the numerically newest copy. [Strict receipt publication/observation](../../crates/tidefs-local-object-store/src/pool/mod.rs) |
| Finish and acknowledge | `finish_root_publication` calls `sync_written_root` (`Pool::sync_all`), then installs the in-memory successor. Only after the runtime returns success does volume flush advance its read pin and clear the dirty ranges/claim. A mounted file sync may still have its own additional barrier or guarantee wait before FUSE replies. | Once the root attempt has started, publication or final-sync error can mean **unknown**, not clean rollback. The runtime sets `publication_requires_reopen`. The combined filesystem path reports pre-root dependency failure separately when `root_write_started` is still false; lower-layer append/receipt uncertainty may independently fence the Pool. [Runtime finish and fencing](../../crates/tidefs-pool-runtime/src/lib.rs), [filesystem sync](../../crates/tidefs-local-filesystem/src/lib.rs) |
| Recover | `PoolRuntime::open` loads the strict current receipt and its exact bytes before decoding the catalog; checks member frontiers, typed root content, snapshot/clone lineage and any replicated binding; only a genuinely empty composition is opened without a root. The canonical-root read can recover the exact retained raw predecessor when an indexed replacement has a different length/digest or known checksum mismatch under the supported raw-read conditions. | Still-old receipt resolves to the retained predecessor, even if a different successor payload reached media. All required new receipt copies plus exact data can select a successor whose reply never arrived. Unverifiable authorities fail closed: do not infer an empty catalog, ordinary retry, or acknowledged loss from a refusal. [Strict raw predecessor read](../../crates/tidefs-local-object-store/src/pool/mod.rs), [runtime reopen](../../crates/tidefs-pool-runtime/src/lib.rs) |

Follow-up `35ed08746` lets the strict receipt barrier reuse the synchronous
receipt append's own flush on a quiet singleton at the exact frontier.
It retains receipt readback, rollback on failure, and the final consumer
barrier. It does not merge preparation, selection, and acknowledgement.

The [ordinary singleton fixture](../../validation/power-cut/README.md#ordinary-fuse-cut-before-the-pool-root-receipt)
kills the guest after actual root-payload sync but before the placement receipt.
Reopen verifies both predecessor files, accepts another file, and checks all
three again from a read-only mount. The
[healthy mirror fixture](../../validation/power-cut/README.md#ordinary-mirrored-pool-guest-loss-after-both-carriers-sync)
covers guest loss after both the file and volume sync, in both sync orders.
It does not cover every interruption inside receipt publication. In the
[recorded interrupted-mirror file retry](../PRODUCT_BACKLOG.md#local-filesystem-repeat-the-source-tree-gate)
(`15afda328`), acknowledged file and volume bytes remained readable; a later
file sync refused a conflicting receipted object key while the volume synced.
That was a progress/refusal case, not evidence of acknowledged data loss.
Follow-up `796f8ba91` chooses a new version on that exact conflict without
overwriting the earlier birth or retrying unsafe I/O errors; `afb298b60`
records writable mirror recovery on the original reproducer and fresh cuts.
This does not settle degraded, deduplicated, or physical-power-loss cases. The
[receipt model](../../proofs/local-root/ReceiptedCheckpoint.v) distinguishes the
old and new state with an exact receipt. The mirrored-prepare theorem assumes
a common valid receipt and retained predecessor on both members. It does not
prove mirror receipt election, device barriers, retry or fencing.

## Retire a birth before making its bytes reusable

Physical selection is separate from semantic root selection. The Pool queues
retirement for the exact old placement and receipt generation; snapshots,
clones, old recoverable roots, detached views, and active member reads can
still retain that birth. A tombstone or a dropped claim is not free space.
The [singleton inventory projection](../../crates/tidefs-local-object-store/src/pool/mod.rs)
can exclude eligible retired records only when the current indexed root
itself matches the verified receipt. It deliberately does not use import's
fallback to retained root history: when an unreceipted replacement shadows
that root, the history is still necessary. Do not generalize this singleton
projection to a mirror with unresolved receipts or every device topology.
Follow-up `f2024c34e` makes the verified inventory selection, rather than a
per-replacement retirement row, own retirement of the singleton's canonical
root and receipt history. It preserves those births at append time; it does
not let a successful root receipt alone release the predecessor's space.

The [raw checkpoint](../../crates/tidefs-local-object-store/src/store.rs)
checks the active read generation and pending state before building an
inventory. It syncs the old prefix, replays it to verify the exact index and
retirements, copies retained records outside the successor range where needed,
and verifies relocated bytes after their sync. It stages the inventory,
descriptor, and empty successor window before selecting it. The
[selector](../../crates/tidefs-local-object-store/src/store/raw_span.rs) writes,
syncs and reads back both copies in order before admitting successor appends
or installing the projected index. Recovery can choose a newer valid selector
with the proper predecessor link after a partial transition; this is not
permission for a live writer to append after only one copy. Keep the prior
inventory and exact locations through selection; a new append window has its
own record epoch. A concurrent read either owns a held generation or must
revalidate before using the old offsets, as described in the
[cache and allocation pass](locking-audit-cache-and-allocation.md).

## Mounted POSIX lease expiry is not a storage fence

The clustered mount path validates the lease and its remaining local validity
at import, then uses ordinary host import custody and installs the shared
`ExternalMutationDeadline` in the runtime. The [host import path](../../crates/tidefs-pool-import/src/lib.rs)
serializes short PID-record changes with a host-local directory flock; that is
not a cross-host media fence. [`ensure_mutation_allowed`](../../crates/tidefs-local-filesystem/src/lib.rs)
and `ensure_publishable` refuse expired authority at entry. `publish_root`
checks again after separately staged dependencies, but the combined filesystem
path checks in `publish_metadata_with_roots` **before** the combined plan and
staging. Neither the immediate placement-receipt loop nor the final member
barrier takes that lease deadline as an input. An atomic local fence can stop
new work but does not cancel member I/O already issued or select a safe cutoff
between the first and last receipt writes. The
[lease authority](../../crates/tidefs-cluster/src/pool_owner_lease.rs) expires
and can replace the grant; the local lock and placement epoch do not prove
that every earlier I/O on shared media was drained before replacement.

This is an unclosed contract edge, not a demonstrated concurrent-writer
failure. Before allowing an off-lock publisher or new cross-host takeover,
show that old physical work cannot be accepted into a new authority's
reachable generation. Choose an exact downstream fence, or require proof
of quiescence and media custody before replacement; checking a timer again
before one syscall is not a substitute. Keep the voter-backed block contract
separate: its committed entry and grant checks are not exercised by mounted
POSIX receipt publication.

## Implications for reducing lock scope

- Retain one ordered selection lane per Pool under the current format. Stage
  immutable objects and member work using bounded credits outside that lane
  where the lifetime and receipt rules permit. Compose ready deltas against
  the actually selected predecessor; do not install two roots independently
  or make all readers wait for a delta that is not ready to publish.
- Give data, fill, commit, recovery and retire their own bounded resources.
  Preserve prior-view read pins and the reserve needed for rollback and
  selector writes. At a small host, watch retained bytes, barriers per commit,
  and CPU; at high concurrency, watch publication cohort age and progress for
  small, unrelated operations while another dataset or member is stalled.
- Before changing behavior, check the interleavings at dependency seal,
  payload sync, each mirror receipt, final sync, and each raw selector copy.
  Include lease expiry during an already admitted append and after a receipt,
  exact cold retry, and concurrent disjoint and overlapping operations. The
  invariants are old-or-new exact selection or explicit refusal, no early
  acknowledgement, no stale-authority publication, and no reuse before every
  admissible root or active view releases that birth. No new carrier run was
  made for this source pass.

For comparison, OpenZFS 2.3.4 hands a quiesced group to its
[sync thread](https://github.com/openzfs/zfs/blob/zfs-2.3.4/module/zfs/txg.c#L552-L582),
releases the transaction-group state mutex before `spa_sync`, and uses
[redundant uberblocks for import selection](https://github.com/openzfs/zfs/blob/zfs-2.3.4/module/zfs/vdev_label.c#L1490-L1524).
That supports separating selection order from ordinary work. It does not
make an uberblock, a TideFS placement receipt and a synchronous log
acknowledgement equivalent. Compare complete replay and caller durability at
matched fault scope, not the number of root writes alone.
