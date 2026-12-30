# TideFS Architecture

> TFR-019 authority classification: Current spec (scoped). See
> `docs/DOCUMENTATION_AUTHORITY_REGISTER.md`.

This document is the current source-ownership map and architecture verdict for
all four Product Contract modes. Its implemented source map is most complete
for the selected local mounted-filesystem carrier; the cross-mode sections
below select the target owners that later block and clustered carriers must
reuse rather than building parallel stores. Check the workspace manifests
and actual carrier call paths before relying on a source description.

This map is not a capability claim. TideFS remains pre-alpha and does not claim
production readiness, POSIX completeness, kernel residency, complete block or
cluster modes, performance validation, or superiority to another filesystem.
Ordinary development comes from the product contract, this architecture,
current source, and the [product backlog](PRODUCT_BACKLOG.md#delivery-order). Claims and generated claim
output apply only when deciding what TideFS may publish; they do not select or
block ordinary implementation work.

For the proposed replacement of whole-Pool working sets and serialized
I/O, see [Storage engine from the operation down](#storage-engine-from-the-operation-down).
For the existing implementation, see the [source map](#current-runtime-and-authority-map).

## App Entrypoints

| Path | Source role |
|---|---|
| `apps/tidefs-posix-filesystem-adapter-daemon` | Selected local FUSE carrier library; the binary retains only development test orchestration and has no local mount runtime. |
| `apps/tidefsctl` | Selected local operator lifecycle and status carrier. |
| `apps/tidefs-block-volume-adapter-daemon` | Retained ublk transport and development backends. It is not a second storage engine or operator lifecycle authority. |
| `apps/tidefs-storage-node` | Retained cluster transport and ownership substrate. It must consume the shared Pool-backed runtime; its current directory roots and side files are not a clustered storage format. |

The app list describes binaries present in the workspace. It is not release or
operator-readiness evidence.

## Selected Local Mounted Architecture

The selected first architecture is one foreground owner process reached through
`tidefsctl`. The dependency direction is:

1. `tidefsctl` owns command parsing, lifecycle sequencing, and truthful status.
2. Pool scan/import owns device discovery, highest-complete topology/lifecycle
   label agreement, import exclusion, activation, and export. Activation and
   export preserve the selected roster and lifecycle extensions; this layer
   does not own filesystem transaction replay.
3. `tidefs-local-object-store::Pool` is the only durable object/device I/O
   authority below the filesystem.
4. One `PoolDatasetOwner` in `tidefs-local-filesystem` owns the already-open
   `PoolRuntime` beside one `FilesystemDatasetEngine` under a single
   `SharedPoolDatasetOwner` lock. The runtime owns catalog/typed-root
   publication; the filesystem engine owns its transaction state, committed
   filesystem-root selection, replay, and reopen semantics.
5. The dataset-scoped inode authority selected by
   `docs/INODE_NAMESPACE_AUTHORITY.md` owns durable dataset, root inode, inode,
   and directory identity. The selected mounted carrier does not attach a
   second namespace or an inode-table durability projection. The unattached
   `tidefs-namespace` package and its validation-only self-smoke were removed;
   inode-table state may remain only for a distinct consumer or derived
   reference projection.
6. `VfsLocalFileSystem` is the mounted semantic authority. It translates VFS
   operations into the filesystem dataset engine through the shared Pool
   owner without another namespace, Pool runtime, or recovery decision.
7. `FuseVfsAdapter` is a thin kernel projection. It owns FUSE handles, lookup
   references, cache projection, replies, and unmount integration, but no
   durable inode, namespace, root, or transaction truth.
8. The live-owner endpoint projects status and bounded administration from the
   same already-open `SharedPoolDatasetOwner`. Pool properties, live integrity,
   and device status/removal/replacement use that neutral handle directly
   instead of VFS dispatch. Mounted block I/O borrows its `PoolRuntime`
   directly for each bounded operation. The endpoint is not a second store
   opener.

The selected carrier path is:

`tidefsctl pool create` -> `tidefsctl pool import --devices` -> pool label/import
admission -> `run_mount` -> `PoolDatasetOwner` -> `FilesystemDatasetEngine` ->
`VfsLocalFileSystem` -> `FuseVfsAdapter` -> mounted path.

On clean shutdown the mounted owner drains the carriers, joins the FUSE
session and closes the mounted engine. It retires the live-owner endpoint
**before** exporting the labels, while it still holds the Pool claim.
Crash recovery reopens the same devices and selects the newest complete
Pool-backed filesystem root before accepting mounted work.

### Finish one local Pool export

At `19d8fc6cb`, the [mounted daemon](../apps/tidefs-posix-filesystem-adapter-daemon/src/lib.rs)
and [standalone block owner](../apps/tidefsctl/src/commands/block.rs) both
call `retire_endpoint` before attempting label export. Clients already
waiting for export keep their connected sockets. The [live owner](../apps/tidefs-posix-filesystem-adapter-daemon/src/live_owner.rs)
publishes one final result through `complete_export`. A missing socket does
not tell a new client that the devices are free. Conversely, an endpoint
cleanup error can fail the command even when the labels were exported.

Keep the following decisions separate as the two paths take on shared workers:

- **May shutdown start?** Normal mounted export must refuse a delegated
  disk before unmounting anything. A later busy FUSE mount can leave an
  earlier mount already detached. Retry only the work that remains. Keep
  any close error from the detached mount. A signal can require both FUSE
  and block drains even when one fails. Standalone ublk still needs its
  own kernel stop decision.
- **Has the owner finished using the devices?** Close admission under the
  same protection as registering work. Account for queued, running and
  cancelled work until its last possible device access and completion.
  Transfer that responsibility with a job handed to another worker. Join
  outside the Pool borrow. A timeout, client disconnect or empty submission
  queue cannot release a claim. A stale completion cannot retire a reused
  attachment, even if the dataset name and Linux disk number match.
- **Can the owner write clean labels?** Require the actual close results,
  including errors retained after detach. A refused start with confirmed
  removal is different from a failed serving disk. Feed one terminal result
  per carrier into the existing owner completion. Do not have each export
  client consume the block drain's `first_error` separately.
- **What can the command report?** Keep label, cleanup and carrier errors
  distinct. After a lost reply, check the current claim and durable labels
  through normal admission. Never remove a successor's endpoint or infer
  a successful export from a disconnected client.

Use the [existing carrier model](../proofs/mount-admission/MixedCarrierExport.v)
for retry and close outcomes. It does not show that every asynchronous
worker participates. Track outstanding jobs by owner and attachment lifetime,
not by scanning inactive datasets. Test the last job finishing during a
retry, including a failed completion after its original caller has left.

## Four-Mode Product Architecture

The local mounted carrier is the first proven integration spine, not a license
to design the other modes around FUSE. All four final modes share one storage
composition:

```text
tidefsctl
  -> local import owner or committed cluster ownership
  -> one Pool-backed dataset runtime
       -> one pool catalog/root publication and replay frontier
       -> filesystem dataset engine -> VFS -> FUSE -> mounted path
       -> volume dataset engine -> ublk/block front end -> block path
  -> truthful runtime status from the same owner
```

The selected dependency and authority direction is:

1. `tidefs-pool-scan` and `tidefs-pool-import` discover devices and own label,
   topology, import-lock, activation, and export admission. They do not select
   dataset roots, replay dataset transactions, or serve data.
2. `tidefs-local-object-store::Pool` owns physical device/object I/O,
   physical placement, receipts, allocation, live physical capacity/admission, integrity,
   and durable sync. It remains unaware of filesystem paths, inodes, volume
   geometry, FUSE, ublk, or cluster membership semantics.
3. One shared Pool-backed dataset runtime owns the opened `Pool`, pool identity
   and properties, the canonical `DatasetCatalog`, the table of typed dataset
   roots, a caller-neutral live view of the Pool-owned capacity, transaction
   publication, replay frontier, durable pin/drain state, one process-local
   active volume-export registry, and orderly close. It does not copy the Pool
   allocator counters into a second ledger or persist transient exports in a
   side format. This boundary is factored from the proven Pool-backed
   publication and recovery machinery; it is not a parallel engine.
4. `FilesystemDatasetEngine` owns inode, directory, extent, POSIX metadata,
   filesystem logical capacity/quota/reserve/statfs projection, and filesystem
   snapshot semantics for one `DatasetId`. Physical admission and visible free
   space are bounded by the live `PoolRuntime` view. The engine is physically
   separate from `PoolRuntime` inside `PoolDatasetOwner`; `VfsLocalFileSystem`
   and FUSE remain projections of that engine.
5. A volume dataset engine owns exact logical capacity, block geometry, sparse
   block extents, read/write, flush/FUA ordering, discard, resize, and volume
   snapshot semantics for one `DatasetId`. Its immutable writes and publication
   use the same Pool physical allocator and transaction/root authority as
   filesystem datasets. ublk and a future kernel block front end remain
   projections.
6. Local mode invokes the shared runtime directly and has no membership,
   remote lease, remote leader, or network dependency. Clustered mode wraps
   the same catalog and dataset engines with committed membership, ownership
   and fencing epochs, domain inventory, remote execution, handoff, and recovery. It does
   not define a second catalog, dataset format, object store, or local hot path.

`Pool` is therefore too low to own the catalog, while a filesystem engine is
too specific to own it. `PoolDatasetOwner` now holds that authority in
`PoolRuntime` beside, not inside, its filesystem engine.
`tidefs-dataset-lifecycle` is an
in-memory lifecycle/model layer and is not the durable pool runtime. The
shared runtime belongs between raw `Pool` and the filesystem/volume engines;
its first implementation should extract existing authority rather than add a
new empty facade.

This composition fixes semantic and on-media authority, not one mandatory
execution domain. The current FUSE and ublk carriers use the userspace `Pool`
implementation while the no-daemon kernel target realizes the same pool root,
catalog, dataset-root, transaction, and replay contract in one
`KernelPoolCore`. Userspace and kernel front ends must never be concurrent
independent owners of one imported pool, and a residency transition must
quiesce and hand off that authority explicitly. Kernel residency therefore
does not introduce a second format or semantic engine, and it must not require
an always-running userspace runtime.

### Shared code and dataset policy

The [placement contract](POOL_WIDE_REDUNDANCY_PLACEMENT_CONTRACT.md)
separates **what a dataset requires** from **where the Pool puts bytes**.
This is the target division of work. Pool properties still select physical
redundancy in the ordinary implementation. A “mirrored ublk” test identifies
the tested volume and media, not a mirroring function in ublk.

| Share this implementation | Keep this code at its boundary |
| --- | --- |
| Catalog resolution of dataset identity, policy, lineage, and revision | CLI parses and renders. Neither a node nor a carrier supplies a second default. |
| Verified immutable ranges, logical holes, content identity, and copy-on-write page operations where their semantics agree | Filesystems own names, permissions, hard links, EOF, and directory dependencies. Volumes own block alignment, capacity, discard, and resize. Do not model a volume as an inode. |
| Runtime conflict order, admission, dirty credit, pins, and the durable cut covering each request | The engines specify the actual effects and dependencies. FUSE tracks kernel references and writeback. Block queues preserve preflush and FUA ordering. Guest and native front ends own buffer lifetimes and completion. |
| One layout validator, placement planner, reservation and receipt rules, selection, replay, and safe retirement | A member executes local I/O. A peer transports operations under committed authority. A node cannot choose another layout. |
| One verified read and repair decision for a selected reference | A cache owns residency and eviction. A transport owns delivery. Neither certifies freshness, placement, or durable completion. |

Use the same code for the same decision. For example, both engines should
submit immutable dependencies to `PoolRuntime`. Pool should answer whether
they can share a prepare barrier from the exact per-member quote. Do not
copy `has_complete_raw_protection_mirror` into more semantic callers. Keep
the actual ordering and error mapping of each operation explicit. Share
pure format and decision code across execution domains where possible,
without imposing userspace services on a kernel or a cluster on a local mount.

Use the [adaptive storage design](design/adaptive-storage.md) to choose
representations and execution strategies within these boundaries, and the
[implementation tasks](PRODUCT_BACKLOG.md#shared-storage-implementation)
to take a change through both its normal and failure paths.

### Canonical Pool And Dataset Roots

The shared runtime publishes one pool root that binds all pool-wide truth
needed to reopen coherently:

- the canonical encoded `DatasetCatalog`;
- pool properties and capacity/reserve counters;
- a typed root record for each live `DatasetId`;
- the current transaction/replay generation; and
- pending reclaim, snapshot pin, and lifecycle obligations that must survive
  reopen.

An active block export is deliberately not one of those durable records.
`PoolRuntime::open_volume_export` pins its exact `DatasetId` only for the
lifetime of the real in-process backend. Crash/reopen begins without that
process-local pin; the ordinary Pool import and clustered lease/fence
authorities decide whether the new process may own the Pool.

Each typed dataset root then points to exactly one semantic engine root:

- filesystem: inode/directory/extent/snapshot state;
- volume: capacity/geometry/block-extent/snapshot state; or
- snapshot: one versioned, checksum-protected cross-mode object containing its
  snapshot generation and the exact immutable `DatasetRootRef` of a committed
  filesystem or volume root. A snapshot root cannot source another snapshot.

Publishing the catalog without its referenced typed roots, or publishing a
typed root without the catalog transition that makes it reachable, is
forbidden. A crash selects the newest complete pool root and either exposes the
entire transition or the prior state. Filesystem `fsync`/`syncfs` and block
flush/FUA converge on this publication machinery while retaining their
surface-specific dirty-range semantics.

Filesystem snapshot policy and lineage remain in `SnapshotRecord`, but that
record is not another snapshot format. For each data-retaining filesystem
snapshot or clone, its state record, `root@<name>` catalog entry, lifecycle pin,
typed Pool snapshot object, and exact captured filesystem root must agree.
Creation pins the captured graph before publishing the complete Pool
composition; deletion releases the pin inside the same mutation that removes
catalog and typed-root reachability. List, rollback, destroy, reopen, and root
retention fail closed on disagreement. Retention preserves the canonical Pool
root, every live typed dataset root, each snapshot object's exact immutable
source root, and the complete filesystem transaction/content or volume
map/chunk graph selected by those roots.

Pool objects owned by a dataset are addressed through a domain-separated
identity containing the stable `DatasetId`, object kind, logical identity, and
version or content identity. Volume block zero must therefore never resolve to
the same mutable object or written-block index in two volumes. Shared immutable
content may be deduplicated only through an explicit pool-owned reference and
reclaim authority; an unqualified key such as `b:<offset>` is not a product
namespace.

### Volume Object And Carrier Boundary

A catalog entry of `DatasetType::Volume` is incomplete unless its committed
typed root contains at least:

- exact capacity in bytes;
- logical block size and compatible physical/optimal I/O geometry;
- discard granularity and explicit discard support/refusal;
- stable `DatasetId` namespace and current root generation; and
- resize and snapshot generation state.

A writable local volume clone is another complete `DatasetType::Volume`, not
a catalog alias. `tidefsctl snapshot clone create <pool>/<clone>
<pool>/<volume>@<snapshot>` publishes a new stable `DatasetId`, `DatasetFlags::CLONE`,
an exact lineage edge to the canonical typed snapshot, and a target-namespaced
volume root initialized from the snapshot's immutable map. Reads may share
that captured immutable graph; every later map node and chunk created by clone
writes uses the clone's `DatasetId`, so block writes, discard, write zeroes,
and flush diverge without changing the source volume or snapshot. Snapshot
destroy refuses while an unpromoted clone retains that lineage. Promotion
atomically removes the lineage and clone flag while preserving the writable
volume; clone delete removes only the unpromoted clone's catalog/root
authority. Reopen validates the surviving lineage, typed roots, geometry, and
map graphs before publication.

`PoolVolumeBackend` obtains its volume through the runtime's exclusive export
open and holds that RAII pin until carrier teardown drops the backend. A second
export, volume resize/rename/destroy, source snapshot creation/restore, and
clone promotion/destroy are refused before mutation while their volume is
actively exported. Detached non-carrier volume handles may still stage private
data, but cannot publish it over the active export's root.
Filesystem `SnapshotRecord::Clone` entries remain shared-root snapshot-table
metadata, not independently mountable writable filesystems. The product clone
command explicitly refuses filesystem snapshot sources until filesystem roots
have an object namespace capable of supporting an independent writable
filesystem.

The local operator path is:

```text
tidefsctl volume create <pool>/<volume> --size <bytes>
  -> shared Pool-backed catalog plus volume root publication
tidefsctl block attach <pool>/<volume>
  -> local pool owner -> named volume engine -> owned ublk runtime
  -> /dev/ublkbN -> read/write/flush/FUA/discard
  -> detach or process crash -> reopen the same Pool-backed volume root and exact ublk device
```

A FUSE-owned Pool refuses normal export while it holds a delegated block
attachment, including a reservation that has not started serving or a disk
still draining. The owner checks custody before unmounting any filesystem and
closes block admission under the same lock as reservation. Close block users
and stop the foreground attach before retrying. This is separate from the
single-device stop below: Linux does not offer a single atomic stop over all
mounted and block carriers.

A named ublk disk attached through FUSE has no same-disk recovery route.
It does not request Linux recovery or request reissue. After the owner dies,
old block descriptors cannot serve data. Unmount the disconnected FUSE
mount, mount the Pool again with the same devices and key, and start a fresh
`block attach`. Do not reuse the old descriptor or remove an old control slot
based on its number. A new mounted attachment asks Linux to retire only
TideFS-mounted slots that carry the mounted tag, are dead, and have no owner
still holding their slot lock. Linux controls when a number is reusable;
an open descriptor can delay its release. Standalone and quorum slots are
not eligible. Older slots lacking the mounted tag are not reclaimed by this
path. The guard serializes TideFS allocations and cleanup against one
another, not raw ublk control commands from an administrator.

Normal `tidefsctl pool export` asks the standalone ublk queue to stop its
own disk with Linux `TRY_STOP_DEV`. The queue continues serving until Linux
decides. If the disk is open, export returns busy and leaves the owner and
disk live. On those kernels, `SIGINT` or `SIGTERM` keeps the original disk
serving and retries the safe stop while Linux reports busy. A permanent
stop error leaves that disk live and is reported to the operator. Once
the original stops, the owner closes new attachment admission and requests
a safe stop on every sibling. Each sibling keeps serving until its own
kernel stop succeeds, including if its foreground attach client disconnects.
This is not an atomic stop across multiple disks. The drain deadline starts
only after the corresponding disk stops. On kernels without `TRY_STOP_DEV`,
normal export refuses; close all block users before signaling the foreground
owner. Every carrier must flush and close cleanly before Pool release.

Standalone process-crash recovery uses the same operator path. Before
serving I/O, a standalone owner publishes a boot-local record binding the Pool
UUID and exact volume name to the Linux boot UUID, ublk number, and disk
sequence. The record is host runtime state, not an on-member format.

On the same boot, `tidefsctl block attach --devices ... <pool>/<volume>`
serializes standalone attach for that Pool and reopens the canonical volume.
The boot-local Pool import record marks the attachment's custody before
Linux can start the disk. If the owner dies, an ordinary FUSE import or
offline Pool change cannot take that claim. Named recovery atomically
replaces only the observed dead carrier claim. If Linux reports that the
recorded slot no longer exists, the successor allocates a fresh disk after
reopening the verified Pool root; it does not operate on the old slot number.
A missing device node alone is not evidence that the slot is gone. If the
slot still exists, the successor pins the disk whose identity matches the
record, then verifies that `GET_DEV_INFO2` reports an orphaned,
quiesced carrier with recovery/reissue flags, valid queue geometry, and the
canonical volume capacity. Other orphaned disks do not participate in this
decision. The successor issues `START_USER_RECOVERY`, reopens the existing
queue/tag slots without `SET_PARAMS`, and supplies its PID to
`END_USER_RECOVERY`. A refusal does not allocate a replacement or export the
Pool. Successful detach removes the device, exports the Pool, and removes the
record. Same-device reconnect does not apply across a Linux reboot or to a
carrier that never published its identity. After a reboot, run `tidefsctl
block attach <pool>/<volume> --devices <device>...`. Even if the labels still
say `ACTIVE`, the normal Pool import must acquire an unclaimed lock and the
Pool Runtime must recover a verified root before the new disk can serve. No
FUSE mount is needed. If owner loss leaves a carrier claim but no verifiable
disk record, same-boot import refuses. Reboot ends boot-local custody; do not
remove its records to force a handoff. An ordinary fresh import cannot
replace a live or stale carrier claim.

The logical block size may have a documented default, but capacity is required
and exact; neither may be synthesized by the adapter. A pool may own mounted
filesystems and block exports concurrently, but all front ends attach to the
same neutral pool owner. The mounted live owner is `SharedPoolDatasetOwner`;
`BlockAttach` passes that handle to `PoolVolumeBackend`, whose bounded data
operations borrow `PoolRuntime` directly instead of calling
`VfsLocalFileSystem` or a filesystem-shaped volume bridge. The backend's
runtime-owned export pin is shared by standalone, mounted, and clustered
constructors and releases when the backend drops after ublk teardown. A
standalone local block export can still own and import a pool without mounting
a filesystem.

### Local And Clustered Composition

| Mode | Shared engine | Additional owner | Carrier |
|---|---|---|---|
| Local mounted filesystem | Pool runtime plus filesystem dataset engine | In-process import/session owner and local locks | `tidefsctl` -> FUSE mount |
| Local block-volume export | Pool runtime plus volume dataset engine | In-process export owner and local queue/barrier state | `tidefsctl` -> ublk/block path |
| Clustered mounted filesystem | The same pool and filesystem formats | Committed membership, dataset ownership/fencing, placement/replication, cross-node cache and lock authority | clustered owner -> FUSE or admitted kernel mount |
| Clustered block-volume export | The same pool and volume formats | Committed membership, writer fencing, placement/replication, failover/handoff, flush/FUA continuity | clustered owner -> block export path |

Local-to-cluster conversion retains ADR-0007's explicit drain, export/unmount,
cluster admission, and reopen boundary. It does not translate one format into
another. Cluster loss or ownership transfer must fence old front ends before a
new owner serves either dataset type.

`tidefsctl block attach-writer --deployment FILE --holder ID` uses the same
public deployment as the voters and opens a fresh Linux ublk attachment
only under a writer grant from the voter quorum. It neither imports local media nor accepts the old Pool lease as
block authority. Use the `full` CLI; the narrow, standalone ublk benchmark
package does not include cluster commands. The served Unix socket is in an
owner-only directory. Its worker keeps the verified `O_DIRECT` device file;
clients get data, not the descriptor. Keep the raw block node and discovery
services private: the managed socket cannot fence another privileged user.

The owner-only JSON file contains `genesis` (hex initial root), `volume_bytes`,
`ca` (DER CA path), and `peers` (three entries in slot order). Each peer entry
contains `address` (holder-service IP and port), `name` (certificate DNS
name), `incarnation` (nonzero), and `certificate` (pinned DER leaf path).
Specify `writer_id` (32 hex digits), `writer_incarnation` (nonzero),
`writer_certificate` (DER), `writer_key` (owner-only PKCS#8 DER), `state_dir`
(an existing absolute owner-only durable directory), and `socket` (a fresh
absolute path in an owner-only directory). Use absolute certificate paths
for service deployment. Keep the durable state directory across restarts;
do not remove an activation marker to retry a mount or recover a holder.
The current command tries once using one durable holder incarnation and does
not enqueue a recall when another writer is busy.

The socket accepts a one-byte opcode and a little-endian `u64` block number.
Opcode 1 reads one 4 KiB block; opcode 2 writes one and takes 4 KiB of payload;
opcode 3 flushes and requires block number zero. The reply starts with a
little-endian Linux errno (zero on success), followed by 4 KiB for a
successful read. Incomplete replies are not acknowledgements. Writes are
write-through, with no dirty device state to carry across a handoff. A
SIGTERM requests a clean stop: the device must drain and the socket worker
must close its descriptor and join before the holder can return the grant.
Successful exit requires a committed return acknowledgement. An uncertain
write or an unclean stop cannot release the grant by deleting the disk.

`tidefsctl cluster voter` (the `cluster` build feature, included in `full`)
starts one of three fixed-roster control voters in the foreground. Provision
the same Pool ID, dataset ID, initial canonical root digest and ordered TLS
peer roster on each node. Use distinct leaf certificates with client and
server authentication, and keep each PKCS#8 key in an owner-only file. Use a
separate local journal under a private directory on each voter. Initial
`--create` requires a nonexistent journal; only slot 1 performs genesis.
Restart with the same configuration and without `--create`. Never clone a
live voter's journal or use creation to recover a missing voter. The leader's
startup message records one fresh majority confirmation, not a read lease.
With explicit `--control-only`, a root digest binds identity but does not
establish data custody. With `--volume DATASET_PATH --devices DEVICE...`,
the voter takes the ordinary local Pool import lock, verifies the complete
labelled member roster read-only, then retains a
writable Pool import while serving. On restart it checks the applied Pool
records against the committed journal and replays only the missing suffix.
Use the same volume and roster on restart. A missing or corrupt object
refuses startup rather than falling back to control-only operation.
To admit writers, give each voter a separate `--holder-service-address`,
`--holder-service-incarnation`, `--holder-service-certificate`, and
`--holder-service-key`. Supply the same ordered lists of `--writer-id`,
`--writer-incarnation`, and `--writer-certificate` on every voter. The peer
transport and holder service use distinct leaves.

`tidefsctl block detach DEVICE_ID` removes only a dead, unowned ublk slot.
It never closes a live attachment or exports a Pool. Close filesystem users
first, then stop the attach owner and wait for its result. For a quorum
attachment, wait for the owner to return its grant. For an orphaned named
attachment, use the same-boot recovery path above.

New local and quorum attachments tag their kernel slots at allocation, before
starting the disk. Numeric detach also refuses a live or recoverable slot from
an earlier build without a tag. The allocation and cleanup guard applies to
TideFS commands using the same `/dev/ublk-control` inode. It does not fence
privileged raw kernel commands, independently created control nodes, or legacy
untagged startup racing numeric cleanup.

### Existing Source Disposition For This Architecture

- **Keep and factor:** Pool device/object I/O; the canonical
  `DatasetCatalog` encoding and stable IDs; Pool-backed root publication and
  recovery from `tidefs-local-filesystem`; filesystem inode/directory/extent
  semantics; low-level ublk control/data-queue code; and cluster membership,
  fencing, placement, replication, and transport code with demonstrated
  runtime consumers.
- **Consolidate:** keep catalog persistence and pool-wide properties in
  `PoolRuntime`, and keep mounted live-owner and block routing on the one
  `SharedPoolDatasetOwner`; expose the one Pool-owned physical capacity through
  that runtime while retaining only dataset-specific quota/statfs projections,
  and keep active volume-export pins in that runtime rather than adapters;
  continue consolidating reclaim, transaction, and teardown decisions
  duplicated by front ends. Any future clustered dataset
  lifecycle must mutate the real durable `PoolRuntime` catalog under committed
  lease and fence authority; clustered mode must not introduce a mirror or an
  opaque membership payload as a second catalog authority.
- **Remove from product paths when the shared consumer lands:** the retired
  directory-backed `tidefsctl block` route, hard-coded volume IDs and geometry,
  global `b:<offset>` keys and written-block index, receiptless `fs_root` reopen
  paths, and adapter-local committed-root or recovery decisions. The
  storage-node `block-volume-data` side file and its private VSNP block
  push/pull kinds were removed after the Pool-backed clustered block carrier
  landed; any future remote block protocol must consume that carrier instead
  of creating a second storage authority. The storage-node's private snapshot
  create, destroy, rollback, and clone messages and client commands were also
  removed because they reopened a configured directory `fs_root` instead of
  the current Pool-backed owner. Future clustered snapshot lifecycle must
  authenticate and mutate that owner under its committed lease and fence;
  distributed snapshot send/receive and barrier paths remain separate.
- **Retain only as focused development backends when they provide distinct
  signal:** file-image, in-memory block, model, and ublk boundary probes. A
  model or its own tests do not justify a parallel product runtime. The large
  model-only clustered block admission/receipt ledger was removed after the
  authenticated Pool lease and `PoolVolumeBackend` ublk owner became the real
  carrier authority. Reserve escrow and cross-node receipt continuity remain
  missing carrier work, not inputs to a synthetic admission record. The
  unconfigured in-memory clustered dataset catalog mirror, its private CP01
  query/mutation messages, and the unconsumed membership catalog-delta payload
  were removed; the retained clustered Pool carriers do not claim dataset
  lifecycle through those retired paths.

The first implementation slice after this decision is the smallest vertical
part of the named local block carrier that publishes one exact volume root in
the shared Pool authority and performs real namespaced read/write/flush through
that root. A catalog-only geometry record, parser-only attach command, ublk-only
device launch, or second directory/file backend does not satisfy the slice.

## Storage engine from the operation down

**Target, not a description of a working build.** Start here for changes to
shared storage. The [four modes](#four-mode-product-architecture) assign
responsibilities. This section specifies how to implement them. It changes
no product mode, acknowledgement, format or feature gate by itself.

**A Pool is a durable graph, not the contents of a running process.** An
import needs its authority, the selected root, bounded recovery space and
room to do work. It must not need a resident directory of every file,
allocation, block, device region, snapshot or peer. Adding ten billion cold
objects should cost media, not ten billion RAM obligations. Turning every
cache off must leave a slower, correct way to open, read, commit and free.

Three rules drive the design:

1. **Name what the caller needs.** A write produces a specific version. A
   sync captures an obligation over versions, not a request to empty queues.
   A hard link adds a name, not a second file. A snapshot holds a root, not
   a second set of block references. A relocation changes a location, not
   the identity of every object above it.
2. **Make a page the unit of knowledge and a frame the unit of scheduling.**
   Follow authenticated paths, edit bounded pages, pass vectors of handles
   to ready operations. Neither a complete manifest nor one heap object per
   byte range is the interface. One synchronous request is a legal frame.
3. **Order the decisions that conflict.** Independent workers may finish in
   any order. One Pool order decides which dependencies became durable,
   which views can see them and which old allocations can be reused. A
   transport completion makes none of these decisions.

Read by question: [which layer?](#where-a-decision-lives) ·
[what must finish?](#the-operation-and-its-obligation) ·
[what is on media?](#how-to-find-one-record) ·
[who still owns it?](#backreferences-and-last-owner-release) ·
[what fits?](#the-working-set-is-a-contract) ·
[what runs together?](#execution-from-one-request-to-a-full-vector) ·
[what survives?](#one-decision-through-recovery) ·
[how could this lose?](#replace-the-existing-path-and-try-to-disprove-the-design).

### Where a decision lives

```text
          filesystem calls                 block requests
          VFS / FUSE / guest                blk / ublk / guest
                 |                                  |
          namespace + file                    volume + queues
                 +---------- typed edit / view -----+
                                |
                  dataset objects, ranges, names
                    |                       |
             checked page walk       holds, deltas, waiters
                    |                       |
                    +----- Pool transaction order ---- ownership / fence
                                |                      local or clustered
                  reference graph + placement plan
                                |
               verify / transform / protect / issue
                          |             |
                    local member    remote member -> same member checks
                          +------ evidence -----+
                                |
                   select, install view, complete
```

This is a call and ownership diagram, not a thread or service per box.
The return path carries typed results. The only downward request to
select comes from the Pool transaction owner. Local decisions are calls,
not RPCs to a synthetic peer. Only execution crosses to shared host workers.
The userspace import and control owner is `tidefsd <poolname>`. Kernel execution
uses the [resident Pool core](KERNEL_RESIDENT_POOL_ENGINE_ARCHITECTURE.md)
and kernel queues, not a call back to that process. Neither can own a live
import behind the other.

**Implementation boundaries.** Names in code font below describe proposed
internal interfaces, not a list of new crates. Keep wire parsing, checked
arithmetic, ordering rules and state transitions free of OS facilities.
The host supplies storage for bounded slots, pins, wakeups, I/O and clocks.
Use concrete types at the hot calls, not an engine-wide trait object.

| Owner in dependency order | What crosses the boundary | What it prevents |
| --- | --- | --- |
| Carrier | `RequestId`, handle incarnation, caller credentials, `BufferLease`, one `ReplySlot` | The adapter cannot decide placement or retry a mutation after posting. Cancellation may detach a waiter, not recycle its DMA buffer. |
| Filesystem / volume | `FileEdit` or `BlockEdit` lowered to checked `ReadSet`, `WriteSet`, `Obligation` | Permissions, ACLs, rename and orphan rules stay out of block I/O. Alignment, capacity, discard and queue barriers stay out of file code. |
| Dataset object layer | `ObjectSet`, `ObjectId`, `Span`, `Tree<K,V>`, `RangeEdit`, `Delta`, `Cursor` | Both engines use identical split, splice, hole, retained-slice and checked path-copy code. Neither submits a prebuilt Pool root. |
| Pool transaction layer (`PoolRuntime`) | `ViewPin`, `Hold`, `Grant`, `EditId`, `Cut`, `Waiter`, `Selected` | One ledger, one dependency order, one publisher. Storage cannot guess a sync's scope. An old operation cannot consume a new grant. |
| Persistent references and Pool placement | `RecordRef<T>`, `EdgeDelta`, `Birth`, `Placement`, `Reservation`, `Prepared` | The same allocator and verifier serve foreground, recovery and repair. An address or a count is not a right to reuse. |
| I/O graph and buffers | `Frame<S>`, `SpanList`, `ChildSet`, `Ticket`, `Terminal` | A compressor, member, transport or worker cannot assign identity, acknowledge durability or acquire new authority. |
| Environment | Local device submission or a fenced, exact remote operation; page source, CPU primitive, clock and completion ports | Local code need not serialize an operation. Neither device nor network retry can invent a second logical write. |

Memory admission, cached representations and execution resources span these
layers. They have their own owners, not their own durable truth. The same
applies to status: report the actual serving view, outstanding obligation,
blocked resource and oldest unretired work, not the last requested setting.

**Module dependencies.** Keep the object and transaction code below both
semantic engines. Move the volume-specific editor out of the transaction
owner, even if it stays in the same package. The dependency is from both
editors to the same API. For example, `ranges::splice` takes a checked
interval and an ordered stream of replacement slices. It returns new
leaves, exact inherited slices and edge changes through a bounded sink.
It cannot inspect an inode, adjust EOF, round a block request, issue I/O
or lock a `PoolDatasetOwner`. A file truncate and volume shrink both use
it. A quota check belongs above it and placement below it. The page code
returns `NeedPage(reference, resume)` on a miss, so neither the cursor
nor the wire codec needs to call the scheduler. Test this boundary by
following **both** installed callers down to the same inner loop.

**Why these cuts.** In [OpenZFS file writes][eng-file] and [Linux zvol
writes][eng-zvol], different front ends use DMU holds and transactions.
[Dirty dbufs][eng-dbuf] link work to parents. [Transaction groups][eng-txg]
separate admission from sync. [ZIO][eng-zio] distinguishes child readiness
from completion. [ABDs][eng-abd] let consumers operate on slices without
owning the physical buffer layout. Keep those distinctions. Go further in
three places:

- Give a waiter the exact accepted dependency set. The [ZIL commit
  discussion][eng-zil] explains how an object-scoped commit can include
  unrelated work. A narrow waiter still owes every transitive predecessor.
- Give logical records, their physical births and their incoming references
  separate names. Share, repair and transfer without walking every namespace.
- Make even the indexes of summaries pageable. [OpenZFS's block reference
  table][eng-brt] uses regional counts to avoid unnecessary lookups. At one
  EiB, even two bytes per 16 MiB region would take 128 GiB. Keep the ability
  to prove absence, not a requirement to pin every count.

Use [CephFS capability revocation][eng-caps] as a failure case to match, not a
reason to place a metadata server in a local lookup. Use [VPP's frames][eng-vpp]
to reason about dispatch cost, not about storage order. No imported code.

### The operation and its obligation

`PoolId` and `DatasetId` are stable. `Incarnation` distinguishes reuse of
an object number or an attachment. `EditId` is unique within a fenced
writer epoch. `Version` identifies a logical update. `Birth` identifies
one physical allocation, including member incarnation and a non-repeating
allocation sequence. `CutId` identifies a durable Pool decision. Addresses,
file offsets, sectors, lengths, RAM bytes and reserved media bytes are
different types. Do checked conversions at boundaries. Check end offsets
and products before narrowing to an I/O descriptor or a machine word.
Exhaustion drains and rekeys under a new authority or refuses; never wrap.

A live read pins a **composite view**: selected roots including placement,
covered intent prefix, immutable sealed edits and the visible tip of the
open edits. A snapshot pins its captured semantic root, not today's overlay.
A physical issue also pins the resolved placement. A read may return an
older allowed version, never bytes spliced across two views. A cache entry
is not a pin. No writable engine reference escapes to a worker.

```text
inspect(view, op)                 -> needs pages | holds + read set + effects
reserve(holds, limits, policy)    -> grant | park | refuse
apply(grant, checked read set)    -> visible(edit, obligation) | replan before effect
freeze(required, predecessor)    -> closed set of edits + funded dependencies
plan(closed set, placements)     -> ordered immutable images + exact member budgets
issue(plan)                      -> unstarted(plan) | posted(ticket) | indeterminate
join(ticket, terminals)          -> prepared(evidence) | failed | indeterminate
select(prepared, current fence)  -> selected(cut, coverage) | indeterminate
complete(waiter, coverage)       -> reply once or retain the obligation
```

These transitions do not each need an allocation. Only the granting owner
can construct a grant. Move it into a plan; do not copy a `paid = true` bit,
rebind by size or use an untyped “done” flag. A pure plan may declare every
child identity before issue. Only **verified** child outcomes authorize
selection. A parent needs exact immutable identities,
lengths and digests before encoding; it need not wait for child durability
to encode. If a format requires numbered receipts, the allocator binds
the exact ordered `(key, immutable bytes, birth)` inputs to a non-reusable
reservation. Validate freshness, order, roster, cursor and per-grant cost
before submission. Never predict a counter in file code, sort the promised
rows again, or give the physical engine a `FileGroup` case. An inherited
child instead needs the checked reference in the pinned predecessor.

Enforce this in the interface. For example, an unissued plan borrows its
view, while a posted job owns everything needed after the call returns:

```text
Plan<'view>      = checked inputs + move-only reservations
Submit<'view>    = Unstarted(Plan<'view>) | Posted(Job) | Uncertain(FenceDebt)
Job              = owned pins + claims + terminal slots + registration
Prepared         = consumed Job + verified evidence bound to one predecessor
Selection        = Selected(Coverage) | Uncertain(FenceDebt)
```

Keep posted jobs in a bounded owner arena. Cancellation drops a waiter,
not the arena entry. A caller cannot construct `Prepared` from receipts
alone or return `Unstarted` after the first possible effect. For a known
terminal failure, the owner reconciles the exact work and error obligation.
For `FenceDebt`, it blocks reuse until it has proof of exclusion. The
distinction must survive driver errors before a completion ID is returned.

| Event | Capture at admission or barrier | Earliest result and constraints |
| --- | --- | --- |
| Buffered write | Exact inode or volume incarnation, range, version, base, dirty and physical claims | Accepted overlay readable on the live owner. Not a durable result. Overlap keeps older bytes while any reader, sync or provider still needs them. |
| File close / last release | Required materialization, lock release, error and existing commit triggers, each with its own lifetime | Preserve the real `FLUSH` error point, including a failed member write or barrier. Keep accepted bytes readable after a known failure. Last release cannot turn a previous failure into success. Don't wait for a batch. |
| `fdatasync` / `fsync` | Target versions through the observed fence, required size, mappings, allocation, replay and namespace dependencies; include required metadata for full sync | Complete only on coverage and required final barriers. An existing intent or older unsatisfied close is not erased by newer bytes. A later write cannot move the fence. |
| Link, rename, unlink, truncate | Exact source and destination names, parent versions, victim, ancestry checks, links, EOF, quota and open-orphan transitions as applicable | Atomic visibility. Preserve mounted rename's durability on return. A directory sync covers required bindings and children needed to recover them. An unlinked open file stays reachable by handle. |
| Buffered block, preflush, FUA | Volume and geometry generation, ordered ingress sequence across queues, previous required prefix, this write's postcondition | Preflush covers the earlier prefix **before** the new effect. FUA covers this write before reply. Both flags require both edges. A plain FLUSH captures all required earlier writes; a hole must not expose stale bytes after discard or regrowth. |
| Snapshot, rollback, resize, export | Stop or fence conflicting admissions; drain specified predecessors, pins, dirty state and logs | Publish catalog, root, accounting and lifetime changes together. Failed drain keeps ownership. Export waits for all required work and final label transition. |

For mmap, direct I/O and writeback, include the kernel's dirty ranges and
write errors in the same fence. Coordinate invalidation and page faults
before granting a contradictory view. An unimplemented coherence transition
is a refusal, not a reason to bypass the page cache. A synchronous request
includes its durability edge regardless of the buffering route.

**Do not store an ever-growing graph of calls.** Record the last writer per
active range/name, a dataset metadata sequence, barrier cuts and unresolved
exceptions in bounded ordered runs. A range records the slice of its source,
not just the last writer's start. Coalesce only identical dependencies.
Coupled changes share one edit identity. A prefix is usable only through its
first gap; retain sparse completions above it. Disjoint edits can share a
prepare or be left for the next cut. A narrower cut must be dependency
closed, including reservations, quotas, replay order and retirement. If that
cannot be proved, seal the complete admitted epoch. On a descriptor limit,
close admission and drain; never forget an edge. Compress completed history
only after the last dependent waiter and recovery obligation have advanced.

### How to find one record

Start at the selector, not at a scan for record signatures. The proposed
layout has two pointer types. `ControlPtr<T>` names exact protected physical
copies of a control page, with length, birth and expected digest. It needs no
placement lookup. `RecordRef<T>` names immutable content in the dataset
graph by original scope, kind, stable record identity, revision, lengths,
policy at birth and commitment. A selected placement binds it to actual
receipts, locations, transforms and fault domains. It can move without
rewriting immutable ancestors. A logical reference is never just a hash,
and a raw offset is never enough to serve a read.

```text
fixed label / selector slots (identity, topology generation, fenced cut)
  -> bounded bootstrap (direct control pointers, replay bounds)
     -> catalog by id + by parent/name, typed roots, policies, obligations
     -> record directory: logical record -> placement + first owner
     -> member directory: member, region, sector -> birth, record, fragment
     -> shared owners, live revisions, pending drops, old placements
     -> allocation summaries -> region trees -> free runs / sector maps
     -> control arena map, intent heads, applied cuts, repair / drain cursors

typed filesystem root                  typed volume root
  -> inode number + incarnation          -> geometry + resize fence
     -> attributes, names, file spans    -> block spans
                       \                 /
                immutable records and slices
```

This describes the *reachable state*. Small values may live in their parent.
Nothing here requires one device operation per arrow. Bound the number of
bootstrap pointers and label replicas by the supported configuration. A
large roster has a paged topology directory; the trusted starting quorum
and paths to it must fit without consulting its own unverified contents.

**Break the allocator recursion.** Control indexes are exclusive trees per
cut, sharing unchanged pages with retained cuts, not ordinary records with
rows inside themselves. Allocate their pages from disjoint control arenas.
Reserve a fixed-position, shadowed bitmap hierarchy for the arena slots;
its own pages lie outside the space it describes. Child coordinates follow
from region and ordinal. Parent entries select a shadow slot and digest.
Reserve an unused shadow at each changed level *before* dirtying a path.
For `H` distinct retained control images budget at least `H + 1` slots per
such page including the build slot; never overwrite a selected or pinned
slot. Record displaced control slots in delayed-free bitmaps by retirement
cohort. Advance a cohort only past its last protected cut and I/O fence.
A new bitmap root and all other control roots are selected together.

This trades reserved media for a finite proof of bootstrap and free-space
progress. The arena needs its own split, retirement and recovery reserve.
Never charge bitmap pages back to the bitmap or recursively journal a
journal page. A snapshot holds a semantic root, **not** an entire old
allocator. Limit live physical-view pins; a slow reader may delay recycling.
Drain, detach a bounded verified copy or stall the next selection before
running out of shadows. Never expire a physical pin on a timer. Changing
arena boundaries requires a funded control transition; plentiful free data
space alone cannot satisfy metadata admission.

#### Page algebra and directories

One checked cursor library, specialized layouts. The cursor holds a root
pin, key, bounded stack of page identities and positions. It can drop a
page, yield for I/O and resume under that root. `seek`, `next`, `splice`,
`split`, `join` and `diff` take byte and work budgets. Validate kind, scope,
birth, digest, limits, level descent, count, key bounds, ordering, child
coverage and slot arithmetic before returning a borrowed row. Prove a miss
with the relevant fence keys, not a negative hash hit. Check the same rules
in import, native reads, receive, repair and offline tooling.

Use slotted leaves with a compact offset array, sorted keys and bounded
prefix restart points for variable strings. Use fixed-width key lanes or a
bitmap and rank for dense ordinals. Separate search bytes from cold values.
Large keys or values spill to bounded verified records; retain an exact
comparison path. Bound height and decoded bytes as well as fanout. Split by
encoded occupancy including the incoming entry. Reserve worst-case splits
through a new root. Merge below a lower threshold; do not oscillate at a
single boundary. Seek the next leaf through the pinned path, not an unchecked
sibling pointer left over from an older tree. Path-copy shared ancestors
once per cut. An unchanged child is an authenticated reference, not work to
serialize again. No full-size duplicate flat manifest behind a paged API.

| Directory | Keys and representation | Cost or semantic boundary |
| --- | --- | --- |
| Pool and dataset | Stable ID to typed root, properties, policy revision, counters and lineage. Separate `(parent ID, component)` to ID. | Rewrite affected search paths, not all names on data sync or every descendant on move. Reject cycles and inconsistent secondary keys. |
| Filesystem object set | Sparse numeric inode tree; pack small records, inline short values; spill independent attribute, ACL, extent and directory roots. Persist generation and free-ID state. | One inode lookup need not load the directory, other values or file. Reuse changes incarnation. Large xattrs have independent bounds. |
| Names | Ordered `(directory, full name)` to `(inode, incarnation, kind)`; inline small directories. Maintain the inverse link index in the same edit. | No path strings in inode identity. Handle hash collisions by full name. Bind readdir cookies to an allowed view and resume key, not a physical slot. Keep per-open cursor state bounded. |
| File and volume ranges | Nonoverlapping half-open spans; inline short runs, radix-index large sparse offsets, dense bitmap leaves where cheaper. Slice = record, object offset, visible length. | Split at affected endpoints. Preserve unmodified slices and distinguish holes, reserved unwritten bytes and written zeros. Never allocate per virtual block. Geometry and EOF stay above this editor. |
| Snapshots, clones, logs, orphans | Root holds, origin relation, ordered replay entries and open-unlinked identities, each indexed by stable identity. | Pin without copying descendants. Walk differing subtrees for send; receive a bounded, unselected graph before atomic exposure. Bound pins, queues and change history. |
| Physical placement | Group records by locality of birth, pack nearby receipts, index exact exceptions; inverse map ordered by member and physical range. | Recover the precise record and stripe position from a failed sector. No whole-device scan for an owner. No unbounded chain of redirects. |
| Free space, accounting, work | Region tree with aligned largest runs, free bytes and class summaries; per-region runs or dense bitmaps. Separate exact quota/reserve and durable work cursors. | Summaries prune candidates. Only the exact versioned map grants space. Distinguish live, reserved, dirty, snapshot-held, retired, unavailable and reusable bytes. |
| Cluster and service | Topology by failure domain, authority epochs and grants by exact scope, outstanding operation ranges, resumable transfer positions. | No permanent in-RAM queue for every node pair, dataset or object. Demand-load details. Restrict fanout to participating members and the decision group. |

**Look at the worst miss.** With 26 names per leaf, fanout 32 and a
billion names, a packed directory needs six internal levels plus the leaf.
This is arithmetic for a candidate layout, not a height guarantee at low
occupancy. A 4 KiB page and a 16-level cursor would need 64 KiB to pin the
whole path, or a stack of coordinates and a rolling window if pages are
refetched. Count the extra reads. A point lookup costs `h` logical pages;
if each also misses in a placement tree of height `p`, the naive bound is
`h * (p + 1)` page reads, **not** `h`. At `h = 7` and `p = 4` that is 35
reads for the directory alone, before receipts outside those pages, the
target inode or data. This is a serious disadvantage against a direct
block pointer.

**Avoid a second tree descent per level.** For the common small placement,
put a compact original placement witness in the authenticated parent.
It binds the record, birth, location, layout and required receipt identity.
Use it only if the selected control root proves the original placement is
still current. The record directory maintains a count of exceptions in
each subtree. Zero at the root needs no other page; otherwise descend
only until a checked zero or the exact row. Cache these proofs by immutable
subtree. Lay out neighboring record IDs together and fetch placement leaves
in vectors for scans. A wide placement that cannot fit goes directly to
the directory. Account for reduced parent fanout in the comparison.

An exception means **any** change from the original witness, including
repair, a new receipt for identical bytes or a change back to an old
address. Keep it until the last reference dies. Update the row, ancestor
summaries and retirement state together; the directory gives the current
placement, never a forwarding chain. Only the allocator can create an
original witness. Copying an old reference preserves it. A zero proves
unchanged placement, not current ownership: verify the logical path, birth,
receipt and bytes under the pinned cut. A stale proof requires resolution;
a failed check is not a cache miss. This optimization cannot replace any
existing receipt check until this equivalence is proved across recovery.

Time the first cold random lookup on fresh media **and after a full device
evacuation**, when nearly every relevant subtree might have exceptions.
Compare direct protected metadata pointers with parent updates on moves.
If the extra dependent reads dominate after turnover, prefer that simpler
layout. Count parent rewrites and snapshot costs in the same comparison.

#### Placement and space

The [dataset policy](POOL_WIDE_REDUNDANCY_PLACEMENT_CONTRACT.md) says
what survives. The Pool chooses devices and regions. One reservation binds
policy, topology, alignment, range list, births, worst-case encoded length,
protection width, metadata and receipt space. Reserve disjoint windows for
active allocators, not an append tail for each file. Cold regions need no
resident allocator. As in [metaslab activation][eng-metaslab], the expensive
run index belongs to the working set. Limit candidate probes per turn and
resume from a cursor. A probe limit means yield, not `ENOSPC`.

Keep logical extent, verification unit, compression frame, EC stripe,
allocation run and transfer vector distinct. Pack small immutable records
with a checked offset directory and per-record integrity. Split a large
body over a bounded run list when necessary; pay for the descriptor and
all fragments. Never force a 4 KiB read to decompress an arbitrary pack.
A useful counterexample is the [fragmented refill](design/foreground-storage-redesign.md#mapped-singleton-turnover-at-saturation):
344,064 bytes free in total did not fit one 131,116-byte body. A grant must
survive the actual geometry, even when compression saves nothing. Keep room
for the last metadata split, a selection, a retirement step and a recovery
step. A promise to compact later is not a reservation.

### Backreferences and last-owner release

Keep three questions separate:

| Question | Authoritative lookup | What does **not** follow |
| --- | --- | --- |
| Which names reach this inode? | `(object set, inode, incarnation)` to exact `(parent, name)` bindings in that namespace version, inline one, spill many. | Link count alone cannot identify names. A pathname does not keep a physical address alive. |
| Which immutable parents hold this record? | Child record to immediate owning edges, including typed roots, recovery roots and explicit holds. | There is no row per transitive pathname, snapshot or client. A cache entry is not an owning edge. |
| Which record occupies this sector? | `(member incarnation, region, range, birth, fragment)` to record and receipt, checked in both directions. | An old address hit cannot authorize repair, trim or a read in today's view. |

**Store only immediate ownership.** The referenced graph is acyclic: an
immutable parent can name an existing child or a lower-ranked new child.
Reject cycles unconditionally. Sharing across scopes needs an explicit
right under the original policy and key domain. Directory `..`, hard link
IDs, diagnostic backlinks and clone ancestry are not owning pointers in
this DAG. Each owning slot is distinct, even if two slices name one child.
Store the single incoming edge in the record row. Spill additional owners
to a sorted, paged set keyed by child and exact edge identity. A shared
count or regional zero is useful only as a checked summary of this set.
A missing page is never zero. Counts must not wrap or silently saturate.

**Avoid a reverse rewrite for every slot of every copied page.** Give a
linear succession of a logical page a `FamilyId` and ordered, never reused
revisions. Label an owning slot by stable key, not its byte offset. Encode
one equal run of edges as `(family, slot, first revision, end exclusive)`
with the child slice and policy. A page slot carries the start of its run.
A separate ordered set records retained revisions per family. Membership
for a particular slot requires a retained revision in the interval whose
drop cursor has not passed that slot. Never infer membership from the
endpoints alone. A copied, unchanged slot inherits its run. A changed slot
closes the old interval and opens a new one. A deletion closes the run;
reinsertion starts another even if the bytes are identical. A split,
merge, fork from a non-tip, clone divergence or rollback into old state
starts new families for the affected pages. Never extend an abandoned
branch. Price the full affected pages in those cases. A single revision
with a private parent degenerates to one edge. This optimization belongs
in the reference layer, not in every tree editor.

For example, snapshot S holds revision 7 of page P. Revisions 7 and 8
both map slot `x` to A. Revision 9 replaces it with B. A has one interval
`P:x:[7,9)`, B has `P:x:[9,open)`. Retiring 8 does not free A: 7 still
exists. Deleting S removes a root hold; it does not immediately free A
either. A clone that copied the old slot into Q adds a distinct `Q:x`
owner. Repair of A updates its placement once for all these owners. A
historical physical reader still holds its old birth. After both S and Q
release A, an old reader can therefore still prevent reuse of that sector.

**Bound the last unlink.** In the selecting transaction apply additions
before testing removals. When a parent loses its last incoming edge,
transfer it to a durable drop queue with a slot cursor; do not recurse on
the foreground stack. No resurrection from the queue. Process one dropping
revision per family at a time. For each outgoing slot, find another retained
revision in its run, excluding the dropping revision. If none exists,
remove that exact edge and enqueue any newly unowned child. Commit cursor,
edge removals and new holds together. The processed prefix no longer owns
edges; remove the revision after the last slot. Serialize against edits of
that family. Recovery continues at the selected cursor.

**Do not allocate the worklist when space runs out.** Reserve a fixed hold
field in each record row at creation. On the last unlink replace its last
owner with `(dropping, next slot, queue link)` in that field. Use a bounded
set of durable queue heads and tails. A step can transfer just one child,
advancing its parent's cursor and linking the child's existing row in one
cut. Keep a started parent schedulable even after a crash. This costs row
space but avoids a fanout-sized allocation to begin freeing space. Avoid
page merges on this path and reserve the eventual free-map update at
allocation (a bitmap bit or credit for the worst run split).

For each tree touched by a one-slot release, count the maximum paths and
pages copied, including the tail link, ancestor summaries and allocator
state. Let `D` be their summed control-space bound per decision. Reserve
the peak overlap of those writes with all unrecyclable earlier steps. For
example, with at most `H` previous batches still occupying scratch, reserve
`(H + 1) * D` there, separately from fixed bitmap shadows. Cap outstanding
retirement cohorts, not just pinned root count: a single old pin could
otherwise strand an arbitrary number of batches. At the cap wait for the
pin or fence; report that dependency. With pins released and working
media, require the next step to fit with no user space free. If the bound
does not close, refuse the geometry before granting writes.

The cost is real: revision indexing, extra writes on splits, and a slot
walk on retirement. Batch sorted edge deltas by child leaf. Compare with
literal `(parent revision, slot)` rows as the simpler control. Reject the
interval form if retained history or random reverse writes outweigh its
savings; never run two lifetime authorities. Scrub reconciles forward and
reverse sets at one cut by ordered external runs with bounded scratch.
Disagreement quarantines space. An operator asking for *all* affected
paths gets a paged traversal from sector to record, parents, roots and
names, proportional to output and visited edges, not a constant-time claim.

Physical reuse is a separate decision. Hold old placements until no
selected or recovery view, intent, provider, reader, peer or repair can
still use that birth. A free transition is durable before regrant. Trim
also takes exclusive custody of the free range through its last possible
effect; a late discard is as dangerous as a late write.

### The working set is a contract

At 1 EiB and 128 KiB records there are `2^43` records. An extra 16 bytes
per record is **128 TiB**. At 4 KiB it is **4 PiB**. A 128-byte row per
128 KiB record is already 1 PiB of media before splits, replication or
backreferences. Price encoded headers, the inverse maps and their write
amplification, not just user capacity. Sparse holes require no rows. Use
runs and packs where they actually reduce cost. Never size a RAM table by
capacity divided by minimum sector size. Use paged roots and checked wide
aggregates; an individual device offset still has to fit that device's ABI.

#### Reserve before work becomes irrevocable

One node governor owns a hierarchy of limits. The effective node envelope
is at most the configured cap and the measured host or cgroup allowance
after non-engine commitments and safety margin. A Pool has a cap and,
where configured, a guaranteed floor. Its datasets, lanes and memory zones
subdivide that budget. Reject impossible simultaneous floors. In a cluster,
reserve on each participating node; bytes available on A cannot pay for B.
The parent charges a delegated tranche in full. Children spend out of it
locally, return unused portions and reconcile on withdrawal. Never count
outstanding tranches as available. Small machines use direct debits.

```text
charged = live backing + private copies + metadata + stacks + queues
        + committed scratch not yet allocated + unused delegated credit
        + memory awaiting terminal completion or safe reclamation
charged + unspent nonborrowable progress reserves <= effective cap
```

Categories are disjoint. Converting a reservation into backing moves its
charge. Count shared physical memory once per node with accountable shares
for its consumers; a pin restricts eviction, not a second allocation. Count
page tables, retained allocator capacity, alignment, vector slack, ghost
keys, allocator metadata, socket buffers, registered pages, DMA bounce
buffers, in-flight decompression, old and new tables during resize, queue
and per-CPU storage. Track hard bytes, reclaimable bytes, grants, outstanding
pins and high-water use separately. Reconcile with actual resident and
kernel charges, not the sum of overlapping process RSS. If the kernel or a
library cannot be bounded, reserve its measured ceiling outside the usable
budget or do not claim a hard limit on that configuration.

A `Grant` is a vector, not a RAM counter. It reserves dirty logical bytes,
actual memory, physical and control space by target, log/fold capacity,
pins, issue slots, child outcomes and a path to completion. The tightest
resource wins. For each stage specify the maximum **simultaneously live**
input, output, descriptors, scratch and downstream credits. Sum concurrent
branches; use a maximum only for provably disjoint lifetimes. Stream large
requests through a bounded window. A required atomic edit must fit the
funded operation including its full persistent tail; splitting transport
must not split the atomic result. Admission cannot assume a later cache
eviction, successful dedup, better compression or a responsive peer.

Keep separate, prefunded paths for a demand read, drain/selection, last
reference release, recovery, error completion and shutdown. A worker cannot
consume the credit it needs to return its own result. Calculate the cold
floor from the actual format: maximum tree depth and row size, active member
width, allowed transform windows, minimum repair unit, replay record and
largest indivisible edit. Check it at creation, writable import, policy or
topology change and when lowering limits. The same media may be read in
smaller windows; a node unable to recover the admitted format refuses the
role before activation. Never grow the minimum decoder just because more
RAM was available to the writer.

#### Two worked envelopes

These are **falsifiable sizing inputs**, not measurements or defaults.

| Simultaneous charge or reserve | 64,000,000-byte machine, 12 MiB engine cap | 2–4 TB machine, example 512 GiB cap |
| --- | ---: | ---: |
| Fixed state, stacks, active handles, topology, slots | 2 MiB | 8 GiB |
| Demand read, commit and stop, replay, reclaim and repair reserves | 3 MiB | 16 GiB |
| Editing and sealed dirty data, including old versions | 2 MiB | 48 GiB |
| Transfer, transform and vector workspaces | 1 MiB | 24 GiB |
| Elastic residency including all index and cache overhead | 4 MiB | 416 GiB |
| **Total ceiling** | **12 MiB** | **512 GiB** |

- **Tiny.** That leaves 51,417,088 bytes for the OS, program image,
  uncharged system costs, applications and safety. Prove that remainder on
  the machine; a 64 MiB container on a server is not this test. Start with
  one local device, 4 KiB metadata pages, one bounded transfer per active
  lane and no speculative reads. Example transfer arithmetic: two 128 KiB
  input/output pairs plus two 128 KiB verification windows leave 256 KiB
  of the 1 MiB for descriptors, rounding and scratch. A further copy must
  fit or serialize. Reserve e.g. 512 KiB for demand, 1 MiB for commit and
  stop, 1 MiB for replay and 512 KiB for reclamation/repair. These slices
  have to cover their paths *with zero clean cache*. Stream path copies,
  do not pin every path through every index. Bound open handles, outstanding
  lookups and kernel references before granting them. A codec needing a
  larger indivisible window is inadmissible. Measure a minimal kernel and
  userspace configuration separately. If stacks or the OS exceed the
  envelope, report the failed fit and actual minimum, not a 64 MB claim.
- **Large.** 416 GiB with 64 KiB cache units buys at most 6,815,744
  payloads before headers. At 4 KiB the upper bound is 109,051,904; even
  64 bytes of metadata each would cost 6.5 GiB **inside** that budget.
  Allocate slabs by demand per locality domain. Keep a small routing table
  over active shards, not a directory replicated per CPU. Batch handoffs,
  counters and remote frees. Track time on remote memory, imbalance,
  coherence traffic and memory bandwidth before adding workers. No CPU
  pinning by default. Raising RAM from 2 to 4 TB need not raise dirty debt,
  queue depth or the cost of reboot.

In either envelope the dirty ceiling is also bounded by conservative
sustainable drain rate times the allowed drain time, after accounting for
write amplification and competing mandatory work. For example, 200 MiB/s of
physical service, 4× amplification and a 2 s drain budget buy at most
100 MiB of new logical debt before subtracting older work. Reduce admission
when service falls, down to zero on a blocked dependency. Set a separate
upper bound on **replay work** including worst-case metadata fanout, not just
log bytes. No controller guarantees a deadline on a failed member.

#### Every cache has a source and a price

Use one resident directory per shard, not a payload cache plus an unbounded
map telling us what the cache contains. A slot identifies backing pages,
representation, verified scope, generation, weight, current pins and state.
Keep compact fingerprints and slot IDs in fixed-size hash groups; compare
the full key and view on a hit. Bound probes, overflow and rebuild memory.
An overflow may bypass a *clean* fill. It cannot lose dirty state, claim
authority or make a record disappear. A cold metadata lookup goes to the
paged index directly. There is no recursive cache directory lookup.

| Resident data | Key / validity | Miss, sharing and pressure |
| --- | --- | --- |
| Names, negative entries, ACLs, inode projections | Namespace view, parent incarnation and version, name and relevant credential/policy epoch | Verify the page on miss. A cached name never grants access. Rename invalidates both parents. Bound negative entries and kernel lookup references. |
| Decoded pages, upper indexes, proofs, layout and free-run hints | Exact tree, page identity and revision, selected mapping or region version | Share immutable backing with checked cursors. Drop decoded accelerators first. Never allocate from a stale hint. |
| File and volume payload, compressed and decoded forms | Immutable reference and authorized representation, range, integrity and key context | One in-flight fill per compatible identity; bound waiters. Share slices, not data across security domains. Count both forms while both exist. Admit the second only for saved decode or I/O cost. |
| Dirty bytes, pending versions, user or kernel pages | Exact edit, range and writeback owner | One dirty authority. Hand off explicitly with version and error state; writeback completion of A cannot clean B. A dirty page is not a cache victim. |
| Recent misses, frequency, prefetch streams, dedup and secondary-cache hints | Bounded samples and generation-tagged handles | Fingerprints may steer policy, never prove presence or absence. A secondary hit still verifies identity. Make its index pageable too. No entry per evicted block. |
| Remote view and shared-host cache | Scope, grant, epoch, lifetime, exact version and access domain | Revalidate before serving. Recall stops new hits and drains pins. A remote clean copy cannot count as a replica or justify reuse. |

Use the [actual cache boundaries](cache-authority-model.md). Count Linux
page-cache hits and daemon misses separately; do not conclude that another
RAM copy pays from a high internal hit ratio. A shared-host transfer lends
an immutable range and returns a lease, not an unrestricted mapping. Admit
new retention at the owner. Evictability differs from residency, including
for [referenced ARC buffers][eng-arc]. Bound both pin count and bytes.

**Control loop.** Hardware discovery supplies limits, not target occupancy.
Start narrow. Track offered rate, queue age, service time, read stalls,
bytes copied, dirty age, hit cost by representation, refaults, unused
prefetch, pressure, drain and repair progress. Aggregate bounded samples
locally. Do not scan residents or maintain a history per inode.

1. On every admission enforce exact limits. On hard pressure stop speculation
   and new debt, recall idle tranches, evict unpinned clean bytes, drain or
   refuse. A limit decrease below live commitments is pending until drained;
   expose the excess. Fencing is not memory reclamation.
2. Start replacement with byte-weighted recency and reuse queues and bounded
   ghost samples. A scan gets a small probation window and bypasses on
   pressure. Repeated useful hits can promote a page. A hit sets a sampled
   shard-local reference bit, not a global list update. Protect demand and
   upper paths by measured miss penalty, not by permanently pinning them.
3. Per control interval compare the **incremental** saved wait per extra
   charged byte across metadata, payload, decoded copies, prefetch and
   second-level caches. Subtract additional CPU, transfers, eviction and
   displaced work. Use bounded shadow samples or matched windows, including
   the other caches already running. A faster lookup that moves time into
   sync or repair loses. Respect [payback and freshness](design/adaptive-marginal-payback.md).
4. Initial controller to try: require two consistent windows beyond noise,
   move at most 1/32 of elastic capacity per decision, change one resource
   per contested domain, then hold for two windows. Skip sparse or stale
   observations. Reverse on a tail or progress regression; pressure cuts
   immediately. Persist no tuning decision as recovery authority. Durable
   layout changes require an independently funded, recoverable operation.

A scan followed by a hot random set should first bypass, then grow the
useful residency. A sync storm should shrink speculative depth, reserve
terminal service and drain older edits. A stalled device should stop new
placement there, not spawn CPU workers. Report why the controller changed
course and which constraint bound it. This is feedback under limits, not a
claim to know the optimal policy for an unseen workload.

### Execution from one request to a full vector

Separate the **dependency graph** (which results permit another step) from
its **schedule** (which ready items are cheap to process together). A node
is a bounded operation over a typed frame. It can finish, split a batch,
issue work, or park a continuation. A frame crossing a process boundary
contains validated region handles and offsets, never pointers, closures or
mutable process state. A dataset transaction is not an I/O request and an
I/O vector is not a transaction.

```text
                  pin view + acquire credits
                            |
 READ: overlay -> holes / resident / resolve -> fetch -> verify -> assemble
                                   |              |       |
                                   +-- index miss +       +-- recover stripe
                                         |                        |
                                  checked page read <---- recheck identity

 WRITE: hold -> splice -> freeze -> frame bytes -> reserve exact placement
                               |       |                  |
                    metadata planner   +-- primitives     +-- member children
                               |                          |
                               +-- parent images ------> prepare + verify
                                                         |
                                      coverage <--- ordered selection

 side:  scrub / repair     trim     rebalance / rebake     drop / reclaim
             \              |               |                  /
              same checked views, child protocol and placement rules
```

#### Frames, ownership and subpipelines

- A worker owns a bounded slot arena. A local `WorkId` indexes a slot and
  carries a generation. Reuse waits for all outstanding responses. A foreign
  completion also names provider registration, import, grant, operation and
  child ordinal. Reject stale or duplicate terminals without consuming the
  live slot. Do not truncate a wide identity to fit a hot lane.
- `Frame<S>` borrows a contiguous list of ready slot IDs for stage `S`.
  A frame header carries common context, lane count, byte bound and oldest
  deadline. Use structure-of-arrays columns for the keys, offsets, lengths,
  masks and results the batch actually needs. Keep waiters, error history,
  large digests and infrequent policy state in side storage. A candidate
  32-lane vector of 8-byte handles costs 256 bytes before the header; the
  payload remains in place. Small machines use shorter windows in the same
  loop. Align independently written queue cursors, not every request.
- `SpanList` is an inline span or a bounded scatter list over charged
  backing. A producer has exclusive writable access until it seals a range.
  Readers borrow immutable slices. A transform obtains separate output or
  proves exclusive in-place ownership. Pin source pages, DMA mappings and
  keys through the final possible access. No unconditional flattening for
  checksums, transport or parity. If a device needs a bounce buffer, charge
  and count that copy. Seal or copy untrusted mutable input before checking
  it; a lifetime token alone cannot prevent an external writer changing it.
- Classify a ready vector by compatible operation, format, policy, key
  domain, target and boundary. Compact masks into the next ready frames.
  Keep error lanes and source ordinals. Merge adjacent I/O only inside the
  same permitted order, transfer limit and failure boundary. Partial results
  scatter to their own children. No waiting to fill a vector. Dispatch on
  available work, byte limit, service quantum or oldest deadline. Fuse short
  consecutive stages on the same worker. A type transition need not enqueue.
- A parent owns a fixed-size or windowed `ChildSet`. A ready result fixes an
  input to a parent image; a terminal ends custody; verified durable evidence
  counts toward protection. Track these separately. Reserve return slots
  before posting. The last required result schedules the continuation once.
  Losing a race for a mirror read does not release the losing buffer. Drain
  all issued children even on failure. Large trees are walked in windows,
  not materialized into a graph of futures.

**Example.** A frame contains a 4 KiB dirty hit, a hole, two reads of the
same cold record and one different cold record. Resolve the first two into
reply slices now. Issue two fills and keep three range waiters. If only one
fill verifies, release its waiters; send only the failed record to alternate
placement. Preserve each caller's result and error ordering. Demand can
attach to an existing prefetch but cannot depend on optional work retaining
priority or custody. If the batch shrinks to one item the worker still uses
this path.

| Pipeline | Work and returns | Bound or special rule |
| --- | --- | --- |
| Read | Resolve dirty coverage and gaps, page walk, verified fill, decode, overlay, return requested spans. | Separate metadata continuation credits. Avoid recursive index faults by direct control pointers. A failed data check may try a verified replica, never old content. |
| Write | Accept a version, share immutable input, prepare replacements and ancestors, issue disjoint writes, rejoin against grant and predecessor. | One logical edit is applied once. Payload need not be recopied between executor and commit. Unselected images are not new read authority. |
| Namespace / metadata | Batch free-ID grants, page faults and disjoint edits. Sort changed keys per page and build once. | Serialize conflicting slots or parent changes. Keep both parents, victim, timestamps, quota and open references together. A directory scan yields by rows and bytes. |
| Commit and replay | Seal a finite set, topologically finish dependencies, verify, select and release exact waiters. Fold logs in order. | Reserved service independent of ordinary queue saturation. No wait on a worker that needs this same publication turn. |
| Primitive | Fingerprint, compress/decompress, encrypt/decrypt, checksum, parity generation/reconstruction. | Shared bounded pools by primitive family, not a thread per codec, file or pipeline. A primitive only returns bytes and evidence in its authorized context. |
| Scrub / repair | Walk a stable cut and every required fragment, verify, classify, reconstruct, propose replacement, revalidate, select. | A cache hit or first valid copy cannot complete scrub. Concurrent relocation invalidates stale repair, not the live placement. Account for unverified and unreadable ranges. |
| Trim | Take an exclusive free-range ticket, issue discard, reconcile exact terminal or fence. | No discard of a reservation, live old birth or range with uncertain custody. |
| Rebalance / rebake | Select a bounded source window, verify, copy or re-encode, nominate new placement, compare source, publish, retire. | Changing policy or immutable format needs a semantic replacement when identity changes. A move alone cannot weaken protection. |
| Reclaim / snapshot deletion | Consume durable drops and old placements, release eligible runs, update summaries and cursors together. | Can run at zero optional credit. A foreground writer cannot outpace the funded drain indefinitely. |
| Send / receive / recovery | Compare pinned roots, stream changed records and exact dependencies, verify staged state, checkpoint progress. | A stream is not a second catalog. No partially exposed destination. Charge transit and staged space; resume only from authenticated cursors. |

**Primitive subgraph.** Follow the existing [transform order](TRANSFORM_PIPELINE_AUTHORITY.md).
Identity and any eligible dedup planning precede compression and encryption.
Protect the stored frame. For EC, derive shards from the specified stored
representation and bind fragment ordinals, digests and stripe geometry.
On read verify available fragments, reconstruct as needed, check the exact
stored frame, authenticate/decrypt, decompress under the declared bound and
verify the expected logical identity. Distinguish frame, fragment, logical
and metadata commitments. Fuse passes over identical bytes only for the
same verification purpose; a worker's self-reported digest is not an
independent expectation. Use established primitives and authorized key
handles. Unsupported combinations still refuse.

#### Where lockless access pays

Keep synchronization in a small set of reviewed primitives with explicit
memory-order and lifetime contracts. Lockless here describes a path, not
an end-to-end guarantee that a writer, device or sleeping reader progresses.

| Primitive | Read / producer side | Mutation, reclamation and slow path |
| --- | --- | --- |
| `ViewCell` | Load an immutable descriptor under a short read-side guard, acquire a nonzero pin while protected, recheck the published descriptor and authority. | Serialize replacement, publish the complete descriptor with release semantics. Retire only after a grace period **and** all long pins. Retry a bounded number of times, then take the short guarded path. Never load a naked pointer and increment its refcount after protection ends. |
| `ResidentShard` | Probe immutable keys under the same lifetime rule, pin and validate slot generation, read, sample use locally. | One owner or short shard lock on insert, eviction and fill coalescing. A retired slot waits for pins and readers; stop growing before retired bytes exhaust the cap. No global hit-list lock. |
| `Port<T>` | One producer fills owned slots then release-publishes its write cursor; one consumer acquire-loads it and release-returns its read cursor. Producer acquires the read cursor before recycling. | Only for a single producer and consumer. Use bounded fan-in via short per-shard locks or an owner, not a ring per CPU pair. On full, return the item; register then recheck before parking to avoid a lost wake. A wake is not the memory barrier. |
| `ConflictSet` | Plan on a pinned version outside locks, prepay resources, then check versions under guards. | Order by dataset, class, object, name or interval with a stable tie break. Coalesce overlaps and acquire in that order. On a missing page or conflict, drop guards and resume with the same operation identity. Queue contended writers fairly. |
| `RegionGrant` | Spend nonoverlapping extents and prepaid bytes locally. | Serialize refill, withdrawal, birth issuance and final reuse per region. Do not promise lock-free allocation from the last free run. |
| `DecisionSlot` | Submit immutable candidate and expected predecessor. | One selector per Pool. Hold a logical ticket over I/O, not a CPU lock. No other selector may start. A different paid edit can progress. |

For kernel pointers use [RCU lifetime rules][eng-rcu]; in userspace use a
reviewed equivalent or short locks until equivalent lifetime and pressure
bounds are established. Never wait for I/O inside a read-side critical
section. [Sequence counters][eng-seq] alone do not protect pointers. Use
[ring publication rules][eng-ring] only where the producer count permits.
CPU ordering does not replace [DMA synchronization][eng-dma], media flush
or remote fencing. Kernel callbacks obey their sleep, allocation and
[SIMD context limits][eng-fpu]. No unchecked shared-memory atomics across
process death. Retain the registration until revocation and drain.

**Visibility without a global mutation lock.** Each active shard has a
versioned head. A one-shard edit installs a complete immutable successor
under its writer guard. For a cross-shard edit, preallocate one descriptor,
link all pending heads under ordered guards and release-publish one committed
state after validation. A reader sees an old predecessor for a pending or
aborted edit. For a multi-key read, pin all observed versions and validate
heads and descriptor states again in a second pass starting after the last
first read. Monotonic generations prevent ABA. Retry on change, then use
ordered guards to capture the pins. Keep descriptor chains bounded by
folding committed heads and limiting open edits. No per-read global epoch
increment. Capture a cut by closing the current admission generation,
draining its bounded active editors and freezing the committed shard heads.
A selector cannot see half a linked edit. Order the admission switch with
both admission and pinning; a read spanning a switch must retain one coherent
view or restart before returning bytes.

Do not wait for memory, fault a page, enter transport, join a child or take
a lifecycle drain under a conflict guard. A rare operation with an unbounded
read set (for example a deep ancestry check during rename) takes a scoped
namespace-change exclusion token, walks in bounded windows, rechecks the
fence and applies a bounded edit. It must not pin the entire ancestry or
hold a CPU lock while waiting. Queue behind this token only mutations that
can invalidate the walk. Bound pending tickets and report the blocked scope.

#### Host scheduling and progress

The userspace host has **separate shared read and write pools across all
mounts and Pool processes**. Ordinary requests use them, not only optional
transforms. No mount-local pool, hybrid inline fallback or second scheduler
inside a block export. Keep distinct scrub/repair, trim and rebalance/rebake
pools. Reserve progress for commit, recovery and release. A small host can
park inactive workers and time-share cores; it cannot multiplex all classes
onto one blocking worker. Keep the accounting and graph in kernel mode,
not the userspace executor. No per-dataset thread, busy loop or CPU affinity
requirement.

Schedule per active Pool then dataset by deficit in bytes and estimated work,
with an age limit and reserved service for mandatory lanes. Bound each turn
in instructions or rows, bytes and fanout. Cap outstanding transfers per
member and link. Start with one window; grow only while useful throughput
rises without deadline regressions. Use measured bandwidth times service
latency divided by transfer size as a concurrency estimate, not a grant.
Shrink on queue inflation, timeouts, memory pressure or stalled returns.
An idle device is not evidence that a compressed workload needs more I/O.

A small transform runs on its already admitted pipeline worker. When the
observed queue of runnable primitives and CPU cost exceed handoff and
cache penalties, lend a bounded vector to the appropriate shared primitive
pool. Require spare CPU, byte and return credit. Park the continuation,
release the worker, resume once on its original lane. Reduce parallelism
with hysteresis. Workers cannot synchronously call back into their parent
queue. A short repair quantum must progress even during a read flood;
close and sync cannot depend on obtaining optional scrub or prefetch slots.

**Full-queue test.** Reserve a return cell for every issued child and a
continuation before splitting. A saturated write pool can stop new writes,
but cannot occupy the read reserve, consume the return cells or keep a
selector waiting for a worker it has pinned. A missing child consumes its
own grant until terminal or effective fence. The read reserve covers at
least one cold lookup plus data step, not just a cache hit. At high space
pressure, schedule the oldest actionable release and its required metadata
I/O before more optional work. If the only candidate needs a live snapshot,
report that constraint; don't spin a cleaner. At shutdown stop new opens,
stop new work, drain or fence every issuer, satisfy final barriers, then
retire the endpoint and complete export in the required carrier order.

### One decision through recovery

Use one open epoch and one closing or sealed epoch per Pool to start.
Their combined debt fits one budget. Split work by active dataset and
key range, not by carrier. Keep the serialization point small: admission
validates the live edit; the selector validates the predecessor, fence,
resource transfers and evidence for the changed paths. Data transforms,
index walks, allocator search, member waits and graph verification must not
run under one owner mutex. A second writer may prepare an independent
edit, not choose a second successor.

#### An actual mixed cut

Suppose the selected predecessor is C40. A file write A replaces bytes
`[0,4096)`; a block write V changes one block of a different dataset. A
file sync captures A. B overwrites the same file range after the fence.

1. A and V acquire different grants under the same ledger. A reads through
   its accepted overlay. The file sync pins A's bytes, old edge, required
   metadata and any earlier dependencies. B needs separate credit for the
   overlap; it cannot change the image promised to A. If accepted, B is the
   live read source even while A is being selected.
2. The volume FLUSH closes V's earlier queue prefix. If both cuts are
   ready, sort the **edits** by page, build each shared ancestor once, and
   price a single successor to C40. Do not combine two roots computed from
   C40. If V is missing an input and independent, let A progress; retain V's
   grant and rebase its delta on C41. A required shared predecessor cannot
   be skipped. A barrier already issued cannot cover a later append.
3. Suppose V's child returns first. The terminal gives the slot back after
   its bytes are safe to release, not the right to answer FLUSH. For a joint
   cut both graphs have to verify before selecting C41. Queue a required
   close result separately; its member error is not hidden by publication
   of another edit. Never require a new arrival to run a continuation.
4. Install C41, advance only covered waiters, and retain B's overlay and
   debit. If the owner dies before B is durably covered, fresh import must
   expose A and V for the acknowledged joint cut. If B was also selected,
   expose B. Never clear B's dirty range on A's completion. If the two
   cuts were separate, compare each result with its own coverage.

The same rule applies to rename over an open victim: the two directory
edits, victim link count, persisted orphan hold and parent updates are one
edit. Recovery cannot pick one parent from each root. The last close drops
the orphan hold only after all surviving handles and obligations permit it.

#### Selector and log

1. **Prepare.** Under an exact predecessor and writer epoch, assign fresh
   ranges outside all protected views. Charge space and checks for every
   target, including receipts and metadata. Write immutable data and changed
   pages, then obtain the required durable barriers and independent readback
   evidence. Verify exact lengths, frame identities, current epoch, policy,
   distinct target identities and failure domains. Count neither a queued
   request nor a synthetic, duplicate or wrong-generation receipt. A large
   cut can use multiple bounded prepare windows; none selects a root.
2. **Select.** Preserve the prior decision while writing the next protected
   slot. Bind predecessor, cut, writer incarnation, topology, catalog, typed
   roots, policies, placement, space maps, holds, retirements and log cuts
   by exact commitments. Require the layout's decision evidence, barriers
   and readback. The selected closure, not append order, is authoritative.
   No speculative write may enter a region an existing recovery scanner can
   accept. Change the recovery rule and all its writers together.
3. **Join.** Recheck the exact mounted semantic root and any required table,
   update the served view, account for outstanding pins and release only
   covered claims. A failure here after selection fences the import. Keep
   caller acknowledgement distinct from the on-media decision.
4. **Recover.** Establish exclusion over the old owner, providers and device
   access before writable activation. Read the bounded selector set; validate
   the decision, bootstrap, selected roots and replay bounds. Resolve a
   partial decision by the defined layout rule or refuse. Do not silently
   choose an older root if the selected one is damaged. Replay selected
   uncovered work in order and resume durable cursors. Check each lazy page
   on first use and fail the affected operation on corruption. Do not advertise
   a full integrity scan from a successful import. Keep any existing stronger
   admission checks until the replacement proves equivalent protection.

**First bring-up:** use checkpoint coverage for new durable paths. Preserve
all already accepted intent obligations. **Target for small synchronous
operations:** bounded per-dataset intent areas and a compact Pool decision
covering exact prefixes. An entry binds edit identity, base, dependencies,
replayable semantic delta or stable bytes, allocation claims and replay cost.
The Pool decision advances only compatible prefixes with durable evidence,
not a second autonomous log head. No replay by pathname. An ineligible
operation waits for a checkpoint. Preserve ordering if a checkpoint would
pass an older intent. A full ring forces fold using reserved capacity.

Fold into the same page editor, record the applied prefix in the selected
checkpoint, then free log space only when every required recovery image has
advanced. A second crash must either repeat the exact unselected fold or see
its applied marker, never debit space twice. Budget the selected but unfolded
allocations in every subsequent admission. Compare the cost of the decision,
fold, lifetime tracking and restart with a small checkpoint. If the log still
rewrites the same closure or misses that comparison, remove the extra route.

| Failure point | Required action |
| --- | --- |
| No effect, offer rejected | Return the unspent grant to the operation, restore the previous overlay and unmodified obligation; park or replan without changing the caller's guarantee. |
| Known rejected member write at strict close | Deliver the error at close, keep the admitted data readable and charged. Unrelated safe work may progress. No implied sync acknowledgement. |
| Attempted publication, uncertain barrier, failed verification or lost provider custody | Stop affected mutations and success replies. Preserve pins and claims until exact reconciliation or an effective fence. No alternate publisher or clean retry. |
| Prepared, not selected | Ignore the candidate on recovery. Reuse its ranges only when no stale writer or transfer can still touch them. |
| Selection possibly durable, reply lost | Resolve the exact decision on recovery. An unacknowledged operation may have committed; never infer absence from the missing reply. |
| Bad selected dependency, conflicting selectors, stale topology or unreadable allocation state | Recover from verified redundancy for that exact identity if allowed, otherwise refuse or report integrity failure. Never guess free space or roll back an acknowledgement. |

#### The network adds two interfaces

**Who may act?** `Authority<Local>` is the imported device claim and local
incarnation. `Authority<Cluster>` requires the committed configuration,
term, holder incarnation, scope and granted rights. Establish authority at
open and revalidate at the final point of mutation and selection. Local
builds have no peer map or lease renewal path. A cluster adds a control
protocol to the same transaction owner, not a second catalog, filesystem
or block engine. [Mode changes](adr/0007-local-and-clustered-posix-block-modes.md)
still require an explicit drain and ownership transfer.

**Where does the I/O run?** A `MemberOp` is either local submission or a
bounded request to the exact member owner. Remote submission carries the
fence, operation identity, expected old state, range, reservation, birth,
content commitment and required result. The receiver checks the grant at
issue, records the necessary outcome and returns exact evidence. Never
turn a peer's success into a local offset. A control majority establishes
one decision order, not data durability. Require both the committed decision
and the specified storage evidence. A reachable minority cannot issue new
rights. A two-node configuration that loses its deciding majority stalls
rather than assuming a timeout identifies the surviving writer.

Use a bounded replay window per active session. Bind `(epoch, session,
sequence)` to the request commitment and outcome. A repeat with identical
input returns the reconciled outcome; a conflicting repeat fails. Persist
acknowledgement watermarks before evicting results, reject old sequences
rather than executing them again, and stop granting new work when an
unreconciled window fills. Recover this state with the same decision order.
Bound retransmissions, registered memory, per-peer bytes and total fanout.
Separate credit for recall, recovery and return traffic from bulk data.

A live remote cache hit needs current read authority or an explicitly
pinned historical view. For conflicting access stop new grants, recall
existing rights, flush dirty owners, invalidate conflicting kernel and
remote views, and drain old terminals. A disconnected writer requires a
fence **where old I/O can still happen**. A stale completion check alone
cannot prevent a delayed overwrite or DMA. If the device, transport or
client cannot enforce exclusion, quarantine the affected ranges and refuse
transfer. A reconnect or lease timeout is insufficient. Transfer the final
selected cut, replay bounds, outstanding holds, deduplication window and
allocator grants, then activate the successor. Apply the same rule to a
member replacement, degraded import, rebuild, roster change and export.

Keep device discovery, lifecycle labels and topology decisions separate
from dataset transactions. For removal, stop new placement on the member,
walk its physical inverse index, move and verify each required copy, and
recheck for residual placements, historical views and provider custody
before committing retirement. Persist a bounded cursor. A crash midway
cannot make an incompletely evacuated member disappear from the roster.

**Scaling limit.** Let `b` be completed edits per decision and `t` the
non-overlappable decision service time. Sustainable publication cannot
exceed `b/t` edits per second. An arrival rate of a million edits/s at a
1 ms decision interval requires at least a thousand edits per decision,
even with unlimited CPU. A single synchronous stream may offer only one.
Do not wait a millisecond to fill a batch. Shard preparation and ownership
of grants; return compact verified subtree deltas to the selector. Measure
bytes and CPU reaching that selector per changed page. No full cluster
broadcast for a point write, no permanent per-client-by-device table.
If the single-Pool frontier still dominates, report that limit. The
[partitioned publication alternative](design/adaptive-storage.md#scale-the-authority-as-well-as-the-data-path)
needs a new proof of consistent cuts, allocation isolation, transfer and
cross-domain atomicity; it is not a knob in this design.

### Replace the existing path and try to disprove the design

**Source baseline: `tidefs/tidefs@41a7d0159b`.** The scope change after
that pin is documentation only. These are concrete replacement points,
not estimates based on package names. Keep the operating carriers. Change
who makes the decision and what they have to hold.

| Starting point on the pin | Change and work that must disappear |
| --- | --- |
| [FUSE](../apps/tidefs-posix-filesystem-adapter-daemon/src/fuse_vfs_adapter.rs) `write`, `flush`, `fsync` → [VFS](../crates/tidefs-local-filesystem/src/vfs_engine_impl.rs) → [mounted owner](../crates/tidefs-local-filesystem/src/lib.rs) `SharedPoolDatasetOwner`, `prepare_mounted_commit` | Move request execution off dispatch. Remove the owner mutex from page walks and member waits. Replace the unconditional `flush_all_write_buffers` at commit with the funded dependency closure. Keep real `FLUSH`, last-release, lock and error semantics. |
| [Volume backend](../apps/tidefs-block-volume-adapter-daemon/src/canonical_volume.rs) → [runtime](../crates/tidefs-pool-runtime/src/lib.rs) `publish_volume_writeback`, `try_publish_combined_filesystem_checkpoint`, `try_select_shared_checkpoint` → [Pool](../crates/tidefs-local-object-store/src/pool/mod.rs) `try_put_canonical_root_with_shared_dependencies` | Keep the common publisher. Move physical eligibility and pricing out of the two semantic callers. Share one reservation, dependency plan and issue/return machine for singleton, mirror and other admitted layouts. Do not add a file-specific checkpoint variant. |
| `FileSystemState`, [directory pages](../crates/tidefs-local-filesystem/src/directory_table/disk.rs), [indexed manifest](../crates/tidefs-local-filesystem/src/encoding.rs), [volume spans](../crates/tidefs-pool-runtime/src/volume_ranges.rs) | Keep ordered leaves and checked slices. Replace resident global inode, directory, extent and key-position maps with bounded cursors. Eliminate rebuilding a complete authenticated transaction or scanning all inodes to find one row. |
| [Catalog](../crates/tidefs-dataset-catalog/src/lib.rs) `DatasetCatalog`, `CanonicalPoolRoot`, `encode_pool_root`, [recovery](../crates/tidefs-local-filesystem/src/recovery.rs) `load_selected_filesystem` | Stop encoding all catalog names and root entries on every unrelated data sync. Replace rebuilding mounted state at import with verified roots and a bounded recovery suffix. Do not conflate first-access cost with import savings. |
| [Store](../crates/tidefs-local-object-store/src/store.rs) `LocalObjectStore`, `scan_block_device_for_index`, [raw inventory](../crates/tidefs-local-object-store/src/store/raw_inventory.rs) | Replace the all-live key index, history and scan-dependent free-space reconstruction with selected placement, reverse and region roots. Stop making independent writes wait for one replay-visible append tail. |
| [Governor](../crates/tidefs-cache-core/src/governor.rs), [weighted ARC](../crates/tidefs-cache-core/src/weighted_arc.rs), mounted cache projections | Turn separate limits and resident estimates into transferable charged backing. Keep distinct policy queues, remove duplicate payloads and uncharged directory growth. |
| [Replicated-volume apply](../crates/tidefs-pool-runtime/src/replicated_volume.rs), [cluster control](../apps/tidefsctl/src/commands/cluster.rs) | Bind the applied projection to the exact committed operation and placement evidence. Neither a fixed voter set nor a local mirror proves general clustered storage. |

**Implementation order within one integration.** First model grant
conservation, visibility, cut coverage, edge equivalence and retirement
across crash. Then implement the shared page and reference operations,
control-space bootstrap and checked readers. Switch admission, edit,
publication, replay and reclamation together. Route both front ends and
side jobs through the common scheduler, move real cache ownership and
remove old decisions. Port the [native catalog](../kmod/src/ordinary/catalog.rs),
[publisher](../kmod/src/ordinary/publish.rs), [block reader](../crates/tidefs-block-kmod/src/ordinary_member.rs),
[VFS reader](../crates/tidefs-kmod-posix-vfs/ordinary_mount/envelope.rs),
guest, offline, repair, send/receive and clustered consumers of changed
records in the same cutover. Use the [unreleased layout rule](UNRELEASED_AUTHORITY_POLICY.md#core-rule):
no version bump, fallback reader or independently writable old stack.
Keep named external contracts. This order does not authorize adding new
product functionality before its performance gate.

Start with [independent placement](../proofs/local-root/IndependentPlacementCommit.v),
[mapping pages](../proofs/local-root/AuthenticatedMappingPage.v),
[page retirement](../proofs/local-root/IndexedPageRetirement.v),
[host lane budgets](../proofs/local-root/HostExecutorLaneBudget.v),
[slot retirement](../proofs/frame-join/SlotRetire.v) and
[cluster replay](../proofs/cluster-delegation/CrashReplay.v). Extend their
properties before implementing new transitions. In particular prove that
compressed owner runs denote the literal edge set at every interrupted
cursor, a frozen edit is visible all or not at all, every required terminal
has reserved room, and a selected or physically pinned birth cannot be
regranted. Model weak-memory publication separately from crash ordering.
Device, kernel and peer assumptions need real tests. Review the complete
integration before building, checking proofs or measuring it.

#### Check the generated path

For each hot loop specify the machine work it buys. Distinguish vector
scheduling from SIMD. The former groups independent jobs; the latter is
useful for suitable key lanes, checksums, byte comparisons, codecs and
parity, not every pointer traversal. Select a supported implementation at
initialization or per compatible batch. Keep scalar tails and an identical
portable path. Avoid a CPU-feature test, virtual call, reference-count
bounce or heap allocation per record. Use static specialization only for
hot, finite choices. Share cold error paths. A larger instruction footprint
can lose more than the saved dispatch.

Inspect the **linked** release binaries, service and native modules actually
used for the run, with their real feature sets, compiler, target, LTO and
build IDs. Keep matching debug symbols. Disassemble the sampled caller as
well as any out-of-line callee with `llvm-objdump -d --demangle` or the
target equivalent. Check layout and stride, stack frames, spills, panic and
allocation edges, indirect calls, locked instructions, vector width, tails
and bytes moved. Compare portable and dispatched paths on supported CPUs;
validate the untaken path as well. Assembly alone cannot count executions.
Match instruction and allocation profiles, cache and branch misses, bus
traffic, contention and scheduler traces to delivered work.

| Loop | Expected code and rejection signal |
| --- | --- |
| Resident read hit | Bounded group probes, full key and view check, lifetime protection and needed reply transfer. Investigate any allocator, mandatory global write, serialized IPC for each stage or full-body copy. |
| Range splice and page seek | Borrowed validated slots and path-local edits. Reject full map materialization, dynamic comparison dispatch per key or repeated verification of an unchanged page inside one valid pin. |
| Frame classify and transform | Dense ID iteration, bounded compaction and direct or batch-selected kernels. Reject a boxed future per child, mandatory flattening, unbounded gather, slower width-one latency or an architecture-specific result difference. |
| Admission and completion | Move slot ownership, debit a local grant, batch returns. Reject global cache-line traffic proportional to vector width, duplicate callbacks or hidden lock-held member I/O. |
| Prepare and publish | Work follows changed paths, actual placements and required verification. Reject duplicate encoders, per-object round trips through a central owner or recopying unchanged datasets. |

#### Carrier decisions

- **Serial floor.** In the [8,192-file trace](../validation/source-tree-slice/linux-7.0-full-owner-cut-comparison.md#measure-member-waits-inside-close),
  member syncs inside close alone occupied 27.510 s. OpenZFS finished
  through final sync in 1.823679 s. That leaves about **223 µs per file**
  even with all other work free, versus **3,358 µs** in those waits. This
  historical trace includes scheduling. It is not a device latency bound.
  Start an exact required seal as soon as possible and reuse its verified
  result if still current. Recompute the non-overlappable part on matched
  hardware. If it alone exceeds the budget, report the contract or media
  constraint. Do not hide a changed close guarantee behind an executor.
- **Same-mount progress.** Hold A's real content barrier. With spare grants
  require B's write and read through another handle and C's cold read to
  finish before release. Delay a required waiter. Exercise [failed member
  writes](../validation/mounted-close-member-write-failure/README.md),
  duplicate descriptors, last release, interruption and provider death.
  Hold a read and a write separately at width one and two on the same
  mount, across mounts and across two Pool processes. Check actual routing,
  terminal capacity and no hidden private worker.
- **Mixed durability.** Repeat the mixed cut in both orders with selection
  held, partial prepare, torn selector, wrong receipt, one mirror advanced,
  altered table, lost reply and a second crash during recovery. Use an
  independent acknowledged-state ledger. Reopen through fresh processes;
  distinguish process loss, guest loss and physical power failure. Check
  sync and first-sync tails, not just aggregate bandwidth. Exercise real
  multiqueue preflush/FUA, resize, sparse overwrite, zero, discard and
  filesystem-on-volume against a zvol.
- **Footprint and lifetime.** On fixed hardware grow cold population by
  orders of magnitude, then vary RAM independently. Test cold random paths,
  hot directories, scans, hard links, giant sparse offsets, snapshots,
  clone branches where admitted, stalled readers and last-reference drops.
  Refill fragmented media through multiple turnovers during scrub, repair,
  relocation and trim. Require bounded peak memory, bounded replay, a
  plateau in deferred work, useful background progress and real space reuse.
  A reduced import time paid back in the first traversal is not a win.
- **Scale.** Sweep offered concurrency and available cores independently.
  Compare equal durability, freshness and failure domains against CephFS
  and RBD for clustered behavior. Vary clients and nodes on **one Pool**.
  Include a hot directory, checkpoints, slow peers, recall storms, holder
  loss, partition, reconfiguration, rebuild and repeated old-writer I/O.
  Report the bottleneck and unavailable operations, not just total IOPS.

Apply the [performance gate](TEST_SIGNAL_POLICY.md#performance-acceptance)
to the complete installed path. Alternate at least three measured runs per
side. Require at least OpenZFS throughput and no worse p95, allowing only
measured noise capped at 5% per metric. Time the applicable preselected
xfstests rows and set against a supported reference, each at most 1.25×.
Report misses and refusals separately, including configurations unable to
boot. Include final drain, recovery, first access and export. Recheck the
[full archive](../validation/source-tree-slice/linux-7.0-full-owner-cut-comparison.md#repeat-with-counters-on-the-full-tree)
that took 658.82 s versus 28.80 s through sync and 70.50 s versus 3.42 s
to ready. No subsystem result certifies the architecture.

[eng-file]: https://github.com/openzfs/zfs/blob/zfs-2.4.1/module/zfs/zfs_vnops.c
[eng-zvol]: https://github.com/openzfs/zfs/blob/zfs-2.4.1/module/os/linux/zfs/zvol_os.c
[eng-dbuf]: https://github.com/openzfs/zfs/blob/zfs-2.4.1/module/zfs/dbuf.c
[eng-txg]: https://github.com/openzfs/zfs/blob/zfs-2.4.1/module/zfs/txg.c
[eng-zio]: https://github.com/openzfs/zfs/blob/zfs-2.4.1/module/zfs/zio.c
[eng-abd]: https://github.com/openzfs/zfs/blob/zfs-2.4.1/module/zfs/abd.c
[eng-zil]: https://github.com/openzfs/zfs/blob/zfs-2.4.1/module/zfs/zil.c
[eng-brt]: https://github.com/openzfs/zfs/blob/zfs-2.4.1/module/zfs/brt.c
[eng-metaslab]: https://github.com/openzfs/zfs/blob/zfs-2.4.1/module/zfs/metaslab.c
[eng-arc]: https://github.com/openzfs/zfs/blob/zfs-2.4.1/module/zfs/arc.c
[eng-vpp]: https://github.com/FDio/vpp/blob/v25.06/src/vlib/node.h
[eng-caps]: https://docs.ceph.com/en/latest/cephfs/capabilities/
[eng-rcu]: https://docs.kernel.org/RCU/whatisRCU.html
[eng-seq]: https://docs.kernel.org/locking/seqlock.html
[eng-ring]: https://docs.kernel.org/core-api/circular-buffers.html
[eng-dma]: https://docs.kernel.org/core-api/dma-api-howto.html
[eng-fpu]: https://docs.kernel.org/core-api/floating-point.html

## Current Runtime And Authority Map

| Stage | Current source | Current behavior | Verdict |
|---|---|---|---|
| Create | `apps/tidefsctl/src/commands/pool.rs`, `crates/tidefs-pool-import/src/create.rs` | Writes dual labels plus initial fixed-region VBCR/VRBT bootstrap state and leaves the pool exported. | Keep label/bootstrap creation; stop treating the fixed-region root as mounted filesystem state authority. |
| Import for mount | `apps/tidefsctl/src/commands/mount.rs`, `crates/tidefs-pool-import/src/lib.rs` | Selects the highest complete redundant label family, validates exact topology-roster and lifecycle agreement plus feature, encryption, and pool-state agreement; acquires the exact import lock; opens devices at the selected copy offsets; activates writable ownership without dropping label extensions; reports removal state; and retains matching export/release. It does not select a fixed-region root, apply `min_epoch`, replay transactions, mount a placeholder namespace, or initialize VRBT. | Keep as mounted device admission only. Pool-backed filesystem root selection and replay belong below `run_mount`; full explicit `pool_import` retains its separate recovery behavior. |
| Carrier open | `apps/tidefs-posix-filesystem-adapter-daemon/src/lib.rs::run_mount` | Opens `PoolDatasetOwner` on the runtime metadata directory plus the devices, resolves the filesystem dataset, applies the selected sync, timestamp, capacity, writeback, maintenance, transform, and validation controls, shares it through one `SharedPoolDatasetOwner`, wraps the filesystem projection in the one VFS/FUSE session, and publishes that same owner live. | This is the only local mount runtime implementation. |
| Object authority | `crates/tidefs-local-object-store/src/pool/mod.rs` | Opens the same labeled devices as a `Pool`, owns placement/device I/O, and persists object records and pool labels. | Keep as the only object/device I/O authority. |
| Capacity | `Pool::pool_stats`, `PoolRuntime::physical_capacity`, filesystem dataset capacity projection | The opened `Pool` owns exact live physical use and final write refusal across filesystem and volume objects. `PoolRuntime` exposes that state without another counter ledger. Filesystem statfs, quota, and admission use the restrictive combination of their logical dataset projection and the live Pool view. Mounted filesystem and volume operations serialize through `SharedPoolDatasetOwner`, so a committed volume write is visible to the next filesystem decision. | Keep one physical owner at Pool; never reconstruct physical free space from filesystem logical counters. |
| Volume export | `PoolRuntime::open_volume_export`, `PoolVolumeBackend` | The runtime admits one active backend per volume `DatasetId` and the returned handle owns its process-local RAII pin. Standalone, mounted, and clustered constructors use the same gate. Conflicting lifecycle/root mutations refuse before publication or reclaim; backend drop releases the pin, while reopen starts with no transient export state. | Keep export ownership in `PoolRuntime`; never add an adapter registry or host-side marker. |
| Filesystem root/recovery | `crates/tidefs-local-filesystem/src/{lib,recovery}.rs` | Selects Pool-backed root-slot records, validates content through Pool receipts, replays intent and commit-group state, and constructs live filesystem state. | Keep and focus as the single mounted transaction/root/recovery authority. |
| Dataset/inode/namespace | `FilesystemDatasetEngine`, `FileSystemState`, `DatasetInodeAuthority`, FUSE maps | The filesystem engine owns durable dataset, root, inode, and directory state beside the neutral `PoolRuntime`. `VfsLocalFileSystem` has no second inode projection, and the selected adapter has no second namespace attachment. FUSE lookup/forget references remain adapter-local maps. The former standalone namespace and inode-table packages plus their validation-only or duplicate persistence tests had no mounted consumer and were removed. | Keep every durable decision in the dataset authority; keep kernel-reference state as an adapter-local derived projection. |
| VFS/FUSE | `vfs_engine_impl.rs`, `fuse_vfs_adapter.rs` | VFS calls local-filesystem for lookup and mutation semantics. The adapter projects engine results, handles, lookup references, caches, replies, and FUSE lifecycle without another namespace owner, merged directory view, or mutation fallback. | Keep VFS as the semantic owner and FUSE as a derived kernel transport projection. |
| Status/admin | `live_owner.rs`, `apps/tidefsctl/src/commands/live_owner.rs` | The owner socket delegates filesystem-specific live work to the mounted engine and refuses reopening active devices behind it. Pool get/set/list-properties/integrity and device status/removal/replacement bypass VFS dispatch through `SharedPoolDatasetOwner`. Mounted block open/read/write/zero/flush also lock that same owner for one operation and use its `PoolRuntime` directly. For bounded present-member removal/replacement, that runtime authenticates every active filesystem root and every data-retaining snapshot-table root owned by those filesystems, copy-on-write relocates current and captured content manifests, durably queues predecessor manifests, and publishes each filesystem state plus all of its changed typed snapshot roots before topology publication. Versioned checksummed label lifecycle records, not runtime-directory side files, bind the Pool/member GUID authority needed to resume before receipt recovery. | Keep and thin; status and every attached carrier must describe and mutate the same imported Pool and canonical root. Do not add another runtime or filesystem-shaped Pool forwarding surface. |
| Shutdown/export | `run_mount`, `fuser::BackgroundSession::join`, `PoolDatasetOwner::close_mounted`, `run_ublk_live_device`, `PoolImportOwner::export`, live-owner `stop` | The mounted carrier drains and joins FUSE before its explicit Pool/filesystem-owner close commits, syncs, and fences later publication. The block carrier stops admission, drains all requests, completes the final writable flush, and removes the ublk device through `STOP_DEV` plus `DEL_DEV`. Pool labels export only after the owning carrier's fallible close succeeds, and endpoint cleanup is last; a close failure leaves the Pool active and import-locked for recovery. | Preserve each carrier's close-before-export order and make every failure explicit to the operator; a report or destructor fallback must never turn an unclean close into clean export authority. |

### Offline remote filesystem send

The optional `snapshot send --target-addr` copies a VFSSEND2 stream from an
exported source. The sender and storage node use the existing transport
handshake with provisioned credentials and exact peer trust. They do not use
handshake identity discovery as trust. The storage node checks this authority
before it decodes or stages a receive and authenticates published roots with
its own configured key. The source root key stays at the source. A remote
refusal does not publish an optional local copy.

Encrypting a key sent by the sender would still give the receiver custody of
the source key. Keeping the receiver's key local avoids that dependency. The
remote path still buffers the complete stream; sender and receiver memory and
transport limits bound the size of one transfer. This is not a new streaming
or recovery design. Verify the change with different source and receiver keys,
an exact reopened payload, and refusal when peer trust is missing or wrong.

## System-Level Shape

The repository is not short of implementations; it has too many overlapping
ones in the default graph:

- 163 root-workspace packages plus four excluded fuzz packages are present.
- The default normal dependency closure of `tidefsctl` is 71 of 163 workspace
  packages (181 total); selecting its explicit `full` feature reaches 97
  workspace packages (219 total). Its manifest now has 16 required and 13
  optional normal dependencies. The default parser, help, source modules, and
  direct dependency edges therefore carry only the local pool, mount, device,
  dataset, snapshot, defrag, live-owner, and status families.
- The POSIX daemon now has 32 direct normal dependencies in its default local
  build and 38 with its explicit `full` feature. Its default has no direct
  normal edge to block-volume core, `bincode`, cluster, performance-contract,
  POSIX receipt schema/package-profile, workload, or clustered lock-service
  packages. The daemon has no performance-contract edge in any feature set.
  `cluster` owns clustered mount, LOCK forwarding, lock-service, and membership
  authority; `receipt-demo` and `workload-telemetry` each own one optional
  source/dependency family. `full` aggregates them with the retained data-policy
  and replication forwarding features for development packaging.
- The daemon's default normal tree reaches 70 of 163 workspace packages (166
  total packages including external crates), versus 87 workspace and 187 total
  with `full`. Its default carrier also excludes the distributed, claim,
  performance, storage-intent read-serving, and quorum-write families removed
  from the standalone `tidefs-local-filesystem`; its explicit features restore
  the adapter's retained cluster, replication, data-policy, receipt, and
  telemetry surfaces.
- `fuse_vfs_adapter.rs` is 43,303 lines, `local-filesystem/src/lib.rs` is
  18,698, `vfs_engine_impl.rs` is 15,835, the shared daemon `lib.rs` is 2,082,
  and the binary daemon `main.rs` is 771 lines. The remaining size is
  concentrated in the FUSE, local-filesystem, and VFS carriers plus focused
  validation orchestration.
- Mounted pool admission no longer selects fixed roots or replays filesystem
  transactions; Pool-backed local-filesystem recovery owns mounted state.
- The default `tidefs-local-filesystem` normal tree is 57 workspace packages
  (134 total) and excludes device-removal, replication-model, erasure-coding,
  claim-ledger, performance-contract, storage-intent read-serving, and
  quorum-write families. Its explicit `full` feature restores the retained
  optional subsystems and reaches 94 workspace packages (183 total).
- These normal-edge counts use `cargo tree --locked --offline
  --no-default-features -e normal -p <package>` and add `--all-features` only
  for the corresponding `full` census. Keeping `--no-default-features`
  explicit prevents unrelated workspace feature unification from inflating a
  carrier's reported default closure.
- Mounted validation now uses `tidefsctl pool create` plus `tidefsctl pool
  mount` or focused library tests. The daemon binary retains only
  development test orchestration and constructs no local mount, recovery,
  namespace, FUSE, or shutdown stack.
- The default daemon's public mount authority is standalone-only. Cluster lease
  decoding, cluster authority types, placement wrapping, and their tests compile
  only with `cluster`. Receipt-demo parsing/help/source compiles only with
  `receipt-demo`; workload observation/cache modules and their read/write/fsync
  logging hooks compile only with `workload-telemetry`. Production scrub
  scheduling remains local runtime behavior bounded to one record and one MiB
  per tick, without a second validation-artifact contract in the mount carrier.
- `tidefsctl` owns block-volume, cluster/transport, kernel/validation
  diagnostics, receive-merge, remote snapshot transport, and storage-intent
  policy command families behind explicit Cargo features. Its `cluster` feature
  selects the daemon cluster boundary, while full workspace Nix packaging
  selects both `tidefsctl/full` and daemon `full`. Focused default daemon
  packaging contains default `tidefsctl` plus the default daemon and supplies
  the pool-remount lifecycle row, so that outer carrier test has no optional
  daemon feature compiled in.

This is the governing diagnosis: TideFS's first product spine is obscured by a
large default dependency closure and duplicate authorities. Particular defects
must be repaired only after assigning them to the target owners above.

## Source Layer Map

| Layer | Representative source | Source role |
|---|---|---|
| POSIX/FUSE adapter | `crates/tidefs-fuser` (package `fuser`), `tidefs-posix-filesystem-adapter-reply`, `tidefs-posix-filesystem-adapter-workers-io`, `tidefs-posix-filesystem-adapter-workers-locks`, `tidefs-types-posix-filesystem-adapter-core` | FUSE protocol binding, reply construction, I/O dispatch, lock dispatch, and adapter types for the userspace mount path. These consumers sit above storage core; storage-core packages do not depend on adapter-owned traits or worker packages. |
| VFS and namespace | `tidefs-vfs-engine`, `tidefs-local-filesystem`, `tidefs-dir-index`, `tidefs-extent-map`, `tidefs-object-io` | Local filesystem operation dispatch, path resolution, inode state, directory indexing, file extent mapping, and object offset bridging. The standalone namespace and inode-table packages were removed after the selected carrier stopped consuming them. |
| POSIX metadata and access checks | `tidefs-permission`, `tidefs-posix-acl`, `tidefs-xattr-storage`, `tidefs-posix-semantics`, `tidefs-inode-attributes`, `tidefs-types-vfs-core` | Permission, ACL, extended-attribute, inode-attribute, semantic-definition, and in-process `LockList` advisory-lock code used by the local filesystem path. |
| Local object and pool storage | `tidefs-local-object-store`, `tidefs-block-allocator`, `tidefs-space-accounting`, `tidefs-commit_group`, `tidefs-intent-log`, `tidefs-pool-import`, `tidefs-pool-scan`, `tidefs-pool-allocator`, `tidefs-spacemap-allocator`, `tidefs-reserve-ledger` | Local object persistence, allocation/accounting, transaction grouping, intent logging, pool scan/import, and reserve-ledger ownership. |
| Dataset and cleanup state | `tidefs-dataset-catalog`, `tidefs-dataset-lifecycle`, `tidefs-dataset-properties`, `tidefs-dataset-feature-flags`, `tidefs-cleanup-queue-core`, `tidefs-reclaim-queue-core`, `tidefs-reclaim`, `tidefs-segment-cleaner`, `tidefs-compaction`, `tidefs-dedup` | Dataset metadata, segment maintenance, compaction, and dedup model code. The mounted logical reclaim queue is a Pool-receipted filesystem system object persisted before root publication; object-store receipt-bound queues remain the separate physical-release authority. |
| Integrity and transforms | `tidefs-checksum-tree`, `tidefs-compression`, `tidefs-encryption`, `tidefs-scrub-core`, `tidefs-verification-engine`, `tidefs-erasure-coding`, `tidefs-erasure-coded-store`, `tidefs-anti-entropy-auditor`, `tidefs-btree`, `tidefs-frame` | Checksum, compression, encryption, scrub, verification, erasure-coding, anti-entropy, B-tree, and framed-I/O code. |
| Storage intent and scheduling | `tidefs-storage-intent-*`, `tidefs-background-scheduler`, `tidefs-flow-commit-coordinator`, `tidefs-incremental-job-core`, `tidefs-relocation-planner`, `tidefs-relocation-governor`, `tidefs-online-defrag` | Policy, media-capability, cost, prefetch, satisfaction, scheduling, background work, relocation, and defrag planning code. |
| Block-volume adapter | `tidefs-block-volume-adapter-core`, `tidefs-block-volume-adapter-ublk-control-runtime`, `tidefs-env-ublk-model`, `tidefs-ublk-abi`, `tidefs-block-kmod`, `tidefs-kernel-storage-io` | Shared block adapter contracts, ublk control probing, model surface, ublk ABI, block-kernel module, and kernel storage I/O code. |
| Kernel-facing POSIX and cutover | `tidefs-kmod-posix-vfs`, `tidefs-kernel-cutover-runtime`, `tidefs-kernel-storage-io` | Linux VFS adapter and userspace-to-kernel cutover code paths. Full no-daemon kernel admission remains gated outside this file. |
| Transport, placement, and replication | `tidefs-transport`, `tidefs-chunk-shipper`, `tidefs-vfs-rpc`, `tidefs-cluster`, `tidefs-membership-*`, `tidefs-lease`, `tidefs-lease-manager`, `tidefs-lock-service`, `tidefs-placement-planner`, `tidefs-placement-runtime`, `tidefs-replication`, `tidefs-replicated-object-store`, `tidefs-quorum-write*`, `tidefs-two-node-harness`, `tidefs-node-join`, `tidefs-node-drain` | Transport/session, RPC, cluster membership, lease and clustered lock authority, placement, replication, quorum-write, harness, join, and drain code. Distributed admission remains gated outside this file. |
| Rebuild and maintenance planning | `tidefs-rebuild-planner`, `tidefs-rebuild-runtime`, `tidefs-rebalance-planner`, `tidefs-recovery-loop`, `tidefs-replica-health`, `tidefs-device-removal`, `tidefs-relocation-planner` | Planning and runtime code for rebuild, rebalance, recovery, replica health, device removal, and relocation. |
| Models, validation, schemas, and shared types | `tidefs-model-core`, `tidefs-env-fuse-model`, `tidefs-env-ublk-model`, `tidefs-trace-oracle`, `tidefs-crash-oracle`, `tidefs-validation`, `tidefs-workload`, `tidefs-performance-contract`, `tidefs-schema-codec-*`, `tidefs-binary_schema-*`, `tidefs-types-*` | Model, oracle, validation, workload, performance-contract, schema-codec, binary-schema, and shared type crates. These crates are evidence or support surfaces only when a repo policy or workflow maps them to a specific claim. |

## Runtime Mode Boundary

ADR-0007 (`docs/adr/0007-local-and-clustered-posix-block-modes.md`) separates
local and clustered runtime modes for Linux-facing access surfaces. The boundary
is architectural scoping for source owners, not current product admission.

| Surface | Local source authority | Clustered source authority |
|---|---|---|
| POSIX filesystem | In-process mount/session state, local advisory locks, local commit-group and cache coordination. | Membership, lease, lock-service, VFS-RPC, and transport code around mounted clustered ownership. |
| Block-volume export | Local export admission, flush/exactness receipt code, and ublk adapter control/runtime code. | Membership, lease/authority-domain fencing, placement, reserve, and explicit failover or multi-writer admission code. |

The clustered POSIX LOCK boundary separates local in-process FUSE/VFS lock
dispatch from clustered forwarding admitted through committed clustered-mount
authority. Local POSIX uses the `PoolDatasetOwner` filesystem projection,
`FuseVfsAdapter::new`, and
`DaemonLockDispatch`; it must not open cluster LOCK transport or derive lock
authority from membership services. Clustered POSIX lock forwarding is admitted
through `ClusteredPosixMountRuntime::open_committed_mount(...)`, which supplies
a committed `DatasetMountIdentity` and `ClusteredPosixAuthoritySnapshot`.
`ClusteredPosixLockForwarder::new(...)` owns the identity-bound
`LockServiceHandle` and `LockServiceTransport`. `DatasetMountIdentity::ZERO`,
local mount identity, command-line flags, and single-node defaults are not
clustered LOCK authority. This boundary does not claim clustered POSIX mount
readiness, distributed lock runtime validation, failover behavior, POSIX
completeness, production readiness, kernel/no-daemon status, performance, or
successor/comparator standing.

## Representative Local Data Path

The local FUSE path currently runs through these source families:

1. The FUSE daemon receives a request and the vendored `fuser` member plus
   adapter workers parse and dispatch it.
2. `tidefs-vfs-engine` calls into namespace, inode, directory, extent, metadata,
   permission, and local filesystem code.
3. File data maps through `tidefs-extent-map` and `tidefs-object-io` to local
   object-store objects.
4. Object persistence, transaction grouping, intent logging, allocation,
   checksums, and configured transforms are owned by the local storage and
   integrity crates named above.
5. Replies return through the adapter reply and worker crates to the FUSE
   daemon.

This path summary is a wiring map. Crash-safety, fsync, page-cache, POSIX
semantics, performance, and recovery wording must stay within observed source
and focused carrier tests. Publication claims remain a separate decision.

## Package-Root Disposition

This target disposition covers all 163 workspace members and all four excluded
fuzz package roots. `docs/workspace-package-classification.md` remains the
current-consumer inventory while this section decides the target dependency
shape.

These dispositions are not deletion proof. A removal change must first show
the exact current consumers, migrate or deliberately preserve useful signal,
and verify that the target contains no dirty, unpushed, unintegrated,
reviewable, rollback, recovery, evidence, or uncertain state. A table row alone
deletes no source; completed focused removals are recorded below.

### Keep: 38 Workspace Packages

Keep these as the selected carrier or a distinct durable/semantic boundary.
Their public surface and dependency lists still contract to the minimum used by
the local lifecycle.

```text
fuser
tidefs-auth
tidefs-background-scheduler
tidefs-block-allocator
tidefs-cache-core
tidefs-checksum-tree
tidefs-cleanup-engine
tidefs-commit_group
tidefs-dataset-catalog
tidefs-dataset-lifecycle
tidefs-dir-index
tidefs-durability-layout
tidefs-extent-map
tidefs-inode-attributes
tidefs-intent-log
tidefs-local-filesystem
tidefs-local-object-store
tidefs-object-io
tidefs-orphan-index
tidefs-permission
tidefs-pool-import
tidefs-pool-runtime
tidefs-pool-scan
tidefs-posix-acl
tidefs-posix-filesystem-adapter-daemon
tidefs-posix-semantics
tidefs-reclaim
tidefs-recovery-loop
tidefs-scrub-core
tidefs-segment-cleaner
tidefs-space-accounting
tidefs-spacemap-allocator
tidefs-types-pool-label-core
tidefs-types-vfs-core
tidefs-verification-engine
tidefs-vfs-engine
tidefs-xattr-storage
tidefsctl
```

### Consolidate: 51 Workspace Packages

The behavior may be useful to the selected carrier, but it is not an
independent durable authority. Absorb it into the nearest kept owner, make it a
private module, or feature-gate it out of the first carrier. Consolidation must
preserve the strongest existing carrier or invariant test.

```text
tidefs-binary_schema-checksum
tidefs-binary_schema-core
tidefs-binary_schema-framing
tidefs-btree
tidefs-cache-coherency
tidefs-claim-ledger
tidefs-cleanup-job-core
tidefs-cleanup-queue-core
tidefs-clock-timing
tidefs-compaction
tidefs-dataset-feature-flags
tidefs-dataset-properties
tidefs-dedup
tidefs-derived-catalog
tidefs-device-removal
tidefs-frame
tidefs-gc-pin-set
tidefs-geometry-convert
tidefs-incremental-job-core
tidefs-invalidation-feed
tidefs-locator-table
tidefs-lock-service
tidefs-online-defrag
tidefs-pool-allocator
tidefs-posix-filesystem-adapter-reply
tidefs-posix-filesystem-adapter-workers-io
tidefs-posix-filesystem-adapter-workers-locks
tidefs-receive-stream
tidefs-reclaim-queue-core
tidefs-relocation-governor
tidefs-relocation-planner
tidefs-reserve-ledger
tidefs-schema-codec-posix-filesystem-adapter
tidefs-storage-intent-core
tidefs-storage-intent-read-serving
tidefs-types-cache-lattice-core
tidefs-types-claim-ledger-core
tidefs-types-dataset-feature-flags-core
tidefs-types-dataset-lifecycle-core
tidefs-types-deferred-cleanup-core
tidefs-types-extent-map-core
tidefs-types-incremental-job-core
tidefs-types-orphan-index-core
tidefs-types-package-profile-catalog
tidefs-types-polymorphic-directory-index-core
tidefs-types-polymorphic-xattr-core
tidefs-types-posix-filesystem-adapter-core
tidefs-types-reclaim-queue-core
tidefs-types-space-accounting-core
tidefs-types-vfs-owned
```

### Extract From The Default Local Carrier: 73 Workspace Packages And Four Fuzz Roots

Preserve these sources for later block, kernel, clustered, transform,
replication, model, or development work, but do not compile them into the first
local mounted lifecycle by default. Extraction may use optional features,
separate workspace membership, or focused CI commands; it must not turn an
eventual product mode into a local-mount prerequisite.

```text
tidefs-anti-entropy-auditor
tidefs-block-kmod
tidefs-block-volume-adapter-core
tidefs-block-volume-adapter-daemon
tidefs-block-volume-adapter-ublk-control-runtime
tidefs-bulk-service
tidefs-chunk-shipper
tidefs-cluster
tidefs-compression
tidefs-coordination-strategy
tidefs-crash-oracle
tidefs-distributed-model-check
tidefs-encryption
tidefs-env-fuse-model
tidefs-env-ublk-model
tidefs-erasure-coded-store
tidefs-erasure-coding
tidefs-flow-commit-coordinator
tidefs-kernel-cutover-runtime
tidefs-kernel-storage-io
tidefs-kmod-bridge
tidefs-kmod-posix-vfs
tidefs-lease
tidefs-lease-manager
tidefs-membership-epoch
tidefs-membership-live
tidefs-membership-types
tidefs-model-core
tidefs-node-drain
tidefs-node-join
tidefs-offload-core
tidefs-partition-runtime
tidefs-performance-contract
tidefs-placement-planner
tidefs-placement-runtime
tidefs-posix-guarantee-verifier
tidefs-quorum-write
tidefs-quorum-write-runtime
tidefs-rebalance-planner
tidefs-rebuild-planner
tidefs-rebuild-runtime
tidefs-replica-health
tidefs-replicated-object-store
tidefs-replication
tidefs-replication-model
tidefs-schema-codec-vfs
tidefs-secret-key-policy-runtime
tidefs-send-stream
tidefs-shard-group
tidefs-snapshot-pruner
tidefs-storage-intent-cost
tidefs-storage-intent-local-media-capability
tidefs-storage-intent-media-capability-refresh
tidefs-storage-intent-policy
tidefs-storage-intent-prefetch-executor
tidefs-storage-intent-prefetch-feedback
tidefs-storage-intent-remote-media-capability
tidefs-storage-intent-satisfaction
tidefs-storage-intent-scheduler
tidefs-storage-intent-workload-signals
tidefs-storage-node
tidefs-tdma-scheduler
tidefs-trace-oracle
tidefs-transport
tidefs-two-node-harness
tidefs-types-secret-key-policy-core
tidefs-types-transport-session
tidefs-ublk-abi
tidefs-validation
tidefs-vfs-rpc
tidefs-witness-set
tidefs-workload
tidefs-xtask

fuzz (tidefs-fuzz)
crates/tidefs-binary_schema-core/fuzz (tidefs-binary_schema-core-fuzz)
crates/tidefs-local-filesystem/fuzz (tidefs-local-filesystem-fuzz)
crates/tidefs-local-object-store/fuzz (tidefs-local-object-store-fuzz)
```

The fuzz roots remain preserved and independently runnable. Extraction means
they stay outside the default carrier build, as they already do; it is not a
request to remove their corpora or findings.

The non-carrier `tidefs-filesystem-demo` and `tidefs-store-demo` packages were
deleted after their write/read/replay/snapshot/send-receive and object-store
signal was already owned by focused Pool/local-filesystem tests and the
selected `tidefsctl`/`run_mount` carrier. Their broad-validation, packaging,
and source-marker consumers were removed with them instead of preserving a
second demonstration path.

The daemon binary's duplicate local `mount-vfs` and `smoke-mount` paths were
deleted after their mounted signal moved to `tidefsctl pool create` plus
`tidefsctl pool import` or focused direct tests. The retained `score-posix` and
`xfstests-harness` commands are development-only test orchestration; their
mounted work uses the selected carrier and they do not define another runtime
architecture.

The unattached `tidefs-namespace` package was deleted after #2397 removed its
last mounted consumer. Its remaining `tidefs-validation` smoke exercised only
the package's in-memory model, while local-filesystem and VFS/FUSE carrier tests
already own mounted lookup, mutation, rename, readdir, link, unlink, replay,
reopen, and inode-identity signal.

## Contraction And Delivery Order

1. Land this source/target verdict and resolve the local-carrier documentation
   conflict. Do not change runtime behavior in the decision commit.
2. Remove manifest edges with no source consumer, then feature-gate or extract
   block, cluster, kernel, validation, workload, claims, schema, and performance
   families from normal local carrier dependencies. Recompute Cargo metadata
   after each coherent contraction.
3. Reduce pool import to label/topology/lock/activation/export ownership and
   route all mounted root selection and replay through the Pool-backed
   local-filesystem authority.
4. Make dataset inode authority the only durable namespace identity and remove
   namespace/inode-table/FUSE fallbacks that can decide durable truth.
5. Keep `run_mount` as the single library carrier under `tidefsctl pool import`;
   keep validation consumers on `tidefsctl` or focused direct tests, with no
   duplicate daemon mount wrapper or smoke path.
6. Exercise create, mount, real I/O, `fsync`/`fdatasync`, rename, clean stop,
   crash, reopen, status, unmount/export, and reimport through the one carrier.
   Fix failures in the owner selected above rather than reintroducing another
   path.

The first three exact unused manifest edges already identified are
`tidefs-block-allocator` from the POSIX daemon, `tidefs-replication-model` from
`tidefsctl`, and `tidefs-dir-index` from `tidefs-local-filesystem`: their crate
identifiers have no non-test source reference in the declaring package. Each
removal still gets its own focused manifest/build check before landing.

## Maintenance Rule

Update this file when app or crate ownership changes in the workspace. Keep it
current: route implementation gaps to the product backlog and update the target
disposition when a real consumer changes. Use claims and generated claim output
only for publication decisions, not as an ordinary work queue or architecture
owner.
