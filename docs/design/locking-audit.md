# TideFS locking and concurrency audit

This audit follows requests from ingress to acknowledgement, recovery, and
resource release. It records source facts separately from design candidates and
performance evidence. The first source pass is pinned to `a6f37ae9d`; the
[Pool writeback and reuse design](pool-writeback-and-reuse.md) still owns
admission and recovery rules. This audit does not change those rules or claim a
new supported mode.

## Findings so far

**Ordinary mounted I/O does take an exclusive, per-Pool owner mutex.** It is
not a global lock across unrelated pools, nor is it only a short lock at
checkpoint publication. A filesystem and its attached children share one
`Arc<Mutex<PoolDatasetOwner>>`. `borrow()` takes the exclusive guard and
selects the dataset inside it; `borrow_mut()` calls `borrow()`. Mounted ublk
uses that same owner. A standalone named ublk backend instead uses its own
`Arc<Mutex<PoolRuntime>>`, shared with its control endpoint. Do not equate any
of these process-local locks with an import lock, an advisory byte-range lock,
or a clustered writer grant.

| Path | Acquisition and work covered | Finding | Source |
| --- | --- | --- | --- |
| Ordinary FUSE ingress | The session receives and dispatches a callback inline. The ordinary write callback dispatches the write and replies after dispatch returns. | A slow callback can stop dispatch on its session even if no Pool mutex is contended. Removing the owner lock alone cannot fix this. | [`Session::run`](../../crates/tidefs-fuser/src/session.rs), [`FuseVfsAdapter::write` and `dispatch_write_with_request_flags`](../../apps/tidefs-posix-filesystem-adapter-daemon/src/fuse_vfs_adapter.rs) |
| Local filesystem write | The VFS engine holds the shared owner for `write_file_by_inode`. For `O_APPEND`, EOF selection and mutation are inside the same guard. | Append needs an ordering point for the inode's EOF; it does not need to order unrelated inodes. Distinguish buffering from paths that stage data before the call returns. | [`SharedPoolDatasetOwner::{borrow,borrow_mut}`](../../crates/tidefs-local-filesystem/src/lib.rs), [`VfsLocalFileSystem::write`](../../crates/tidefs-local-filesystem/src/vfs_engine_impl.rs) |
| Local filesystem flush and fsync | The engine borrows the owner through `flush_write_buffer`, `fdatasync_inode` or `sync_inode`. For a dirty inode, `sync_inode` can flush intents, call `do_commit`, and call `pool.sync_all()` before returning. A clean inode can take a shortcut. `wait_for_sync_guarantee` in the VFS method is after the guarded call. | The guard spans real I/O, not merely root selection. Do not count the post-call wait as time under this guard. | [`VfsLocalFileSystem::{flush,fsync}`](../../crates/tidefs-local-filesystem/src/vfs_engine_impl.rs), [`PoolDatasetOwner::sync_inode`](../../crates/tidefs-local-filesystem/src/lib.rs) |
| Eligible cold read on an attached child | `direct_member_read` selects and authorizes a bounded plain range and acquires its member read plan under the owner; eligible I/O runs after release. Other cases fall back to the guarded normal read. | Off-lock I/O does not make selection independent. The [held-member-barrier regression](../../validation/local-read-progress/README.md) recorded an unrelated read waiting behind a writer. The [backlog](../PRODUCT_BACKLOG.md) records the reverse-order overlap win and the remaining selection wait. | [`SharedPoolDatasetOwner::direct_member_read`](../../crates/tidefs-local-filesystem/src/lib.rs), [local FUSE assessment](local-fuse-concurrency.md) |
| Named ublk write and flush | `PoolVolumeBackend` takes the mounted owner or standalone runtime lock for each backend call. `write_blocks` calls range admission/edit under the guard; a plain write is not itself a durable flush. `flush` holds the guard while `PoolVolume` prepares the successor graph, stages dependencies, and publishes through the Pool runtime. | Independent ranges and, on the mounted owner, independent carriers still contend. The shared guard is not held continuously for the lifetime of the export. Ublk queue/tag ordering and FUA/frontier dependencies are the next source pass. | [`PoolVolumeBackend::{write_blocks,flush}` and `lock_pool_runtime`](../../apps/tidefs-block-volume-adapter-daemon/src/storage_backend.rs), [`PoolVolume::{write_blocks,edit_range,flush_inner}`](../../crates/tidefs-pool-runtime/src/lib.rs) |

The confirmed consequence is **head-of-line blocking**, not a proven deadlock
or a quantified starvation bound. Unrelated requests can be forced to wait
for an operation that needs neither their inode nor their range. Spawning more
workers without moving work out of the guard can create more waiters without
increasing useful concurrency. Source-level scope alone cannot attribute a
whole workload's throughput loss to the mutex. Separate ingress wait, owner
wait, CPU, queues, member barriers, and checkpoint publication when measuring.

Follow-up at `7cf3ef397`: an eligible attached-child read can consume a
matching plan prepared at `open` instead of acquiring the Pool owner again at
read dispatch. `take_open_read` checks dataset, inode, handle, generation,
offset, and length. `root_file_change` lets the typed root-file write, flush,
and sync preserve that plan on success, but those operations still take the
same owner mutex via `lock_selected`. General mutable access withdraws the
parked plan. Reads that still need the owner can still wait behind a write.
This does not establish same-session dispatch concurrency. Plan invalidation and
lease lifetimes belong in the next FUSE source pass.

## Boundary to test, not a decision to implement

Keep one recovery-selectable checkpoint order per imported Pool under the
current media contract. **An ordered publication frontier is not a license to
hold a Pool mutex on the I/O path.** A first candidate to evaluate keeps three
separate boundaries:

1. **Logical conflicts.** Shard admission by stable dataset identity, then
   inode or volume and half-open byte range. Expand the range only when the
   update really shares an indivisible extent, dirty buffer, or other overwrite
   unit. Use an EOF conflict for append and an explicit lifetime/range conflict
   for truncate, discard, hole punching, and resize. Handle rename and hard
   links with namespace/object conflicts, not synthetic byte ranges. Acquire
   multi-object conflicts in stable identity order or reserve the entire set
   before acquiring any. POSIX advisory locks do not supply these internal
   correctness guarantees.
2. **Resources and execution.** Give admitted operations bounded credits for
   resident bytes, descriptor slots, and physical space before they own work.
   Use immutable read views with explicit lifetime pins and bounded member
   queues for I/O. A short lock may protect a version or reservation update;
   a slow syscall, network reply, codec job, or worker join must not retain an
   unrelated state mutex. Reserve capacity for barriers, completion, reclaim,
   and recovery so new admission cannot prevent releasing existing resources.
   A queued conflicting writer needs a bounded opportunity to run rather than
   allowing an unlimited stream of newer overlapping reads to bypass it.
   Disjoint ranges should not wait in that conflict queue.
3. **Durability and fencing.** A publisher accepts verified, generation-bound
   deltas and advances a finite dependency frontier. Preparing an unready
   delta must not occupy the publisher or delay an unrelated ready delta unless
   a documented dependency requires it. On cluster handoff, the fence must be
   checked where mutation or publication is actually accepted; a local lock
   or expired timer does not prevent stale remote work. Start by auditing a
   fenced writer per dataset with local range concurrency. Consider overlapping
   remote range grants only if the existing custody, receipts, publication,
   and recovery contracts can reject stale grants and preserved ordering has a
   defined cost. Keep Pool-wide exclusive quiescence for operations that truly
   change the whole Pool's authority, such as export or topology change, and
   account for any unavoidable shared physical queue or durability barrier.

Open design obligations: what reads see before and after acceptance, how to
pin the generation without blocking reclamation indefinitely, the exact commit
and flush frontiers, whether two unrelated ready deltas commute, which resources
are scarce under ENOSPC, and how uncertainty after a receipt or quorum attempt
fences future mutations. Before implementation, prove conflict exclusion and
handoff fencing, acknowledgement/replay equivalence, no early reuse while old
readers exist, and bounded cancellation/resource release. A fairness claim needs
explicit service and failure assumptions; an indefinitely stalled member is
not a scheduler guarantee.

## Comparator sources and matching rules

These examples guide the investigation; they are not performance evidence.

- [OpenZFS 2.3.4 Linux zvol source](https://github.com/openzfs/zfs/blob/zfs-2.3.4/module/os/linux/zfs/zvol_os.c#L267-L305):
  `zvol_write` takes a range lock on the zvol and releases it before the
  synchronous `zil_commit`. It can wait for DMU transaction assignment under
  the range lock. The zvol suspend lock has a distinct lifetime.
  Separate range exclusion, transaction assignment, log durability, and final
  checkpointing in the comparison. The OpenZFS filesystem path and TXG
  saturation behavior still need a separate source pass.
- [CephFS Squid metadata cache](https://docs.ceph.com/en/squid/cephfs/mdcache/):
  clients access data in RADOS, with MDS metadata authority and revocable inode
  capabilities. Different clients can conflict at the inode or metadata lock;
  capability revocation and storage access are distinct costs. Do not infer
  per-byte distributed write locking from those capabilities.
- [Ceph RBD Squid exclusive locks](https://docs.ceph.com/en/squid/rbd/rbd-exclusive-locks/):
  a client holds write authority for an image with this feature enabled, not
  for the whole storage pool. Cooperative handoff drains caches; forced
  takeover depends on storage-side blocklisting. That is a useful custody
  comparison, not evidence that multiple clients write a single image in
  parallel under that feature.

For comparisons, match the carrier and what success means: FUSE file/directory
fsync against the OpenZFS filesystem or CephFS at equivalent guarantees; ublk
FLUSH/FUA against a zvol or RBD at equivalent guarantees. Compare byte-exact
recovery and stale-writer refusal alongside throughput and p50/p95/p99 latency.
Match hardware, CPU/memory, redundancy, checksum policy, cache state, request
alignment and shape, concurrency, and fault scope. Record differences that
cannot be matched, such as bypassing FUSE, or a local disk versus a remote
quorum. Measure both a small software-only host and independent concurrent
workloads across datasets, members, and nodes. Do not trade away durability or
fairness for the headline throughput result.

## Work cursor

**Next: local ublk queue/tag lifetime and FUSE engine-lock nesting.** Start at
[`storage_backend.rs`](../../apps/tidefs-block-volume-adapter-daemon/src/storage_backend.rs)
and trace backwards to the Linux queue loop and forward through `PoolVolume`.
Include plain write, overlapping write, FUA, FLUSH, discard, detach, and owner
loss. In parallel within the source pass, finish the corresponding FUSE
read/write/append/flush/copy and namespace paths. Record every guard held when
waiting for a queue, worker, member, or another guard. No new carrier run is
needed to inventory these paths.

| Pass | State | Boundary to establish |
| --- | --- | --- |
| Local FUSE and named ublk | First pass recorded above | Finish ingress, engine and owner lock nesting, queue order, durability and cancellation. Cover root/child and independent mounted volumes, plus native local entry paths separately. |
| Clustered POSIX | Not traced | Find actual dispatch for advisory locks versus ordinary reads/writes; map vnode/inode authority, revocation, retries, and actual supported carriers. |
| Canonical clustered block and native | Not traced | Trace per-range handoff to placement, voter logging, fresh-majority reads, membership change, old-writer fences, lost replies, and recovery. Separate real carrier evidence from models. |
| Caches, allocator, and members | Not traced | Inventory cache guards and invalidation, allocator/shard lock scopes, pin/unpin, placement I/O queues and per-member serialization. Trace saturation, ENOSPC and stalled devices. |
| Checkpoint and recovery | Initial boundary only | Map exact receipt, barrier and publication dependencies; distinguish immutable preparation, selection, replay, reuse, and owner reattachment. |
| Maintenance and control | Not traced | Trace scrub, rebuild, trim, compaction, reclaim, snapshots, growth, topology, shutdown, and status; identify required progress despite foreground load. |
| Design synthesis and acceptance | Provisional | Check lock order and fairness across all passes; compare sources at matched guarantees, scope proofs, and record the smallest real-carrier tests for implementation. |

A pass is complete only when it names the carrier, conflict key, lock/queue
scope, waits held across it, downstream authority check, release/cancellation,
and behavior under contention and owner loss. Mark an unresolved edge as
unknown rather than interpreting a helper, test name, or local lock as evidence
that the real carrier uses it.
