# Locking audit: maintenance and control

This pass of the [locking audit](locking-audit.md) traces the ordinary mounted
paths at `ea2908768`. The later reclaim evidence in `967757415` is noted
separately. A work budget limits how much a batch attempts. It does not
bound time to get the owner, time in member I/O, or time to acknowledge stop.

## Live routes and their wait scopes

| Route | Held through the work | Concurrency consequence |
| --- | --- | --- |
| Explicit `pool scrub`; scheduled segment scrub | The socket routes `pool scrub` **directly** to `SharedPoolDatasetOwner::handle_live_pool_owner_admin_request`, not through the adapter engine. `live_pool_scrub` holds the Pool owner through mounted content selection, read, and verification. Two checksum workers for eligible plain single-member records do not release that guard. Separately, optional `MountedBackgroundScrubService` opens a backing-directory object store and the mount loop ticks it under the scheduler mutex, with a one-record/1 MiB cap. | Worker parallelism is not foreground isolation. The separate scheduled scan is not proof of bounded mounted Pool verification, and its synchronous I/O can delay the mount loop even without the Pool owner. [Dispatch](../../apps/tidefs-posix-filesystem-adapter-daemon/src/live_owner.rs), [mount services](../../apps/tidefs-posix-filesystem-adapter-daemon/src/lib.rs), [mounted content check](../../crates/tidefs-local-filesystem/src/vfs_engine_impl.rs) |
| Idle reclaim and raw inventory checkpoint | On an ordinary writable local explicit-device mount, `MountedIdleReclaim` is best effort. Both work detection and tick try-borrow the owner; they skip busy owners. The tick holds it while advancing a protection traversal or handing off up to 16 queue entries; synchronous receipt I/O can overrun a planning time budget. Raw checkpoint is one branch of the tick and can perform verified prefix replay, copying, sync and selector publication. Close/pressure can drain through synchronous paths. | Under steady contention there is no observed admission guarantee for ready reclaim; a large tick can delay foreground I/O in the other direction. The owed unlink turn between successful checkpoints prevents one local scheduling failure, not all ENOSPC. The scheduler supports a foreground preemption flag, but this mount path installs it without a traced FUSE request producer. Even a working flag is only checked between scheduler units, not during a device call. [Scheduler](../../crates/tidefs-background-scheduler/src/lib.rs), [mounted reclaim](../../crates/tidefs-local-filesystem/src/lib.rs) |
| Replace, rebuild, remove, and repair | The live socket holds the secondary-mount inventory guard across these Pool-wide routes and refuses if a secondary is attached. Inside, the Pool owner stays held across pre-rebuild sync where required, receipt reconstruction, authenticated root reconciliation and topology publication. Resume is separately fenced; missing-member rebuild requires explicit read-only rebuild-only mode. | Roster and placement epoch changes need a real cutover boundary. Copy/verification work need not ultimately hold the attachment inventory or stall every read; separating it requires a pinned predecessor, a stable target identity, and a short checked publication that cannot activate partial repair. Do not equate rebuild-only namespace refusal with a successful hot rebuild. [Admin guard](../../apps/tidefs-posix-filesystem-adapter-daemon/src/live_owner.rs), [topology and repair](../../crates/tidefs-local-filesystem/src/vfs_engine_impl.rs), [Pool lifecycle](../../crates/tidefs-local-object-store/src/pool/mod.rs) |
| Snapshots, volume resize, and admission | Mounted snapshot routes can hold the secondary-mount inventory while selecting a dataset and dispatching to its engine; the engine then takes the Pool owner. Rollback uses that engine across initial sync, daemon generation invalidation, synchronous FUSE notification, replacement, and post-invalidation. Volume lifecycle mutations hold the block-export state mutex through checking active exports **and executing** the mutation closure, including any subsequent runtime I/O. | Some lifecycle conflicts are real (same export, rollback versus dirty pages). Global mount or block-export registry locks across execution make unrelated status, attach, or stop paths wait as well. FUSE notification reaches a synchronous `writev` on the FUSE FD; a lock cycle through the kernel is not proved by that call alone. [Routing and admission](../../apps/tidefs-posix-filesystem-adapter-daemon/src/live_owner.rs), [rollback](../../apps/tidefs-posix-filesystem-adapter-daemon/src/fuse_vfs_adapter.rs), [notification write](../../crates/tidefs-fuser/src/channel.rs) |
| Status, trim, and compaction | Mounted `pool status` takes the engine for `statfs`, releases it, then borrows the Pool for topology and capacity. These are separate observations, neither an independent liveness signal nor an atomic snapshot. Device/property queries can route directly to the Pool. The raw mounted compaction path is the checkpoint above; explicit retention compaction and `discard_unused`/`trim_blocks` are lower helpers, not evidence of an ordinary mounted TRIM service. No live CLI/daemon call to those TRIM entry points was found at this pin. | Give read-only status a bounded, generation-stamped projection that can report staleness during an owner stall. Future physical TRIM must establish the exact device, allocation birth, and nonreuse while a discard is outstanding. Do not reuse the volume's logical discard path as proof of physical release, or hold the Pool owner across a helper's device calls and inter-batch sleep. [Status](../../apps/tidefs-posix-filesystem-adapter-daemon/src/live_owner.rs), [lower trim helpers](../../crates/tidefs-local-object-store/src/pool/mod.rs) |

The [mounted scrub hold](../../validation/mounted-scrub-workers/README.md#separate-the-owner-hold-from-the-member-pin)
separates two waits: a fresh open waits while the owner is borrowed, and
the scrub worker wave's exclusive pin also blocks an already-open read
that could bypass the owner during the manifest read. Moving the worker
does not make the pin shareable or isolate the backing queue. The
[missing-mirror rebuild fixture](../../validation/missing-mirror-rebuild/README.md)
checks a specific recovery carrier, not bounded interference while serving.
The reclaim record `967757415` reports improved unlink handoff and a longer
run still hitting ENOSPC at 447 synced MiB. That run retained fewer filesystem
reclaim entries but ran out of an aligned append window; transaction metadata
retirement is independently tracked. Do not treat all exhaustion as starvation
or try to solve it only by raising scheduler priority.

## Stop, cancellation, and ownership return

- **Mounted export.** `request_shutdown` holds the unmount/secondary inventory
  across normal unmount and secondary join/close; it refuses a failed normal
  unmount rather than using lazy detach as proof. `pool export` waits for a
  separate completion, not just admission of the command. The mount loop
  disables its scheduler, drains attached carriers, stops the clustered RPC
  owner, joins the primary FUSE session, and calls `close_mounted` under the
  Pool owner. That close stops its internal background runtime and can wait
  on final sync and reclaim. The configured grace period does not bound
  those joins, the block-export condition-variable wait, or member I/O.
- **Preserve error distinctions.** The mounted path accumulates carrier-drain,
  RPC-stop, close, label-export and lease-release results. The label-export
  branch at this pin gates on mounted close, not all preceding drain results;
  lease release is attempted in its own later step. This is not a demonstrated
  stale-device failure. Before weakening or splitting the owner, trace which
  drained-with-error results mean revoked I/O versus custody still outstanding.
  A final error reported to the operator is not by itself proof that no
  successor can attach.
- **Admin transport.** The listener spawns a thread per accepted live-owner
  connection and joins those threads when stopping. The per-stream read
  timeout governs reading the request, not the command's lock or device wait;
  reply writes and that wait are separate. A stop request and diagnostics
  need reserved service and bounded admission. Do not authorize an arbitrary
  admin request to hold a lifecycle permit indefinitely.
- **Clustered POSIX orphans.** Explicit remote `Release` dispatches engine
  release and removes the bridge row on success. Engine release may discard
  a parked plan and finalize a zero-link inode on last close. Transport close
  removes the session but does not invoke that branch; writer changes clear
  bridge tables, not engine handles. Multiple same-incarnation sessions are
  intentionally not equivalent to a permanent disconnect. A reconnect grace
  needs bounded handle/owner state and an exact retirement rule; expiry must
  resolve all old handles, not just drop routing entries. Never execute
  release I/O under the ingress/observer lock. [RPC owner](../../apps/tidefs-posix-filesystem-adapter-daemon/src/cluster_vfs_rpc_owner.rs),
  [bridge](../../crates/tidefs-vfs-rpc/src/vfs_engine_bridge.rs),
  [engine release](../../crates/tidefs-local-filesystem/src/vfs_engine_impl.rs)

## What the smaller boundary must prove

Keep lifecycle admission short: reserve a versioned per-dataset or member
transition, stop new conflicting work, then release the registry before
quiescing or joining. Commit the actual change only after validating the same
transition and custody. Give publish, repair, reclaim, retirement and recall
bounded admission and a service share; skip blocked jobs without spending the
last runnable slot on them. Never wait for a member, RPC reply, notification or
thread join while holding a dispatcher or registry another completion needs.
Keep per-member and per-dataset budgets even on a small host with one worker;
increase concurrency with independent work, not the size of an unbounded queue.

Focused acceptance should hold a foreground barrier with a ready reclaim tick,
then hold a maintenance operation while another dataset reads and status or
stop executes. Separate wait-to-start, time holding guards, and time in device
I/O. Add a held opener or lost peer, ensure dirty/unknown state is not silently
released, and verify exact successor bytes and bounded pin retirement after
quiescence. Prove completion under explicit fair-service assumptions; no
scheduler can guarantee a successful write to a failed member. No new carrier
runs were made for this source pass.
