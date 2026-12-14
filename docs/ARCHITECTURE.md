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
