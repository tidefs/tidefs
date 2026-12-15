# TideFS locking and concurrency audit

This audit follows requests from ingress to acknowledgement, recovery, and
resource release. It records source facts separately from design candidates and
performance evidence. The first source pass is pinned to `a6f37ae9d`; the
[Pool writeback and reuse design](pool-writeback-and-reuse.md) still owns
admission and recovery rules. This audit does not change those rules or claim a
new supported mode.

## Findings

For the proposed lock boundaries, implementation order, and acceptance gates,
see the [recommendation](locking-audit-recommendation.md).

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
lease lifetimes remain open for the cache and maintenance passes.

## Local ublk: queue depth is not backend concurrency

Source pass at `9bb266863`. The [standalone named attach](../../apps/tidefsctl/src/commands/block.rs)
supplies `PoolVolumeBackend::open_shared`; the [mounted attach](../../apps/tidefs-posix-filesystem-adapter-daemon/src/live_owner.rs)
supplies `open_mounted`. Both pass `false` for the optional backing-file
io_uring dispatcher. They still use io_uring to communicate with Linux ublk.
Neither the backing-file dispatcher nor the acceptance harness is evidence
about parallelism in these named Pool paths.

1. **Fetch, execute, return.** The [live queue loop](../../apps/tidefs-block-volume-adapter-daemon/src/ublk_control_open/data_queue_io_loop.rs)
   posts a FETCH per `(queue, tag)`. It collects ready CQEs and walks the
   resulting vector in order using one mutable backend. Each iteration reads
   the descriptor, copies a write payload from the tag's kernel buffer (or
   returns read data to it), waits for `process_one_with_buffers`, then
   submits COMMIT_AND_FETCH for that tag. It does not hand storage work to a
   pool of workers. In the [Linux 7.0 ublk contract](https://docs.kernel.org/7.0/block/ublk.html#traditional-per-i-o-commands),
   that command returns the old result and arms the tag for another request;
   its successful CQE can deliver the *next* request. A tag denotes a buffer
   slot, not a persistent mutation ID. A bounded worker design can return
   the result to the task that owns the kernel commands; it need not transfer
   command ownership to each storage worker. Do not equate ring capacity, fetched
   tags, or configured queues with backend operations executing in parallel.
2. **Plain write, overlap, discard.** The [worker](../../apps/tidefs-block-volume-adapter-daemon/src/ublk_control_open/data_queue_worker.rs)
   projects the descriptor to a volume range. Under the owner, [`PoolVolume::edit_block_range`](../../crates/tidefs-pool-runtime/src/lib.rs)
   can read and authenticate the committed map/leaf for a cold range before
   charging capacity and applying its dirty edits in memory. An overlapping
   edit uses the already-dirty leaf; the serial loop orders all edits, not just
   overlaps. Whole-request admission precedes the visible edit. Discard and
   write-zeroes reach the same range-edit mechanism through `zero_blocks`;
   their completion is not a selecting receipt or proof of physical reuse.
   The plain-write path likewise does not guarantee durable success. Separate
   the logical conflict (overlapping blocks, lifetime/geometry) from leaf
   merging and capacity accounting; two disjoint edits to one leaf need to
   merge without a lost update, not necessarily queue behind each other's I/O.
3. **FLUSH and FUA.** `dispatch_flush` validates an empty barrier descriptor.
   On a successful FUA WRITE, the worker calls `flush_barrier` before making
   the write completion ready; a recognized empty FUA write goes straight
   to the barrier. WRITE and FLUSH take separate owner guards, but the live
   loop cannot admit another tag on that backend between the calls. FLUSH
   publishes the dirty volume state, not just one FUA range. Under the
   [Linux block cache contract](https://docs.kernel.org/6.17/block/writeback_cache_control.html),
   a preflush covers earlier completed writes, while FUA must make its own
   write durable before completion. A concurrent backend needs an explicit
   finite frontier for those obligations; compare against the kernel's
   ordering, not CQE arrival order or numeric tag order. Neither promise
   requires an independent read to wait for the barrier.
4. **Clean stop, forced removal, and loss are different.** The mounted
   owner reserves one active export per volume name; different volumes can
   have separate loops, but take the same mounted Pool mutex. Stop closes
   admission for new exports, sets shutdown flags, and waits on a condition
   variable that releases the export-state mutex while waiting. The storage
   loop observes the flag at a loop boundary; a synchronous call already in
   progress does not become cancellable. The drain deadline does not bound
   time inside that call or the final backend flush. The writable clean-close
   report requires completed teardown and final flush; the mounted route
   drops the backend pin before notifying waiters. Numeric `block detach`
   only issues guarded `DEL_DEV` for a dead, untagged slot. It refuses
   local or delegated ownership and every running or recoverable slot.
   Do not count it as a serving-owner flush or as proof of clean export.
5. **Same-boot reconnect is not cold recovery.** The ordinary profile asks
   for `USER_RECOVERY_REISSUE`. The named reconnect path checks the recorded
   disk incarnation, kernel quiescence and geometry before ending user
   recovery. Linux can reissue a request that had reached the former server;
   a mutation may have succeeded before its reply was lost. Persistent
   Pool recovery still selects an authenticated checkpoint under import
   authority; it cannot be inferred from tag reuse or that kernel state.
   What needs verification before parallel dispatch is replay of an
   uncertain range edit versus a later overlapping durable edit and an
   intervening barrier. Do not treat safe duplicate application of a lone
   identical overwrite as a proof of that ordering.

The obvious scheduling gaps are the single inline dispatch lane and a shared
owner that encloses cold range lookup and synchronous publication. A second
queue or a per-volume interval tree alone does not remove either wait. Verify a
held barrier on volume A against cold read and admission on volume B and on a
disjoint range of A. Separately verify same-range overlap, FLUSH/FUA frontiers,
tags closed with work in flight, and exact recovery before and after the
selecting receipt, including lost completion and a reissued request. Measure
queue wait, owner wait, barrier wait, and any forced error separately. Existing
[named-volume recovery evidence](../PRODUCT_BACKLOG.md#local-block-volume-and-shared-transaction-owner)
does not establish these concurrency claims. The later
[owner-loss regression](../../validation/power-cut/README.md) at `f12ec3742`
shows pending work failing on live FUSE and ublk descriptors, with acknowledged
data retained. That covers fail-in-place, not transparent reissue of a
possibly applied mutation. No new carrier test was run for this source pass.

## Local FUSE: adapter lock nesting

At the same pin, [`FuseVfsAdapter`](../../apps/tidefs-posix-filesystem-adapter-daemon/src/fuse_vfs_adapter.rs)
holds an adapter engine mutex across ordinary cold `read` and actual engine
`write` calls. Even a read that can bypass the Pool owner with a parked plan
still enters the engine from inside that adapter guard. The default FUSE
session dispatch remains inline. These are separate serialization points;
neither is the cross-dataset Pool owner.

| Route | Observed acquisition order and blocking work |
| --- | --- |
| Write and append | `dispatch_write_with_request_flags` takes the write-cache reconciliation stripe for the inode and enters the engine under its mutex. The local VFS takes the owner for the mutation. Append keeps EOF selection and write together; ordinary nonappend now goes through `root_file_change`, still under the owner. The adapter stripe is whole-inode (256 stripes, modulo inode number): it also serializes unrelated inodes that collide. It is not a byte-range lock. |
| File FLUSH and fsync | `dispatch_flush` and `dispatch_fsync_file_handle` enter the engine with the reconciliation stripe held. File fsync retries its final engine `try_lock` while holding the stripe; the retry supplies neither fairness nor a bound on storage work after acquisition. A dirty local inode can hold the owner over intent and member synchronization. The VFS's later `wait_for_sync_guarantee` is outside the owner, but still inside the FUSE call's adapter engine guard. |
| Directory and mount sync | `dispatch_fsyncdir` takes the directory stripe. `dispatch_syncfs`, when called, takes **all 256 stripes** before collecting writeback state and later calling `engine.syncfs`. This is a mount-wide cache-ordering stop, distinct from Pool publication. The existence of the method is not evidence that every host kernel's `syncfs` reaches it. |
| Copy and rename | FUSE copies resolve the handle table first, then hold the engine mutex over `copy_file_range`; the local VFS takes the owner in separate scopes for intent, range selection, and data changes. FUSE drops the engine before post-copy dirty-mirror reconciliation. Rename holds the engine across preflight and dispatch; the local VFS separately borrows the owner for namespace mutation and its mounted acknowledgement, which can publish. Replacing the enclosing engine mutex without an equivalent lifetime/atomicity rule for those gaps is not justified by this trace. |

This establishes `stripe → adapter engine → Pool owner` on the listed
ordinary write/sync routes, not a complete lock-order graph. The optional
block-backed adapter branch also takes `block_volume → engine` during dirty
copy-out in file fsync, but that adapter setting is not the mounted named-ublk
export. Before changing either layer, trace the reverse edges through admin,
cache notification, reclamation and disconnect. Preserve stale handle and
cache-generation checks, atomic append, cross-directory rename and overlapping
copy semantics. A source-order edge alone is not evidence of a lock cycle.

### Test one engine turn for file sync

On ordinary Linux FUSE, one file sync already holds its reconciliation
stripe from dirty capture through settlement. But it gives up the engine
mutex between pre-flush and the explicit durability barrier. A request
that wins the gap can make the second acquisition return `EINTR` after ten
10 ms polls, even though no caller interrupted the sync. Try keeping one
engine turn for the two stages. Do not remove the pre-flush, its error
mapping, or the final filesystem sync and guarantee check. Engine contention
before entry already blocks on the pre-flush; it need not start a second
wait between stages. Leave the optional block-volume copy on the established
`block_volume -> engine` lock order. Recheck live Pool obligations in the
final sync as before. Other frontends can change the Pool without taking
this adapter's engine mutex.

Keep dirty retirement outside the engine guard and inside the inode
stripe. No successful pre-flush alone can retire dirty state. Check held
sync versus a same-inode write and an unrelated admin/engine caller, and
assert both original error paths still retain dirty state and identify the
right stage. Test file `fsync` and `fdatasync` using the real Linux mount;
reopen after a cut and compare exact acknowledged bytes. Pair the ordinary
archive prefix through its last directory sync, with the same two fresh
readback passes. Keep the change only if it removes a demonstrated spurious
interruption or materially improves the explicit file-sync pass without
regressing the durable workload or unrelated progress. This experiment
cannot replace the per-close member barrier or qualify OpenZFS parity.

**Result: keep the current path.** On Linux FUSE, both builds returned
`EIO` on the dirty `fdatasync` that hit an injected member barrier failure.
After killing the owner, both fresh writable reads returned the exact
previously acknowledged guard file. This exercised the failure while the
file was still open, not via a later close. It did not reproduce an
interruption from the second engine acquisition. A separate adapter
suite had the same 68 passes and the same optional block-volume fixture
failure (`EINVAL`) on both builds.

Six serial runs, in control/trial/trial/control/control/trial order,
extracted the same 8,192-file Linux source prefix with GNU tar. Both arms
used a fresh raw 12 GiB virtual member, the same Linux 6.8.0-147/QEMU guest
and unchanged FUSE defaults. Every run acknowledged all 8,192 file and
405 directory syncs, then lost the owner and guest. Both fresh writable
passes matched 8,597 paths, the one symlink target, all 31,239,519 file
bytes, and archive modification times. All extractions issued exactly
8,244 guest flushes. Timing is in seconds; negative gain is slower.

| Phase | Control median | Trial median | Median paired gain |
| --- | ---: | ---: | ---: |
| Explicit file sync pass | 5.741 | 5.651 | 1.17% |
| Extraction through final directory sync | 39.759 | 40.421 | -1.46% |
| First list, stat and read after reopen | 10.305 | 10.737 | -6.05% |
| Warm list, stat and read | 9.766 | 9.981 | -2.40% |

The quietest pair took 39.622 vs. 40.200 s through final sync; its
file-sync pass was 5.460 vs. 5.564 s. Do not treat the faster extraction in
the first pair as evidence for an explicit-sync change. The trial does
not change ordinary close materialization or its member barrier.

| Evidence | Pin |
| --- | --- |
| Control source | `tidefs/tidefs@02e9626aec117e3a5921adf80fc8f2651ab94201` |
| Private trial source | `tidefs/tidefs@4b2d35217009bd925dcabc83a859f3ac9cea8d99` |
| Mounted failure comparison SHA-256 | `fb2648b28d2ba4b3e4315260a5466b1318af88439241e9fc780e83e3dc4ab937` |
| Verified six-run timing summary SHA-256 | `0bad941d7a6f1e4fed3038d598536850387fd2425ab1cef8aae09ee8c57855dd` |

## Clustered POSIX: Pool custody, synchronous RPC, and local advisory locks

The `cluster` build separates the two
[FUSE routes](../../apps/tidefsctl/src/commands/mount.rs):
`pool import --cluster --foreground --mountpoint <dir> --devices <members>`
imports under a renewable Pool-owner lease and serves a VFS RPC endpoint.
`cluster fuse-client` mounts a remote frontend with no local import. The
[frontend constructor](../../apps/tidefs-posix-filesystem-adapter-daemon/src/lib.rs)
authenticates the observed owner, then uses the ordinary FUSE adapter over
`VfsDispatchEngineBridge<ClusterVfsRpcClient>`, with the Strict profile
(forced direct I/O), kernel writeback disabled, and noatime. This is not
the separate local canonical-member FUSE adapter. Describe the path as an
implemented carrier, not a fully qualified clustered filesystem.

| Route | Held across the wait | Authority or conflict key |
| --- | --- | --- |
| Read and write | Inline FUSE dispatch enters the frontend engine mutex. `ClusterVfsRpcClient::dispatch` then takes the shared `ClientState` mutex through send, receive, and any same-owner reconnect. Writes also enter via their FUSE cache reconciliation stripe. On the owner, `run_owner` walks sessions and processes a request synchronously; its dispatch takes the owner engine mutex and the local VFS borrows the Pool owner. A slow member can therefore delay other authenticated clients, even if the frontend paths and files are disjoint. | The client resolves a handle; the owner checks the request against the configured writer, dataset, term and epoch, with peer-bound credentials and handle validation. The byte range goes to the local engine, not a distributed range grant. At this pin the client only exchanges inline read/write data (128 KiB threshold); BULK protocol types do not prove a separate mounted data lane. |
| Rename, file flush and fsync | The same client mutex covers each RPC and the frontend engine mutex also covers rename preflight and dispatch. On the owner, WRITE uses the local inode path; RENAME reaches the local namespace and mounted acknowledgement; FSYNC reaches the local intent and commit path. Responses are sent after the engine dispatch returns, not while holding its mutex. A successful buffered WRITE is not proof of durable publication. | Namespace changes need consistent parent/name and inode ordering. File durability needs the exact dependency frontier, not a distributed byte lock on the entire Pool. A slow rename publication or fsync occupies the same owner loop as unrelated reads. |
| `GETLK`, `SETLK`, `SETLKW`, `flock` | FUSE requires POSIX/flock capabilities, but the adapter invokes its own `Arc<Mutex<DaemonLockDispatch>>`, one per frontend. Nonblocking calls take that mutex; a blocking request spawns a reply thread, registers under the mutex, and waits off it. Waking overlapping waiters makes them retry rather than awarding the lock in queue order. Interrupt/shutdown can cancel the registered waiter. | The table is keyed by local inode and advisory owner/range, not a cluster grant. Two frontends do not share it. This does not mean mandatory range exclusion for reads and writes, nor does it provide cross-client advisory conflicts. The mounted RPC client does not map `GetLk`, `SetLk`, or `SetLkw`; its unsupported operations return `ENOSYS`. The separate LOCK forwarder and server-side VFS_RPC `LockSet` arm are not reached by these FUSE callbacks. |

Trace points: [FUSE handlers](../../apps/tidefs-posix-filesystem-adapter-daemon/src/fuse_vfs_adapter.rs),
[local advisory table](../../apps/tidefs-posix-filesystem-adapter-daemon/src/lock_dispatch.rs),
[client dispatch and pending RPC](../../apps/tidefs-posix-filesystem-adapter-daemon/src/cluster_vfs_rpc_client.rs),
[owner loop and engine dispatch](../../apps/tidefs-posix-filesystem-adapter-daemon/src/cluster_vfs_rpc_owner.rs),
[writer and handle validation](../../crates/tidefs-vfs-rpc/src/vfs_engine_bridge.rs),
and the [unwired LOCK forwarder](../../apps/tidefs-posix-filesystem-adapter-daemon/src/clustered_lock_forwarder.rs).
Synchronous handshakes run on the same owner loop that serves established
sessions. A turn visits each eligible session, but this gives no service-time
bound when that turn waits on a handshake, engine, or device. On the frontend,
the idle authority observer also needs `ClientState`, so it is not independent
of slow RPC. The pending RPC checks its deadline; that is distinct from
off-lock progress for the observer and from unmount/join completion.

### Fence and lost-reply boundary

1. **Admission.** The owner loop samples the live deadline and writer fence;
   transport checks session identity and the RPC bridge checks the writer,
   dataset, term and epoch before dispatch. A writer change clears bridge
   handles and replay entries. The owner selects the dataset at mount setup;
   it does not grant inode or extent leases to frontends. Do not equate this
   Pool lease with a per-dataset grant just because the RPC header names a
   dataset.
2. **Apply and publish.** The owner installs a shared
   `ExternalMutationDeadline` in the Pool runtime. `ensure_mutation_allowed`
   checks it at local mutation entry, and `ensure_publishable` checks it at
   canonical root publication entry. Loss of renewal fences that shared
   deadline before the renewal worker needs the Pool mutex to mark reopen and
   signal shutdown. The latter steps can still wait behind member I/O. These
   are process-local checks around a mounted owner; they do not prove each
   write or selecting receipt is checked against an epoch at physical I/O
   completion. Keep the expiry-during-publication cut open for the checkpoint
   pass, together with the actual import/custody proof that prevents a new
   owner from publishing concurrently.
3. **Retry and release.** One reconnect attempt can resend the same pending
   operation to the *same owner incarnation*. The owner keeps a bounded
   in-memory response dedup window; it is not a durable outcome ledger.
   Expiry or a conflicting incarnation fences the client, drops its local
   handle mappings and leads to stale frontend unmount, not transparent
   replay on a successor. Session close in the owner loop removes the
   transport session; it does not itself call engine release for that peer's
   logical handles. Audit how explicit release, same-owner reconnection,
   disconnect without release and writer changes affect remote handle and
   orphan retention. That lifetime must be bounded before multiplying
   concurrently admitted sessions.

The [loopback mounted regression](../../apps/tidefs-posix-filesystem-adapter-daemon/tests/cluster_vfs_rpc_mount.rs)
exercises a real FUSE mount, write/fsync, rename, readback, idle stale unmount,
and fresh mount on a successor. Its authority and Pool member are fixtures;
it skips without `/dev/fuse`. It does not prove a two-host advisory-lock
contract, isolation under a stalled backend, or durable reply dedup. No new
carrier run was made for this source pass.

### What to change first, if implementation is authorized

Start with bounded per-peer admission, dispatch that can return to ingress,
and a separate authority/completion path that cannot be starved by data I/O.
Within one fenced owner, protect namespace/inode/range conflicts and pins at
their real scope before changing distributed ownership. Do not send a remote
lease RPC per uncontended small write. If cross-client advisory locks are
added, use a separately budgeted waiter table keyed by stable dataset and
inode incarnation, owner, and range. Specify cancellation, disconnect, epoch
change, and precedence for older conflicting waiters; do not make those locks
mandatory for ordinary I/O or wait for unlock while holding a data-plane
guard. Test with two mounted peers: hold a barrier or stall a reply for one
peer, show unrelated progress for the other, test overlapping advisory
conflicts separately, and verify exact results across owner loss and a retry.

[CephFS's inode capabilities](https://docs.ceph.com/en/squid/cephfs/mdcache/)
and [OSD epoch barrier](https://docs.ceph.com/en/squid/cephfs/eviction/#background-blocklisting-and-osd-epoch-barrier)
are useful distinctions: clients can reach data servers directly with scoped
permissions; a forced handoff must also fence stale data-plane access. Ceph
keeps that rare epoch barrier global rather than turning it into ordinary
per-inode locking. This comparison does not imply TideFS has direct cluster
data I/O or that narrower remote range grants are the first useful change.

## Canonical clustered block: holder, voter, and member boundaries

Source pass at `e71d082a3`. [`block attach --cluster` and `block attach-reader`](../../apps/tidefsctl/src/commands/block.rs)
select the [delegated quorum path](../../apps/tidefsctl/src/commands/block_quorum.rs),
not the POSIX Pool lease or the standalone named-volume runtime. Each voter
opens its own canonical member and journal for one bound Pool/volume domain.
The voter log admits a fixed three-voter genesis. Election within that roster
is implemented; membership replacement is not established by that code.

### Write, exact receipt, and subsequent read

1. **Holder and ublk.** The [delegated device](../../apps/tidefs-block-volume-adapter-daemon/src/delegated_device.rs)
   uses the synchronous ublk loop with one queue at depth one, 4 KiB requests,
   and a fresh device rather than kernel reissue. The writer pins the grant
   for the life of the device, and [`BlockQueue`](../../crates/tidefs-pool-log/src/write_rpc/block_queue.rs)
   keeps one pending operand: grant, operation serial, predecessor root,
   block offset, and exact bytes. It does not derive operation identity from a
   kernel tag. The owner thread waits for `write_routed` before replying, so
   disjoint writes do not overlap. If the result is uncertain, it checks
   exact receipts on voter routes before any resend of that same operand.
   The Linux and clustered guest writers share the bounded recovery path.
   Expiry leaves the write pending, and an observed recall closes the gate
   for new submissions even while the holder can still check receipts.
   A pending write also prevents a read/flush on that queue. Plain WRITE
   completes only on a matching committed result. FLUSH checks the settled
   queue/root rather than flushing a dirty kernel-facing device cache. The
   queue returns its committed index internally; Linux sees success or error.
   FUA must not succeed ahead of its own WRITE.
   Write-zeroes is an exact zero write; discard is refused in this backend.
2. **Journal, committed apply, and Pool receipt.** Authenticated
   [`Voter::peer_write`](../../crates/tidefs-pool-log/src/voter.rs) checks
   ingress identity or returns an existing exact receipt, then submits a
   new record with `client_write`. The [`LogStore` mutex](../../crates/tidefs-pool-log/src/disk.rs)
   encloses append and sync and durable journal-boundary updates. This is
   separate from the [`Machine` mutex](../../crates/tidefs-pool-log/src/machine.rs),
   which encloses a batch of committed apply operations. Under the latter,
   [`Volume::apply`](../../crates/tidefs-pool-log/src/volume.rs) checks dedup,
   the currently open writer grant and leaf identity, and the predecessor
   root. A closed grant or wrong root does not authorize mutation. First-time
   [canonical apply](../../crates/tidefs-pool-log/src/canonical.rs) prepares
   and publishes through [`PoolRuntime`](../../crates/tidefs-pool-runtime/src/replicated_volume.rs):
   the history receipt binds predecessor, successor, term, index and operand
   digest, and the new Pool root selects it. Only then does apply expose the
   write result to the RPC path. Reopen checks the retained publication
   history against the committed log before serving, rather than applying a
   matching already-published write again. Do not equate the grant, log
   commit, applied Pool receipt, or kernel completion.
3. **Cold read through the writer.** The same ublk writer device uses
   `BlockQueue::read_routed` via its last settled root. The
   [writer read RPC](../../crates/tidefs-pool-log/src/write_rpc/writer_read.rs)
   requests exact bytes over TLS. The serving voter first checks a fresh
   majority and applied read floor, then under
   `Machine` checks the open writer grant and leaf, matches the requested
   root and reads the block from its Pool. Read and write apply therefore
   contend on the same per-voter state mutex while doing member I/O. A
   read could not bypass a pending write on this holder even if the two
   requests used different ranges; current replies and later mutations
   carry a single volume predecessor. Giving requests range locks alone
   would neither remove the queue wait nor preserve that predecessor rule.

### Managed read-only path and authority progress

The [managed reader](../../apps/tidefs-block-volume-adapter-daemon/src/delegated_device/peer_reader.rs)
is different from the writer's read route. Each 4 KiB request obtains two
[frame witnesses](../../crates/tidefs-pool-log/src/write_rpc/block_witness.rs)
from a freshly authorized voter. The voter reads the exact grant/root/block
under `Machine` to derive the frame digests. A warm cache avoids payload
movement, not this majority check. On a miss,
[`FrameSink::prepare_block`](../../crates/tidefs-pool-log/src/write_rpc/frame_sink.rs)
looks up the live source/sink pair before a receive. The
[source](../../crates/tidefs-pool-log/src/write_rpc/frame_source.rs) also
rechecks witness and pairing and stages from its applied Pool before posting
the verified frame. Member reads can hold `Machine`, but the guard is not
held across the network transfer. The sink publishes the assembled
private block only under its local grant gate. There is no TCP payload
fallback on this managed read-only route. An uncertain SEND or receive must
drain; a timeout alone does not release its pin.

- **Two admission pools, one read-check lane.** A voter gives control and
  data four credits each, but both await `ReadChecks::in_flight` before calling
  OpenRaft's [`ensure_linearizable`](https://docs.rs/openraft/0.9.24/openraft/raft/struct.Raft.html#method.ensure_linearizable).
  The two-second timeout includes waiting for the lane. Each admitted call
  checks leadership at a fresh majority and waits for apply; there is no
  reusable result. An insufficient canonical round keeps its admission
  credit but releases the lane before the next fresh check; the pause and
  lane reacquisition spend the original deadline. Control credits prevent
  data from occupying its slots but do not give recall priority on the
  shared lane. The lane is not the `Machine` mutex: the checked local block
  copy comes afterward. Slow apply
  can still delay both classes through the applied floor or the machine
  mutex. This shows a shared wait, not proven indefinite starvation.
- **Return is a protocol, not a local unlock.** The device has an independent
  [recall poller](../../apps/tidefs-block-volume-adapter-daemon/src/delegated_device.rs),
  but setting its stop flag cannot cancel a backend call already in progress.
  An orderly handoff waits for device and consumer teardown, definite provider
  completion where applicable, and a separately committed grant return.
  An open Linux descriptor or uncertain provider work can retain the grant
  and block a queued writer until timeout/withdrawal. Preserve that fail-closed
  result; the performance goal is progress for unrelated work, not treating
  an elapsed deadline as proof of return.
- **Evidence and native boundary.** The [clustered ublk histories](../../validation/clustered-ublk-cut/README.md)
  include installed-package restart and separate warm/cold minority cases.
  The [warm-minority result](../PRODUCT_BACKLOG.md#cluster-custody-operator-services-and-recovery)
  records warm reads without new RoCE traffic and refusal of a cached block
  after losing majority; one of three runs did not reach reader attachment.
  This is not a fairness or parallel-I/O test. The native local
  [block writer](../../crates/tidefs-block-kmod/canonical_rw.c) uses one blk-mq
  hardware queue and an ordered workqueue for canonical member mutations.
  It shares the media contract, not the holder, voters, or managed read path.
  Do not count local native flush/reset evidence as clustered native support.

### Where a quorum block write spends time

The Linux ublk and LiteX card writers both use `BlockQueue::write_routed`.
On `tidefs/tidefs@6112edc830` plus private timing probes, the
[existing recovery runner](../../validation/clustered-ublk-cut/README.md)
issued 32 aligned 4 KiB writes through Linux ublk, then synced. It used
Linux 7.3.8, three nested KVM voters and 192 MiB member images. With
tracing off and on, the same binary returned the grant, refused an
attachment to one voter after the cut, and recovered all 32 blocks after
all three voter kernels restarted.

| Interval on the traced run (32 matching writes) | Median ms | p95 ms |
| --- | ---: | ---: |
| Complete holder RPC | 144.632 | 157.736 |
| TCP/TLS setup and peer verification | 3.568 | 5.203 |
| Serving voter: validated request to committed decision | 124.682 | 139.908 |
| Serving voter: canonical Pool publication and receipt | 23.998 | 29.965 |
| Serving voter: journal payload sync | 7.221 | 10.372 |
| Serving voter: append and commit boundary publications, summed per index | 29.442 | 34.434 |

The voter intervals are nested in the holder RPC. The journal timings
observe only the serving voter; they do not separate the time waiting for
the replication quorum from scheduling or storage on a follower. Match by
holder slot, RPC round and committed index rather than comparing wall
clocks across guests. The write-and-sync phase took 4.662 s with probes and
3.090 s without. This short run locates work, not its uninstrumented cost,
and does not replace the matched zvol test or measure the physical card.

Do not prioritize a per-write connection reuse change from this trace. The
journal republishes its boundary once after appending durable bytes and
again after Raft selects the committed prefix. Test whether a cheaper
publication mechanism pays for itself at queue depth one, where batching
cannot help an individual synchronous write. Preserve the same durable
append, vote and commit facts and the separate Pool receipt. Reopen must
ignore an unselected tail, retain every acknowledged index and refuse
damaged selected history. A lost reply must still resolve only the exact
operand; a minority must not complete a new write. Reject any proposal
that changes these outcomes or fails to improve the matched Linux latency.
Keep the remaining decision interval visible; cheaper local boundary
updates alone are not a path to the full target.

#### Prepare one committed block's complete Pool graph

Keep the two journal publications: the one-file prototype could fence an
otherwise recoverable voter if the boundary persisted before the records.
Instead, prepare the changed volume objects, typed root and exact apply
receipt together under the existing Pool owner. The voter still selects
the root and receipt head in the same canonical root update, with the same
final sync and exact replay rules. This is batching dependencies of one
committed write, not batching guest writes or acknowledging them early.

The batch borrows the graph already prepared for the write. It uses
ordinary Data admission and creates no queue, credit pool or persistent
format. A conflicting immutable receipt must fail before staging the graph;
an uncertain selector write must recover the old pair or the exact new pair.
Older software must still read the result. The change removes repeated
publication of individual dependencies, not the remaining serialization
at the writer, quorum, member, or Pool selector. A slower or saturated
member can still dominate latency.

Compare against the installed parent through the same depth-one Linux
block workload. Require exact readback after all voters restart, exact
receipt recovery after losing the leader's reply, and refusal in a
minority. Reject this change if it loses any of those results, changes
the selected bytes, or does not show a measurable latency improvement over
the parent. The earlier diagnostic improved the parent but did not meet
the matched zvol gate. A VM comparison without zvol can validate the change
against its parent, not qualify new guest operations or a physical card.

### Parallelism to evaluate without changing guarantees

- First remove false dependencies: keep bounded request buffers and exact
  intents ahead of the ordered publisher; take a versioned immutable read
  handle under a short guard, then do I/O off the voter apply mutex. Charge
  and release pins even when a client disconnects. Check whether a cohort of
  read requests admitted before the same fresh check can safely share its
  applied floor without letting requests that arrive later borrow stale
  authority. Preserve the observed warm-cache minority refusal.
- Do not pipeline multiple operations by assigning each the current root and
  retrying conflicts. The current write ledger and apply rule expect the exact
  predecessor. Evaluate conflict-aware staging or ordered batches against an
  explicit root/receipt and FLUSH frontier. An uncertain write must not permit
  a conflicting retry under a new ID or make another range's acknowledged
  data disappear after replay. Model dedup and custody across voter restart
  and provider cancellation before changing those semantics.
- On a small host, measure request CPU, retained bytes, TLS/RDMA paths and
  member flushes before adding queues. At scale, measure independent volumes
  and ranges, and reserve service for recall, recovery and acknowledgements
  when the device or a peer is slow. [Ceph routes objects to placement groups](https://docs.ceph.com/en/squid/architecture/#calculating-pg-ids)
  and their respective primaries, rather than requiring one data sequencer
  for the whole storage pool. This is a useful scale comparison, not a reason
  to weaken one volume's observed read/write semantics or ignore the cost of
  an exact checkpoint across shards.

For acceptance, start with a held apply plus disjoint and overlapping I/O,
bounded control and data admission under overload, and exact receipts across
a lost reply. Then verify fresh warm and cold reads at majority loss, recall
with an open consumer or stalled provider, and an exact successor read after
return. Match durability, replication, media, request mix and failure domain
for latency/throughput comparisons. The write trace above does not test
these parallelism proposals.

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
  checkpointing in the comparison. The recommendation also compares the
  OpenZFS filesystem path and TXG handoff; matched saturation remains untested.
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

**Audit complete.** The first implementation slice is an admitted cold child
read at a nonzero offset during an unrelated root writer's held member
barrier. It selects the range at read time instead of using a plan parked
at open. The next local target is independent staged writes with their
durability and reclaim ordering intact. Use the
[backlog](../PRODUCT_BACKLOG.md#locking-and-concurrency-follow-ups) for the
ordered work and the [recommendation](locking-audit-recommendation.md) for
the conflict, fencing, formal model, and matched acceptance requirements.

| Pass | State | Boundary to establish |
| --- | --- | --- |
| Local FUSE and named ublk | Dispatch and main lock paths traced at `9bb266863` | Validate range/frontier and reissue ordering before parallelizing. The cache and maintenance passes trace parked-plan and reverse control waits. |
| Clustered POSIX | Main mounted RPC and advisory paths traced at `284e04985` | Local-only advisory locks and serial RPC are established. Peer handle retirement and expiry during publication have explicit acceptance gaps. |
| Canonical clustered block, local native, and guest | Holder/voter paths at `e71d082a3`; [native and guest inventory](locking-audit-recommendation.md#native-and-guest-boundaries) at `0a5a073cb` | Fixed roster, exact receipt/replay, local and guest custody and queue-stop boundaries traced. A native or guest history does not qualify cluster fencing. |
| Caches, allocator, and members | [Main paths traced](locking-audit-cache-and-allocation.md) at `305c1b2b0` | Parked and active pins, volume root pins, Pool credit, and synchronous raw member scans are distinct. Follow notification/drain reversals in maintenance; trace precise reuse authority in checkpoint/recovery. |
| Checkpoint and recovery | [Raw publication and reuse traced](locking-audit-checkpoint-and-recovery.md) at `0199be249` | Exact receipt selection, final sync, and two-copy raw selector are distinct. Lease expiry during mounted publication lacks downstream fencing evidence. Later exact mirrored retry recovery is recorded separately. |
| Maintenance and control | [Main routes traced](locking-audit-maintenance-and-control.md) at `ea2908768` | Scrub, reclaim, topology, snapshots, status and stop waits mapped. Keep outstanding-custody versus completed-with-error and remote orphan retirement as explicit acceptance cuts. |
| Design synthesis and acceptance | [Recommendation delivered](locking-audit-recommendation.md) | Source-backed comparators, ordered slices, formal obligations and focused causal gates; no implementation, parity, or wider carrier qualification claimed. |

A pass is complete only when it names the carrier, conflict key, lock/queue
scope, waits held across it, downstream authority check, release/cancellation,
and behavior under contention and owner loss. Mark an unresolved edge as
unknown rather than interpreting a helper, test name, or local lock as evidence
that the real carrier uses it.
