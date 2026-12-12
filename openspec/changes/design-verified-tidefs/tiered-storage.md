# Tiered placement and configurable backing stores

**Proposed requirement, not current support.** TideFS should be able to move committed data between configured backing stores without changing its identity, its contents, or what success means to a filesystem or volume client. The pool decides **where data belongs**; a backing driver reports **what one target can do**. S3-compatible storage is a candidate for the slowest durable tier. Neither “last tier” nor “archive” should be a property of the driver. A pool without that tier must still work entirely locally.

## What exists already

- The earlier implementation has real pieces of tiering. Its [tier policy](../../../crates/tidefs-membership-epoch/src/lib.rs) distinguishes NVMe, SSD and HDD, and excludes special devices from automatic movement. The [relocation planner](../../../crates/tidefs-relocation-planner/src/lib.rs) exercises promotion, demotion, changing the pointer and retiring the source. The [storage-intent policy](../../../docs/STORAGE_INTENT_POLICY_AUTHORITY.md) already distinguishes durable archive placement from online serving. The [remote-media capability code](../../../crates/tidefs-storage-intent-remote-media-capability/src/lib.rs) distinguishes a visible PUT/GET from a finalized write or a restorable archive. It consumes observations; it does not contact a service. None of these is an S3 read or write through a mount or block device.
- In the verified design, a [canonical frame reference](../../../crates/tidefs-canonical-frame/src/lib.rs) identifies **what** to read. A [local placement](../../../crates/tidefs-local-member/src/lib.rs) adds member, offset and allocation generation. The [local receipt](../../../crates/tidefs-local-member/src/receipt.rs) depends on a file write, sync and readback. [Pool recovery](../../../crates/tidefs-local-member/src/pool.rs) checks data reachable from retained roots. This is the useful split to extend. Passing an S3 URL to member import, or implementing the older [two-method object store](../../../crates/tidefs-object-io/src/lib.rs), would not satisfy it. The verified local path has no S3 mover; [requirements R01–R23](requirements.md) do not explicitly require tiering.

## Why not require every backend to behave like a disk?

The [nbdkit S3 driver](https://libguestfs.org/nbdkit-S3-plugin.1.html) shows that a writable block projection is possible. It maps fixed-size pieces of a virtual disk to separate objects; writes smaller than an object incur a read-modify-write. At the other extreme, [JuiceFS](https://juicefs.com/docs/community/architecture/) puts data blocks in object storage and keeps a separate metadata engine. TideFS already has an owner for that metadata: the committed pool root. A backend need not emulate sectors, or own the namespace, to store the bytes that root names.

Amazon S3 documents [atomic replacement of one key, not transactions across keys](https://docs.aws.amazon.com/AmazonS3/latest/userguide/Welcome.html), and [conditional writes](https://docs.aws.amazon.com/AmazonS3/latest/userguide/conditional-requests.html). [Multipart completion](https://docs.aws.amazon.com/AmazonS3/latest/API/API_CompleteMultipartUpload.html) can return an error in the body after an HTTP 200 header. A compatible endpoint is not a uniform contract: for example, [R2 lists different full-object and composite checksum support](https://developers.cloudflare.com/r2/api/s3/api/). Even at one provider, an online storage class and a [class requiring restore before GET](https://docs.aws.amazon.com/AmazonS3/latest/userguide/restoring-objects.html) cannot serve the same read deadline.

## Proposed split

1. **Backing driver:** store immutable bytes under a stable target identity; finalize a write; read by exact identity and optionally range; report missing, corrupt, unavailable, restore-pending or outcome-unknown distinctly. A placement records the store, immutable key or version, offset/length and expected TideFS frame identity/digest. Several frames may share one immutable pack to avoid a request per 4 KiB frame. Verify each returned frame against its trusted reference, not the HTTP ETag. Backend completion is evidence for *this placement*, not a published pool root, local-media flush, or quorum vote.
2. **Endpoint profile:** configure endpoint, bucket/prefix, region, addressing style, TLS trust and a credential reference. Select pack size, multipart threshold/part size, request concurrency, retry budget and storage class per deployment. Bind required capabilities to the actual endpoint, namespace and class: immutable create or equivalent collision protection, exact read visibility, retention, restore, and the failure domain in which completion means durable. Test observable semantics; document provider durability assumptions separately. A setting cannot turn weak behavior into a guarantee. Refuse a role when the endpoint, credentials or lifecycle rules cannot preserve it. Do not silently downgrade an existing placement after a configuration change.
3. **Pool placement policy:** select eligible data, target order, minimum online and independent copies, recall deadline and space/bandwidth budgets. Start with roots, locator metadata and foreground commits on the existing durable path. A useful first role is a second copy of cold immutable data; an authoritative last copy is a separate choice. The same driver could later serve ordinary online placement if its measured latency and durability qualify. A delayed-restore target is not an online replica. This is a backing option, not an S3 frontend or a bucket-only pool format.
4. **Optional block view:** if an internal consumer needs `read_at`/`write_at`, give it bounded capacity and logical block size over a versioned extent map. Preserve untouched bytes on partial overwrite, serialize conflicting updates, and publish the new mapping only after its data. A flush covers a specified cut of prior writes and the recoverable map; FUA must meet the advertised durable boundary or not be offered. Discard removes a logical mapping, not necessarily an object. Do not implement mutable keys per sector and call PUT a barrier. Files and volumes can use the same backing driver without either using this view.

For example, a rack-local S3 gateway with tested range reads could serve an online copy; an endpoint with delayed restore could hold a second copy of the same frames, but not serve an interactive volume by itself. Configure the role on each pool, not in the S3 driver. If the gateway runs on the pool’s own disks, do not count it as protection against losing those disks.

## Move one extent without losing it

Pin the source and its generation → upload an immutable candidate → resolve completion and verify its identity → publish the new placement through the normal owner, **only if the source generation still matches** → retire the old placement only when no retained root, snapshot, clone or reader needs it and copy policy still holds. A crash before publication leaves the source authoritative. An unreferenced upload is a candidate for later cleanup, not evidence of a move; cleanup must exclude in-flight uploads and pinned readers. A lost completion reply calls for checking the exact candidate before retry, not deleting the source. A concurrent overwrite wins over a stale mover. Recall uses the same checks in reverse; a missing remote object is never a sparse zero. Reclaim a pack only when no retained reference or reader still needs a frame **at that location**. Bucket listing is not the pool catalog.

## Reclaiming space in immutable packs

Configure the **target pack size per backing store**, not the logical block size a client sees or the 4 KiB [canonical frame format](../../../crates/tidefs-canonical-frame/src/lib.rs). A sealed pack records its actual layout and has an identity that is never reused. Smaller final packs are valid. A size change affects new writes and later repacks; reading old data must not depend on today's setting. Larger packs can amortize writes, but cost more to clean when nearly full; sparse reads can also fetch excess bytes if the endpoint cannot serve ranges. Choose sizes from measurements, not a format constant.

**Where TideFS stands.** The [pool recovery design](pool-recovery.md#allocation-quotas-and-garbage-collection) specifies marking all retained roots and pins and publishing a new free map. The earlier tree has [partial-segment compaction code](../../../crates/tidefs-compaction/src/lib.rs) and separates it from [freeing fully dead segments](../../../docs/COMPACTION_AUTHORITY.md). Neither is physical reclaim in the verified path: the [single-member allocator](../../../crates/tidefs-local-member/src/pool.rs) only allocates from a free suffix. Recovery rejects a retreating frontier or a newly referenced slot below the previous frontier. Removing a file or volume mapping is not proof that its old allocation can be reused. A reusable local allocator needs a recoverable free map and allocation generations that distinguish a recycled address from its former contents.

**Pack cleaning is a pool requirement, not an S3 feature.** Leave fully live packs alone; retire fully dead packs without copying. For partially live packs, copy only the frames still needed, coalescing survivors from multiple packs when economical. For example, four 16 MiB packs with 4 MiB of surviving frames each can become one roughly 16 MiB pack. That saves roughly 48 MiB *after* all four sources can be retired; during the rewrite we need room for both generations. Reserve space for the output and its metadata before admitting foreground writes that would use that headroom. Bound cleaning by bytes copied per byte recovered; if pins or quota prevent progress, report why rather than promising free space.

The design choice that determines whether this works with long-lived snapshots is **what a snapshot pins**. Prefer immutable frame identities in dataset roots and a recoverable pool-owned map from those identities to verified locations. Repacking then changes placement, not snapshot contents. Publish the replacement map only after the new packs are durable and verified, under the current writer epoch. No new reader may acquire the retired map; readers already using it, fallback roots and replica recovery checkpoints must drain or gain a verified alternate before deleting the old packs. If a retained root directly embeds a physical address, keep that placement until the root expires or a format change provides this indirection. A new copy alone does not invalidate the old reference.

Keep *logically freed*, *pinned*, *eligible for cleaning*, and *physically released* bytes separate. A local extent counts as allocatable when its free-map update survives reopen. For a remote pack, retire the exact object/version, reconcile an uncertain delete and report retention separately: on [versioned S3](https://docs.aws.amazon.com/AmazonS3/latest/userguide/DeletingObjectVersions.html), a delete marker can hide a still-billable version.

**Acceptance test:** use a capacity-limited store, take a snapshot, then overwrite and discard ranges until several packs are partially live. Compact at a different target size. Crash before and after placement publication and during retirement; reopen without caches and verify both the new data and the snapshot's old bytes. Drain old readers, drop the snapshot, advance past fallback roots and run cleanup. Demonstrate that another allocation fits *only because* the old space was released (or that the old remote versions are actually gone). Repeat churn with a bounded live set: consumption must settle within the configured reserve and cleaning budget, not grow with cumulative writes. Run the core test locally before making network behavior part of the proof.

## Implications for the target variants

The [product contract](../../../README.md#product-contract) names four target modes, none support-admitted. The [verified design](design.md) also distinguishes how host and guest reach each mode. The driver belongs below those interfaces.

| Target mode | What tiering must preserve |
|---|---|
| Local mounted filesystem | Local `fsync`, directory sync and recovery keep their existing meaning. With only an extra S3 copy, disconnecting the endpoint must not prevent import or reading local data. Evicting the last local copy makes cold reads **and current full-graph import verification** depend on the endpoint. Refuse that policy for an offline-capable pool; do not silently skip verification. |
| Local block volume | Random overwrites, flush/FUA and snapshot reads must recover the right sector contents. A stalled upload does not satisfy a barrier that promised remote durability. Bound recall waits; do not return zeros for an unavailable mapped range or delete snapshot data on discard. |
| Clustered mounted filesystem | Commit placement changes under the current owner epoch. A stale mover may leave an orphan, but must not publish or delete a successor's data. Cache coherence, namespace ordering and membership stay with TideFS. Two nodes reading one bucket do not have two independent copies. |
| Clustered block volume | A successor must recover the last acknowledged flush cut and its data before resuming the export. Fence the old writer and its pending moves. A bucket acknowledgment cannot replace the [cluster's durable data and quorum rules](cluster-protocol.md). |

Host FUSE and ublk, and guest virtiofs and vhost-user-blk, can share a userspace driver; guest requests must retain their own completion and reset semantics. Native VFS and native block cannot claim a daemon-independent path if a userspace S3 client is needed to read the only copy: keep an online native placement, implement and validate a native path, or refuse that combination. In the [FPGA design](fpga-participant.md), the card and software check the same frame bytes. Neither a hash match nor an S3 response proves that a local storage write was made durable.

## Cache residency for local and clustered Pools

**Target, not implemented.** One Pool read path should be able to use RAM,
local cache media, and nearby cache peers without choosing a different
filesystem, block export, or durability contract. A local Pool uses the same
read path with no network dependency. Do not copy every tier onto every node.

### Change what a read binds before choosing a source

- The ordinary filesystem's `MountedContentReadAuthority` selects the
  current Pool placement receipt. `get_with_current_receipt` checks the
  selected receipt and checks again after I/O. The ordinary named volume's
  `PoolVolume::read_blocks` walks up to eight immutable radix-map nodes and
  authenticates a whole referenced allocation even for a 4 KiB read. Older
  allocations can be 1 MiB; new unbound volume writes pack changed blocks into
  allocations of at most 64 KiB. The canonical member's
  `read_bound_range` re-reads the catalog and checks map pages for a view it
  already holds decoded. Adding a payload cache to each caller leaves this
  work in place on hits.
- Bind a read to an authenticated dataset view and pin it for the operation.
  Resolve the range to immutable references in that view. Then schedule
  reads or join in-flight reads by exact immutable reference. For ordinary
  Pool content the authenticated reference must bind the expected identity,
  digest and receipt as applicable; for canonical content use `FrameRef`
  scoped to the Pool and encryption domain. A cached absence is valid only
  beneath a verified parent in the pinned view. Never key by bare inode, LBA,
  offset, or digest. Do not substitute a newer view for an explicit snapshot.
- Bind the next view at the owner publication boundary, not by TTL. On
  canonical delegation, reuse the exact map and frame checks in
  `tidefs-delegation-rpc`, including publish-time grant and in-flight recall
  checks; its per-volume FIFO is not the final residency policy. Scope remote
  requests independently of the untrusted cache hint. A delayed or corrupt
  reply cannot authorize publication. A relocation changes the source map;
  it does not invalidate already verified identical bytes or release an
  in-flight source pin early. Scrub, repair verification and cold recovery
  must read and verify the authoritative placement, bypassing cache copies.

### Different workloads need different admission and eviction

| Resource | First policies to compare and what they should protect |
|---|---|
| Decoded metadata RAM | Byte-weighted ARC against a sharded CLOCK-family baseline. Keep tree roots and expensive nodes available under data pressure without pinning every snapshot's map. |
| Demand-data RAM | Sharded segmented CLOCK/SLRU with a small probation region; compare with frequency-gated admission (TinyLFU), weighting variable-size objects by bytes and observed miss cost. Coalesce concurrent misses before allocating duplicate decode or transport buffers. |
| Prefetch and one-pass reads | Separate, revocable credits and a small streaming window. Promote on demand, not on completion. Tune sequential ranges to actual source latency; coalesce verified adjacent frame reads in packs rather than making one signed GET per 4 KiB. |
| Cache NVMe | Bounded immutable segments, per-frame verification, discardable restart index, and admission based on reuse, origin cost, and bytes written. Measure physical occupancy and write amplification. The current RAM-backed `L2ArcDevice` is not this device path. |
| Peer RAM/NVMe | Prefer a small stable cohort per Pool and domain (rendezvous placement is a candidate). Use hints and measured route cost to choose local hit, peer, authoritative replica/EC read, or pack range. Skip a remote cache when its queue or tail exceeds the authoritative route; bound hedges, duplicates, and fill fan-out. Give hot data extra copies only within budget. The cache placement policy doesn't change the durable replica or EC set. |

An NVMe device can hold a cache, authoritative hot allocations, or an intent
log in explicitly separated space. Cache loss must not lose durability or
require a peer. Dirty or pinned bytes, staged transport and cleaner output
need their own accounting. A cache miss or denied admission cannot fail an
otherwise readable request. Pinned bytes continue to count until completion;
writeback pressure uses the existing Pool admission and checkpoint rules.

### Per-dataset limits are part of admission

Ordinary mounted FUSE shares a RAM governor across the primary and attached
filesystems of a live Pool owner. It reserves 32 MiB per owner and 16 MiB per
dataset for retained whole-file copies, and separately 8 MiB per owner and
4 MiB per dataset for resident inode ARC weights. Those reservations do not
bound block payloads, the kernel page cache, or other Pool owners, and do
not implement node-wide or cluster-wide admission.

Extend the local governor's dataset partitions, not a memory ceiling per
FUSE daemon. For each tier enforce both a node-wide capacity and a dataset's
node limit, with minimums/weights for reclaiming borrowed slack and separate
limits for speculative I/O. Keep RAM metadata/data and in-flight usage
visible, and distinguish SSD live entries from physically unreclaimed bytes.
Charge a resident copy once to physical capacity. Charge each dataset that
wants to retain it against its own allowance; an already resident copy may
serve authorized demand within bounded transient credits without acquiring a
retention right. Count each actual replica at its node and tier.

For a hard cluster limit, the existing ordered Pool authority assigns
disjoint byte budgets by `(dataset, tier, node incarnation)`. The sum of
outstanding budgets may not exceed the limit. Nodes spend those budgets
locally, not with one quorum RPC per cache admission. A new term alone does
not return bytes: reassign only after explicit release with eviction/drain
or a fencing and accounting rule that proves they no longer count. In
particular, expiry alone cannot erase occupied flash on a disconnected
node. If in doubt, keep the old budget reserved and bypass admission; do
not take clean cache bookkeeping into the foreground commit quorum. Show
assigned, used, pinned and unreconciled bytes separately in Pool status.

The first carrier comparison is ordinary named ublk repeated small reads:
separate map reloads, payload amplification and shared owner-lock wait before
adding residency. Compare with an OpenZFS zvol under identical cache state
and memory pressure. Then qualify the same authenticated read seam through
ordinary FUSE and canonical cluster attachments. Beyond the single-node
comparison, require a hot set that survives another dataset's cold scan,
clone bursts that share fills, and a peer partition or cache-device loss
during repack and read traffic. Compare clustered filesystem and block paths
against corresponding Ceph workloads at matched durability, hardware and
memory, including background recovery. Watch foreground tail latency, backend
bytes, SSD writes and budget violations, not just cache hit rate.

## First decision and test

Start with **one non-evicting copy and verified readback**, not a cloud disk. Write and sync through a real local carrier, copy packed frames to a named endpoint, read them back by committed identity, then unplug the endpoint and reopen the pool locally. Repeat with a lost finalization reply, a truncated or corrupt range response, and an overwrite during the move. None may produce a verified placement for the wrong bytes. Report resident bytes, verified remote bytes, pending/failed moves and last error separately in `tidefsctl`; do not add a bucket's nominal capacity to guaranteed free space. Compare request counts, transfer and retrieval costs, and cold-read latency for isolated 4 KiB reads and sequential reads at different pack sizes. Repeat the same tests on a second S3-like implementation before claiming portability; a missing capability must select a safe fallback or refuse the role.

Before permitting eviction, decide whether any profile may require remote reads at import, how long reads may wait for restore, and what copy must survive endpoint or credential loss. Specify the versioned placement encoding and how an old reader refuses it. Then test a real cold miss, reopen with empty caches, crash on both sides of placement publication, snapshot pinning during garbage collection and, for cluster admission, stale-owner takeover. Until those pass, remote bytes are an additional copy, not a basis for a stronger client acknowledgment.

### Local auxiliary copy on a canonical ublk writer

`block attach --canonical-member … --pack-copy-dir DIR --pack-bytes N` starts
one copy job on the attached writer. `--pack-follow` refreshes the map after
changes and retires superseded objects during the attachment. After a clean
ublk drain, it joins the worker and retires the remaining unpinned objects
from this session. A one-shot copy leaves its files in the directory. `N` includes the
4 KiB header and is a multiple of 4 KiB from 8 KiB through 16 MiB. Use an
existing private directory on admitted local storage. Without these options the
writer needs no pack directory or worker. A clean detach reports verified reads,
local fallbacks, retirements and the job error, if any.

The job takes data rows from the writer's confirmed catalog. It seals one pack
outside the writer lock and presents a receipt; only the same writer incarnation,
volume and root can install it. `PackLayout.v` emits that guard. The regular read
path still checks both tip copies, the catalog and manifest. Each pack row must
match the selected frame reference and pass frame verification, or the reader
uses the member. A missing mapped frame is not a hole. Neither sealing nor
unlinking changes the member root, grants a free member slot or satisfies a flush.

On Linux, the destination must support anonymous temporary files and a
working `/proc/self/fd`. The job writes and syncs the complete pack before
linking its final name without replacement. A failure before the link
leaves no named partial pack. A cut after the link can leave a complete pack
without an installed receipt; the next session still does not adopt it.

Only the last in-process pin on an object created by this directory session can
queue its inode for retirement. `PackRetire.v` emits the inode, link count, size
and header checks. Space is reported retired only after unlink and directory
sync. This assumes exclusive directory custody, cooperating flock users, stable
open-file identity and ordinary local filesystem sync semantics. After process
loss, leftover files are not adopted or deleted. These auxiliary objects are
write-once by TideFS, not kernel-enforced seals. This path does not implement
cold eviction, durable pack roots, member-space reuse, or cluster authority.

### Optional S3 mirror on that writer

Add `--s3-mirror https://HOST/BUCKET/PREFIX --s3-region REGION --s3-netrc /absolute/private/netrc`
when attaching with `--pack-copy-dir` and `--pack-bytes`. The bucket must already
exist. The worker uses `/usr/bin/curl` with Signature Version 4; the credential
file must belong to the attaching user, grant no permissions to group or others,
and remain under operator custody. Supply the access key and secret as the netrc
login and password for `HOST`. Supply neither secret on the command line. Only
`127.0.0.1` may use plain HTTP. Local-only attaches do not run curl.

The worker sends a create-only PUT and checks the **entire** object with a new
GET, outside the volume lock. A lost PUT reply, a matching length, an ETag, or
a successful HTTP status alone does not count. `--pack-follow` retries failed
copies of the current installed map, at most one object per dispatch with backoff.
A changed root discards the old retry queue; an already issued PUT can leave a
remote object but cannot publish a placement. Retry state is not persisted.
`MirrorCheck.v` and `MirrorRetry.v` emit the readback and retry guards used here.

Detach reports cumulative verified transfer bytes, failures and retries, not
current remote occupancy. With mirroring alone, foreground reads, writes and
flushes do not contact the endpoint. The mirror cannot restore a pool, satisfy
a flush, delete an object or release a member slot. Remote storage can
grow with churn; this is **not** a bounded-space remote tier.

To try S3 when neither a local pack nor the member can supply a verified
frame, add `--s3-read-fallback`. This is opt-in
and applies only to the live canonical block writer. Each request can try one
4 KiB signed range GET, with a two-second curl timeout and at most one foreground
GET outstanding per owner. The request releases the owner lock for the GET.
The current ublk export still has one serialized queue; a slow GET can delay
other requests at that queue. Writes and flushes never take credit for a GET.

The completed read rechecks both tip copies, the catalog and the manifest,
then assembles **the entire request** against that cut. The frame must match
the installed pack map, the current root and the expected canonical frame;
only then can its payload enter the ordinary range reader. Other misses use
the member. A stale or bad response cannot supply zeros, mix old and new rows,
or bypass a failed binding check. Detach counts used remote frames and unused
or failed probes separately. `RemoteRead.v` emits the response and completion
guards; it assumes the canonical frame verifier and the writer’s root checks.

All canonical members use the same identity-label encoding. Both checksummed
copies record whether member slots may be reused and the number of external
pack slots: zero for member-only storage, one for a single pack, or 2–16 for a
bank. Append-only members cannot have external slots. These are configuration
choices, not on-disk version numbers. Unknown settings or disagreeing labels
refuse import.

### Live member-slot reuse (userspace, reclaimable members)

`pool create --canonical-member … --member-bytes … --file-devices --reclaimable`
creates a **new** reclaimable member. Omitting `--reclaimable` still creates the
append-only format. There is no in-place conversion. Both identity sectors must
agree. Neither format identification nor a free-space report grants a slot.

The exclusive pool owner can mark slots with `reclaim_live_frames(limit)` while
its volume and file handles remain open. It walks every retained root, verifies
the held tip and rotation preconditions, and excludes detached file descriptions.
`SlotReuse.v` emits the exclusion rule. A grant is volatile, bounded by `limit`,
and never derived from pack or S3 receipts. Losing the owner loses its grants.
The ordinary Join writes and verifies each reused slot before root publication;
its allocation generation matches the new frame revision. Spending a prefix slot
does not rewind the append frontier. Unknown I/O or Join completion fences the
writer. This step reuses fixed-size member slots; it does not shrink the member
file or extend its address space.

For a local software ublk write on a reclaimable member, a reservation that
cannot fit first checks up to 256 prefix addresses in memory under the same
exclusive owner. It uses the transaction's freshly verified retained set and
open-file pins. It installs a grant only if it finds enough slots for the full
reservation. Nothing has been staged at that point. A paused job does not run
this pass. The pass does not read media or wait for the background job.

If the pass cannot supply the entire reservation, the write still returns
`ENOSPC` and wakes the existing background job. That job also handles other
preflight space refusals. It checks at most 16 candidate addresses per dispatch,
aiming for up to 64 free slots. Only a new client request can commit after a
refusal. Neither budget bounds the verified walk or host I/O latency. Repeated
requests at the same cut do not queue more work. Append-only and read-only
exports do not start the job.

Before installing a complete scan, the writer checks the exact incarnation,
root, append frontier, open-file serial, and that no slot has been spent at the
same root. A changed cut discards provisional slots. `SlotResume.v` checks the
resume conditions; `SlotReuse.v` checks which addresses may be selected.
The worker cannot persist a frame, replay a request, or publish a root.
To inspect or control this job on Linux, attach the writer with `--job-socket`
and a fresh socket name in a private directory you own. Run `tidefsctl block
reclaim status --socket PATH`. Changes (`pause`, `resume`, `cancel`) require
`--instance ID` from that attachment’s status. Disconnecting and reconnecting
the same member at the same socket path invalidates the old instance ID. The
endpoint accepts only a peer with the server’s effective UID. Use `--json`
for machine-readable output; the ordinary report is text.

Pause stops new foreground scans and background dispatches. Cancel discards a provisional scan and leaves
the job paused; it does not revoke slots the writer has already verified. A
failed foreground request stays failed. After resume, retry it explicitly.
A busy writer refuses a control request rather than delaying I/O. Status on
a append-only writer reports `disabled`; its append-only behavior is unchanged.
These controls do not manage auxiliary pack copies or cluster jobs. Native-kernel
reuse and cluster handoff remain separate integration steps.

The Linux `canonical_block` test
`reuse_crash::torn_publication_after_live_slot_reuse_recovers_only_the_flushed_write`
checks recovery separately from live cleaning. It first flushes a reused-slot
write on a full member. On the next write, a file-size limit lets the new frames
reach disk but cuts the backup root descriptor after 88 bytes. The exporter
dies with `SIGXFSZ`. A fresh reader must recover the exact previously flushed
root and data from the resulting image, without repairing it. The next writer
must get `ENOSPC` before cleaning again. This tests abrupt process death and a
torn descriptor, not loss of VM power or storage-controller caches.

A writable canonical FUSE mount on a reclaimable member uses the same slot
scanner as a block export. A failed physical reservation returns `ENOSPC` and
schedules bounded work; the mount does not replay the failed edit. The scanner
uses the transaction's verified roots and the mount's open-file pins, including
an inode whose last name was removed. It neither owns a second writer nor reads
the FUSE handle table. Read-only and append-only mounts start no cleaner.
`statfs` counts the append suffix and already granted, unspent slots, not the
slots a pending scan might find. `MountSpace.v` checks this accounting and emits
the report; `SlotReuse.v` and `SlotResume.v` supply the exclusion and install
checks for both carriers. The block job-control socket does not control mounts.

### Volume snapshots during live member reuse

On an exclusively available canonical member, `tidefsctl snapshot create
POOL/VOLUME@SNAPSHOT --canonical-member MEMBER --devices PATH` captures the
volume's capacity and immutable map. All four IDs are 32 hexadecimal digits.
`pool status` reports the snapshot ID and captured generation. `snapshot
rollback` with the same arguments publishes the captured map as a new root;
it does not rewind the generation. Both commands accept `--minimum-generation`
and `--expected-root-digest` and refuse a member held by another writer.

Both commands need two append frames (8,192 bytes) after takeover. They cannot
use reclaimed slots from a previous writer. To inspect the available append
space without modifying the member, run `tidefsctl pool status POOL
--canonical-member MEMBER --devices PATH --check-append-space --json` and read
`append_recovery.post_takeover_append_bytes`. `null` means there is not enough
space to finish takeover itself.

A subsequent block export can clean without detaching. The retained-root walk
includes snapshot maps and all their payloads, including pages that have long
since disappeared from the live volume. Only an identical verified placement
can be shared. Capture uses a bounded lifecycle leaf, distinct from catalog
retirement records. Nonempty intent leaves are not interpreted as snapshots.

### Capture a volume while it is serving I/O

Start the writable canonical block export with `--job-socket SOCKET` in a
private directory. Read its instance and generation with `tidefsctl block
reclaim status --socket SOCKET --json`. Then run:

```sh
tidefsctl block snapshot SNAPSHOT_ID --socket SOCKET --instance INSTANCE \
  --expected-generation GENERATION --json
```

This captures exactly the acknowledged generation. The serving writer
publishes the snapshot in the next generation; no attachment is reopened.
A competing write or a replaced attachment makes the request stale. A space
refusal on a reclaimable member requests a bounded scan but does **not** queue the snapshot.
Inspect status and retry explicitly. A timeout is not a refusal: check whether
the snapshot was published before retrying. Capture does not freeze a guest
or flush data still buffered in an application.

### Filesystem snapshots during live member reuse

`snapshot create` also accepts `POOL/FILESYSTEM@SNAPSHOT`. It captures the
names, inode table, hard-link relationships and file data from the same root.
The source dataset scopes the snapshot ID: a filesystem and a volume may each
have a snapshot with the same ID. Capture still requires exclusive access;
a later writable mount can reclaim slots without unmounting.

To inspect the captured directory, use `pool mount POOL MOUNTPOINT --read-only
--filesystem FILESYSTEM --filesystem-snapshot SNAPSHOT --canonical-member MEMBER
--devices PATH`. The mount holds a shared lock, rechecks the lifecycle leaf on
reads, and reports inode counts from the captured table, not today's live one.
A damaged lifecycle leaf causes an I/O error, even on an already-open file.
To list both filesystem and volume captures without mounting the member, run
`tidefsctl snapshot list POOL --canonical-member MEMBER --devices PATH`.
Add `--json` for the two snapshot arrays and the inspected pool generation and
root digest. The arrays match `pool status`: each capture identifies its source
and captured generation. Use `--minimum-generation` or `--expected-root-digest`
to reject an unexpected pool root.
Snapshot deletion, filesystem rollback and capture through a serving writer
are not part of this path.

### Read a volume that depends on a sealed local pack

On Linux, `block guest-read-only` accepts `--authoritative-pack-dir DIR` for a
single-pack member. Supply an operator-owned directory on a supported local
filesystem containing `tidefs-authority-1.tpack`, a permanent two-page pack
protected by fs-verity. The backend holds shared locks on the member and the
directory and keeps the verified pack inode open until the VMM disconnects.
A single-pack volume row selects the frame by its canonical identity,
length and digest. An absent, unsealed, foreign or damaged pack refuses the
export; it is not a hole and the reader does not try the old member address.
Members without external slots do not accept this option. This read path does not provision,
relocate, repair, retire or grant space. Do not substitute an auxiliary pack
copy or an S3 mirror for the authoritative file.

`block guest-writable` can take over an existing single-pack volume with the same
`--authoritative-pack-dir` and a required `--expected-root-digest`. The writer
locks the member and pack directory exclusively, opens the pack inode read-only,
and syncs that inode and its directory. It verifies both retained roots, the
expected tip, and the volume geometry before reserving the socket or repairing
any descriptor. Foreground writes publish through the member writer. Its node
cleaner can reuse dead **member** slots; it cannot overwrite or retire the
sealed pack. No file is created in the pack directory. Generic offline import,
repair, and writable exports without explicit pack custody remain unavailable
for a single-pack member. A cooperating local filesystem and operator custody of directory
names remain prerequisites; this is not cluster fencing.

### Publish the first authoritative volume pack from a live ublk writer

On Linux, use `pool create --external-volume` with the usual canonical member,
file-device and size arguments. This creates a new single-pack member; it does not
convert an existing pool. Use `volume create` with `--authoritative-pack-dir`
and the pool creation receipt's `--expected-root-digest`. The pack directory
must already exist on a local fs-verity-capable filesystem and be under the
operator's exclusive custody. It can start empty. Attach the volume with
`block attach`, the same directory, the new volume creation receipt's root
digest, and a private `--job-socket`. The auxiliary copy and S3 mirror options
cannot be combined with authoritative placement on this attachment.

Read `block reclaim status --socket SOCKET --json` for the live instance and
generation. Then run `block reclaim compact-one --socket SOCKET --instance ID`.
The reply acknowledges queuing, **not publication**. Check status for `complete`
and the successor generation on an otherwise idle volume. A changed root,
insufficient metadata space, no member-backed data, or a full single-frame
destination can leave the request `blocked`; inspect the live state before
retrying. Pause, resume and cancel use the same instance check as slot scans.
No request transfers to a new writer. The job holds the writer lock through
one placement transaction; fs-verity and host sync latency can delay I/O.

This profile selects one volume frame at the highest live member address. It
writes the 8 KiB pack into an anonymous inode (`O_TMPFILE`), syncs both
pages, and links it at `.tidefs-authority-stage` without overwriting an
existing file. The writer verifies the contents, enables fs-verity, and syncs
the inode and directory before renaming that same inode to the final name
without replacement. Only after syncing the final name and reading the sealed
frame back does the member writer publish the new mapping. There is no
fallback to named partial writes on a filesystem without these operations.

A stage by itself is not a placement. A later request for the same frame can
finish a complete matching stage, but cannot truncate or replace a partial,
foreign, or mismatched stage. Resuming a stage does not grant permission to
recycle its inode. A published
mapping does not free the source. Later bounded scans must exclude both retained
roots, snapshot edges, and open pins before granting that member slot. Losing a
required pack is an error even if the old member frame still exists.

To reuse one pack name on the same live attachment, start with an empty
private pack directory and use `block reclaim recycle-one --socket SOCKET
--instance ID` instead of `compact-one`. Use this **only** for a directory
dedicated to that member: detached member copies and external backups are not
part of its retained graph and must have their own pack copy. Do not edit the
directory or create links while the writer owns it.

The first successful `recycle-one` creates a pack. Later requests may replace
only a pack that `recycle-one` created on this same uninterrupted attachment.
The writer first verifies both retained roots and all their snapshot maps. If
any row still reads from the pack, the job reports `blocked` and leaves the
name and generation alone. Otherwise it checks that the name still identifies
the held single-link inode, unlinks it, and syncs the directory before reusing
the name. A reader holding the old inode can still read it; the filesystem
can return its blocks after the last descriptor closes. The replacement is
sealed and published through the ordinary volume transaction.

`compact-one` never unlinks; packs it creates are permanent. Restarting a
writer does not restore permission to delete a pack, even if the new writer
can prove that neither retained root needs it. Queuing another request does
not override either restriction. There is still only one frame per pack and
one pack name per directory; this is not multi-frame coalescing, remote
placement authority, or a physical-media power-loss guarantee.

### Keep one volume pack pinned while replacing another

For a new pool, use `pool create --external-pack-slots N` **instead of**
`--external-volume`. Choose 2 through 16 slots. Both pack-bank member labels
record the count; it cannot be changed by adding or renaming files. A single-pack member
keeps its fixed pack name and single-slot behavior. Use the same private
`--authoritative-pack-dir`, pinned volume creation and writable ublk attachment
described above. Do not share that directory with another member or member copy.

By default, each slot holds one 4 KiB frame in an 8 KiB sealed file named
`tidefs-bank-0.tpack`, `tidefs-bank-1.tpack`, and so on. The writer uses the
matching slot if it already holds the selected frame, otherwise an empty slot.
Only `recycle-one` can replace an occupied slot, and only if that operation
created the inode during this attachment and no retained root or snapshot
references the slot. A snapshot can therefore keep one slot pinned without
preventing the live writer from reusing another. A full bank with no eligible
slot leaves the request `blocked`; it does not evict snapshot data.

A missing unused slot is normal. A missing referenced slot or two packs
exchanged between referenced slots fails retained-root verification, even if
the correct bytes are elsewhere in the directory. Copy the member and all
referenced slots together for recovery. To group frames, add `--pack-frames N` to a `block reclaim compact-one` or
`recycle-one` request, with the current attachment token. Choose 2 through 17
frames (at most 72 KiB including the header). This applies only to the current
request, on a pack-bank member; older single-frame packs remain readable.

Each job commits **one** changed mapping. Extra frames copied into the same
sealed inode are not new placements until a later job publishes their mappings.
A reference to any one frame, including a snapshot-only reference, pins the
whole slot. Other slots remain independently recyclable. Grouping neither
grants space for other member frames nor confers remote placement authority.

### Native read-only export of a dense volume pack

A complete dense volume copy can be served as `/dev/tidefs` on Linux without
opening a member. At module load, supply the independently trusted pack ID as
`pack_id0` through `pack_id3` (four big-endian 64-bit words, in digest order)
and the exact `pack_sectors` in 512-byte units. By default, the pack must be a regular file
at `/dev/tidefs_volume_pack`, not a symlink. With no pack parameters the module
keeps its existing raw-device admission rules; a malformed pack request never
falls back to raw storage.

This path accepts one pack with a 4 KiB-aligned capacity and at most 256 data
frames, in order, from one volume. It checks the header ID, hashes the full
body, validates frame structure and padding, and copies the payload into memory
before registering the read-only disk. The ID must come from the trusted volume
copy, not from scanning a directory. Open devices do not follow later changes
to the source file. This is not a pool-root import, a writable block device, or
a native reclaim job; it cannot assemble sparse or multi-pack volumes.

To serve from pinned pages instead of a memory copy, pass `pack_fd=N` at
module load with the same trusted ID and capacity. The loader must have a
read-only descriptor N for a regular fs-verity file on ext4. This mode requires
4 KiB kernel pages. It supports switching the read-only disk to an exact
replica without closing the disk:

```
tidefsctl block pack-move status /dev/tidefs
tidefsctl block pack-move submit /dev/tidefs /path/to/sealed-replica --instance TOKEN --epoch N
```

Use the instance and epoch from status. Submit queues one job. Poll until the
same instance reports the next epoch idle; check `last_errno=0`, the publish
count, and active inode/device. A failed verification leaves the previous inode
active. The worker pins and verifies the replacement before switching readers,
waits for old reads to finish, then drops its old page references and completes
its old file release before reporting successful idle. Other names and
references remain outside the job. An open block descriptor follows the new
replica without a detach.

This switch does not update a pool root, create a durable recovery name, or
unlink either replica. An idle job is **not** permission to delete the last
recoverable copy. Physical reuse also requires the old inode's other names and
references to be gone. The guest regression measures this separately: the same
allocation descriptor first gets `ENOSPC`, then writes and syncs data into the
retired pack's physical extents while the original block descriptor still reads
the expected volume.
