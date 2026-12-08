# Locking audit: cache, allocation, and member I/O

This is the cache and allocator pass of the [locking audit](locking-audit.md).
Source pin: `305c1b2b0`, with the mounted reclaim turn change at `6d74d10cb`
and its fixture at `e29b7b6e7` noted below. The
[Pool writeback and reuse design](pool-writeback-and-reuse.md) still owns
admission and recovery rules;
the [cache invalidation authority](../PAGE_CACHE_INVALIDATION_AUTHORITY.md)
defines the distinction between clean cache generations and dirty ownership.

## Read authority and physical lifetime are separate

| Path | Scope and acquisition | What can wait, and what releases it |
| --- | --- | --- |
| FUSE cached read | `dispatch_read` samples the dataset/inode/range invalidation state, then looks up the daemon whole-file cache using the sampled generation. Eligible clean hits bypass the engine for bytes, although read-atime work may still enter it. A miss can refill only with the checked snapshot; mutation advances the generation and invalidates derived entries. | A cache generation describes **whether bytes may be returned**, not whether a physical offset may be reused. A new asynchronous fill must carry that generation through completion; a stale fill is not made safe by holding a cache mutex during insertion. [Adapter](../../apps/tidefs-posix-filesystem-adapter-daemon/src/fuse_vfs_adapter.rs) |
| Cold direct child read | The selected filesystem, inode, chunk manifest, and exact receipt copies are checked under `SharedPoolDatasetOwner`. Eligible plans are plain, bounded reads on an attached child, not mirrored, transformed, or degraded reads. `MemberReadPlan` bounds file data to 256 KiB–1 MiB, examines up to eight chunk positions, and requires at least two non-hole records. The Pool separately caps planned payload plus receipt bytes at 2 MiB. | Selection itself can read metadata while holding the owner. After selection, eligible payload and receipt I/O runs without that guard; the synchronous FUSE callback and adapter engine guard still wait for it. Format or policy fallback may return to the guarded route. [Owner](../../crates/tidefs-local-filesystem/src/lib.rs), [read plan](../../crates/tidefs-local-filesystem/src/content.rs), [Pool](../../crates/tidefs-local-object-store/src/pool/mod.rs) |
| Parked first-read plan | A read-only direct handle on a `noatime` attached child can leave one offset-zero plan in a shared Pool slot. The plan holds a file description and checked locations, not live allocation protection. The first matching dataset/inode/handle generation, offset and length takes the slot and must reacquire the raw generation. | Ordinary mutable owner access withdraws the plan; selected root-file write/flush/sync may preserve it. Handle release discards a matching parked plan. A nonmatching read can fall back without consuming it. Preserve this distinction when reasoning about idle handles: parking does not exclude other raw readers or reclaim. [Owner slot](../../crates/tidefs-local-filesystem/src/lib.rs), [VFS handle paths](../../crates/tidefs-local-filesystem/src/vfs_engine_impl.rs) |
| Active raw member lease | `RawReadLease` holds a cloned file description, the saved raw generation, and the member's single `HELD` bit. `park` and `Drop` clear the bit; `resume` uses compare/exchange against the saved generation. The read checks the bytes and exact receipt copy. | A concurrent eligible read cannot acquire a second lease and falls back. Ordinary appends are allowed. Inventory checkpoint cannot advance the append window while `HELD`; when it can advance the generation, a stale parked plan cannot reacquire it. This is member-wide exclusion of reuse, not an interval pin or a guarantee of reclaim progress under continuously admitted reads. [Raw lease and checkpoint](../../crates/tidefs-local-object-store/src/store.rs) |
| Open named-volume root | `VolumeReadPin` registers the exact logical root in a small runtime map, separate from export exclusion. Publication advances the writer's pin; dropping a handle removes its entry. Under exclusive runtime authority, reclaim copies detached roots out of the registry mutex, then walks their graphs after releasing that mutex. | Long-lived detached views can retain physical objects without retaining the pin-map mutex. Named ublk still holds its owner through `read_blocks`, including dirty overlays, map/leaf lookup and payload I/O. The logical root pin does not by itself authorize an off-lock read from a raw location. [Volume pins, reads and reclaim](../../crates/tidefs-pool-runtime/src/lib.rs) |

A live raw read can delay reclamation of an unrelated region of the same
member. Removing that broad restriction safely requires an immutable view
that retains **both** the authority needed to choose the bytes and the exact
physical births needed to fetch them. A device FD or a logical object key
alone does not protect against offset reuse, relocation, or a new receipt.
Do not release a physical pin on timeout unless the I/O is known to have
stopped. Set limits on admitted pins, retained bytes, and completion time;
stop admitting new readers to a retiring birth if reclaim needs a turn. A
per-range pin is a design option, not a requirement to build a new lock table
before testing short, generation-bound references.

There is also a reverse control path to preserve. Mounted snapshot rollback
holds the adapter engine mutex across `syncfs`, the dirty-state refusal,
dataset-generation invalidation, kernel notifications, and the engine's
rollback request. It fences daemon cache hits before notification and clears
again after the attempted change to exclude racing refills. This is intentional
current exclusion, not proof of a notifier/engine deadlock. A narrower design
must prevent old misses from refilling and must not drop dirty kernel pages;
it cannot simply move `invalidate_kernel_caches` outside the guard. Trace the
notification and teardown wait graph in the control pass.

## Capacity and member work

| Boundary | Current ordering | Consequence for concurrency |
| --- | --- | --- |
| Shared physical claim | `PayloadClaim::replace` holds the Pool's pending-credit sum mutex through the capacity check and debit. It keeps the old reservation on refusal. `PoolRuntime::capacity_after_claims` derives capacity from Pool stats, raw append credits and sibling claims; it does not reacquire that mutex. Release/drop subtracts the debit. | This nested accounting guard is different from the coarse Pool owner and the member allocator. A reservation is neither memory admission nor an allocated extent. Shorten it with consistent counters or bound reservations, not by reading a free-space snapshot and spending it twice. [Credit code](../../crates/tidefs-pool-runtime/src/pending_payload.rs), [runtime capacity](../../crates/tidefs-pool-runtime/src/lib.rs) |
| Dirty named-volume edit | A new dirty leaf can need the committed map/leaf read before `claim.replace`. Only after admission does `edit_block_range` install all the requested dirty edits. A hot leaf can use its existing base. File writes use the same mounted runtime for physical admission, though filesystem quota and dirty memory are separate constraints. | Cold-range I/O, leaf merging and Pool capacity accounting are different waits. Preserve whole-request refusal and older edits on ENOSPC. Independent ranges can prepare off-lock using a pinned base, then merge and revalidate the state at a short admission boundary. Two edits under the same map node do not necessarily conflict in bytes. [Runtime](../../crates/tidefs-pool-runtime/src/lib.rs), [filesystem](../../crates/tidefs-local-filesystem/src/lib.rs) |
| Ordinary raw batch | `put_prepublication_batch_and_dependent` builds per-member credit, reserves receipt room and generation capacity, then stages the batch. `sync_prepublication_batch` and `Pool::sync_all` iterate members synchronously. A quiet singleton can reuse a complete dependency seal; other cases require the applicable Pool barrier. The outer mounted operation still holds the owner. | Local per-member state is not a set of independently scheduled queues on this path. One slow member can occupy the owner and delay another dataset's cold read or admission. A barrier really waits for the required durable set, but payload placement and member sync need not share one dispatch lane with unrelated reads. Preserve exact receipts, reserve, and fail-closed error handling before moving I/O. [Pool placement and barriers](../../crates/tidefs-local-object-store/src/pool/mod.rs) |
| Raw append pressure and reclaim | Usable raw credit is bounded by the append window, reserve, redundancy and receipt placement width, not just logical free space. Online checkpoint refuses a held raw generation or unsettled lower-layer state; it changes physical reuse eligibility. At `6d74d10cb`, a completed raw checkpoint now owes mounted namespace reclaim a turn when its queue is pending. `e29b7b6e7` exercises that order with real objects in a fixture. | A turn between repeated checkpoints does not bound wait on the owner, or prove progress under continuous read pins, sustained foreground load or a stalled member. Distinguish no physical credit, duty to finish a publication, and reclaim work that has to run to restore credit. Never spend the publication reserve to feed ordinary writes. [Raw member](../../crates/tidefs-local-object-store/src/store.rs), [mounted idle reclaim](../../crates/tidefs-local-filesystem/src/lib.rs) |

The [mounted read-progress fixture](../../validation/local-read-progress/README.md)
is evidence for the narrow overlap between an admitted child read and a root
writer. The [backlog](../PRODUCT_BACKLOG.md#shared-pool-read-cost) also records
a warm named-ublk gap where the guest member made no timed block reads. That
does not attribute the gap to a mutex, media, or one map lookup. Keep separate
intervals for cache hit/miss, checked map traversal, owner acquisition, credit
wait/refusal, member queue wait, data I/O, and barrier time.

For comparison, [OpenZFS 2.3.4's metaslab code](https://github.com/openzfs/zfs/blob/zfs-2.3.4/module/zfs/metaslab.c#L5047-L5078)
records physical frees under a per-metaslab mutex, distinguishes freeing from
checkpointing, and still relies on the shared transaction/configuration
boundary. This is evidence that allocator synchronization and shared durability
need not have the same scope, not evidence that ZFS avoids all shared waits.

## Focused acceptance after a change

- Hold a member operation while another dataset reads an unrelated range, and
  while a same-file reader races a rewrite. Exercise active and parked plans,
  explicit close, bad receipt, rollback, and a forced generation change. No
  stale cache fill or early physical reuse is permitted.
- Drive two dataset writers at append pressure with a dirty volume and an open
  detached view. Check exact refusal without a partial edit, reserved-space
  isolation, bounded retirement progress, and recovery of every acknowledged
  write after interruption. Test small memory and stalled-member cases; do not
  treat unbounded in-process queueing as progress.
- Model and check the transition from visible view to retiring birth to reusable
  allocation. The later checkpoint pass must pin the precise selecting receipt,
  readback, and crash authority for that transition. No new carrier run was
  made for this source pass.
