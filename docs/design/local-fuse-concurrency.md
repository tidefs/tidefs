# Local FUSE threading and asynchronous I/O

Assessment, not an implementation or performance claim. The scope is ordinary
Linux `/dev/fuse` served by the live local Pool owner. The field observation is
from `2b073f37`; the source comparison includes `c226244d`. The
[Pool writeback and reuse design](pool-writeback-and-reuse.md) owns the shared
admission and recovery rules. The [local filesystem gate](../PRODUCT_BACKLOG.md#local-filesystem-repeat-the-source-tree-gate)
owns qualification. Clustered POSIX is a separate mode, as explained by the
[metadata engine boundary](metadata-engine-parallelism-multi-core-metadata-path.md).

## Why a mount can use only one core

There are **two independent serialization points**. First, each FUSE mount has
one receive-and-dispatch thread. Ordinary callbacks run inline; a long request
prevents that session from even dispatching the next independent request.
Second, the root and attached child datasets share a Pool owner mutex, including
for reads. Their separate FUSE threads can run, but cannot independently run
work that holds this mutex. More FUSE readers by themselves would mostly move
waiting from the kernel queue to an owner lock. More CPU threads by themselves
would not let the FUSE lane return to dispatch while it waits on device I/O.

The target is **several operations in flight per mount**, with distinct bounded
worker pools for reads, writes, scrub/repair, trim and rebalance/rebake. Shared
compute-intensive primitives can also have their own bounded executors: one
for a codec family used by both compression and decompression, one for shared
crypto operations, and analogous executors for checksums and parity. Pipeline
workers own jobs and their state; primitive workers only transform admitted
buffers. Let the OS schedule all workers by default, without core pinning.
Only conflicting operations and Pool publication order need to be serialized.
A serial client can still benefit from parallel preparation and I/O *inside*
a large request. A dependent chain of small synchronous calls stays dependent.

## What runs where today

| Stage | Actual execution and limits |
| --- | --- |
| Application and kernel | A normal `tar` or single `cp` may issue one dependent syscall at a time; compressed input can also spend CPU in a different process. Other clients, page-cache reads and kernel readahead can supply concurrent work. FUSE background queue depth, asynchronous-read negotiation, splice and `PARALLEL_DIROPS` are capabilities at the kernel boundary, not userspace worker counts. Direct and buffered opens, source and destination on different mounts, and server-side copy can follow different paths. |
| FUSE ingress and replies | `spawn_mount2` launches `BackgroundSession` with one `Session::run` thread and one reused request buffer. It receives a request then calls `Request::dispatch` against a mutable `Filesystem`; ordinary read, write, lookup, create, readdir, copy, flush and sync callbacks send their replies inline. A blocking advisory-lock wait can defer its reply to a separate thread; that is not a general request executor. INIT, interrupt, FORGET, teardown and deferred replies have lifetimes a dispatcher must preserve. A mount's extra `/dev/fuse` file descriptors are not proof of extra dispatch threads. |
| Adapter and namespace | The adapter has an engine mutex, handle and lookup tables, cache and mmap state, governor admission and rename/locking machinery. Worker-named crates and classification/dispatch helpers do not by themselves launch workers. The engine handle may be used by admin work as well as dispatch. `SharedPoolDatasetOwner::borrow` takes an exclusive mutex and selects the dataset inside the guard; `borrow_mut` is the same lock, not a separate write lane. Independent inode or directory work cannot progress under that shared guard just because it has per-object locks elsewhere. Append currently keeps EOF selection and write under the same mutable borrow. |
| Reads and copies | Kernel cache hits can bypass the daemon. The adapter can serve daemon cache hits; some exclusive local noatime reads can retain cached data across closes, subject to generation and invalidation. An uncached local read selects the live inode/dirty overlay or the authenticated committed layout and reads ranges and chunks synchronously, with checked hole handling, receipt selection, validation and decode. Replica fallback is not parallel hedged I/O. `copy_file_range` has its own engine route and fallbacks; distinguish it from userspace read/write, reflink, sparse copies and cross-mount cases before interpreting a `cp` run. Those operations are not a general parallel data mover. |
| Buffered writes, dirty state and close | Kernel FUSE writeback is optional; the ordinary default is off, and the secondary mount setup disables it. That is distinct from the filesystem's own dirty write buffers, which can accept writes and expose them before durable publication. Staging, pressure and flush can perform work inside the callback; a file-handle `FLUSH` can materialize content and report failure on close. `RELEASE` also manages handle/orphan lifetime and is not the durable-error reporting interface. Kernel writeback changes ingress and adds coherency obligations, not a data worker pool. Primary writable mount setup configures deferred commit and large buffering thresholds; do not infer identical child tuning from a separate session thread. |
| Content preparation and checks | Dirty ranges are coalesced, clipped against EOF and old immutable chunks where necessary, then encoded. File content usually works in 128 KiB chunks (with inline and sparse cases). Filesystem chunk checksums, content fingerprints where used, member record checks, placement/receipt integrity and authenticated roots are separate checks with different inputs. Complete new buffered files of at least four chunks and 512 KiB can encode and checksum on the dedicated write pool; other chunk preparation generally stays inline. After a contiguous member-batch readback, independent record verification uses the dedicated checksum pool at four or more records **and** at least 512 KiB of payload. Small batches and busy checksum admission stay inline. Both paths join before publication; neither is asynchronous member I/O. |
| Compression, encryption, dedup and redundancy | Dataset chunk Zstd/LZ4 uses synchronous encode/decode calls when `data-policy` and effective policy select it; small or insufficiently compressible chunks can remain raw. This is separate from application decompression and from optional member device compression. The device wrappers transform per object inline when selected; encryption and authentication also depend on the exact Pool path and key policy, not on the presence of the wrapper type. Dedup adds content identity and reference dependencies; mirrored copies or parity add physical work but do not imply parallel FUSE dispatch. Do not infer the live codec or encryption setting from a Cargo feature list. |
| Placement and member I/O | Pool placement chooses eligible members and charges their append tails; the mutable Pool controls reservations, receipt generations and publication. Several records can be coalesced into a positioned append; the ordinary path uses blocking file/member reads and writes, sync calls and verified readback. The Pool loops through member syncs. Batching saves syscalls and barriers, but does not on its own overlap waits or CPU and I/O. A file-backed member, kernel page cache or device firmware can perform work concurrently below TideFS without turning its blocking calls into a member I/O executor. |
| Durability | Clean operations can skip work; dirty `fsync`/`fdatasync`, directory sync, synchronous writes and particular mounted rename acknowledgements can force root publication. A dirty `fdatasync` currently reaches the complete dirty filesystem root, not just a data-only write. The ordinary FUSE carrier cannot assume Linux `syncfs` will forward a barrier to this daemon. File/directory close, visibility of accepted writes, and recoverability after a barrier are different outcomes. `do_commit` and persistence verify data and metadata before publishing the root and advance the commit frontier in order. Device syncs and their dependent readbacks can block both the callback and other owner users. `c226244d` batches chunks with their dependent file manifest; it does not batch independent closes into an async worker or remove the root barrier. |
| Background and control | The mount supervisor ticks registered services separately from the FUSE receive thread; live admin has a socket/service path and may contend on the same engine or Pool. Mounted idle reclaim tries the Pool lock and uses slices; manifest loading, synchronous pressure reclaim, commit-related work and export are different paths. Scrub is conditional; other scheduler construction paths can host orphan/optional defrag or scrub work but are not an ordinary FUSE writeback pool. Reopen/replay, authenticated root selection and topology changes are control paths, not steady-state workers. Optional replication, clustered lease/RPC, kernel carriers and ublk io_uring do not provide async local FUSE member I/O. |

Source entry points:

- [FUSE session](../../crates/tidefs-fuser/src/session.rs) and
  [capability negotiation](../../crates/tidefs-fuser/src/lib.rs);
  [adapter callbacks, locks, caches and replies](../../apps/tidefs-posix-filesystem-adapter-daemon/src/fuse_vfs_adapter.rs).
- [Primary mount and maintenance supervisor](../../apps/tidefs-posix-filesystem-adapter-daemon/src/lib.rs)
  and [secondary mounts and owner service](../../apps/tidefs-posix-filesystem-adapter-daemon/src/live_owner.rs).
- [Shared Pool owner, write buffers and commit](../../crates/tidefs-local-filesystem/src/lib.rs),
  [VFS engine](../../crates/tidefs-local-filesystem/src/vfs_engine_impl.rs),
  [content reads and preparation](../../crates/tidefs-local-filesystem/src/content.rs),
  [encoding](../../crates/tidefs-local-filesystem/src/encoding.rs) and
  [persistence](../../crates/tidefs-local-filesystem/src/persistence.rs).
- [Pool placement and sync](../../crates/tidefs-local-object-store/src/pool/mod.rs),
  [member carrier and transforms](../../crates/tidefs-local-object-store/src/device.rs),
  [member batch I/O and verification](../../crates/tidefs-local-object-store/src/store.rs),
  [raw selectors](../../crates/tidefs-local-object-store/src/store/raw_span.rs) and
  [Pool runtime](../../crates/tidefs-pool-runtime/src/lib.rs).

## Where concurrency belongs

1. **Dispatch independent requests, not independent runtimes.** Keep one
   reader per session initially. Hand bounded, owned request payloads and reply
   tokens to an executor; never retain a slice into the reused receive buffer.
   Reserve service for lightweight control and completion paths so a full data
   queue cannot deadlock FORGET, interrupts, unlocks, flushes or unmount. Size
   by queued bytes, requests, and pinned resources, not just thread count.
   Give blocked lock waits cancellable state rather than a worker per waiter.
   Leave `/dev/fuse` fd cloning, multiple readers or FUSE transport io_uring
   for a measured ingress bottleneck. A compatible receipt-to-reply single
   lane is a useful control: an extra queue alone does not count as scaling.
2. **Make the Pool critical section short.** Start with concurrent authenticated
   reads of already committed immutable data: pin the exact dataset/root,
   receipt/placement incarnation and read rights under the owner, then release
   it for I/O and CPU work. Dirty reads still need a consistent live overlay;
   if the plan becomes stale, retry or serialize, never serve the old bytes
   as current. Mutations need explicit owners for directories, inode/range and
   handles, a stable lock order for multi-object operations, and generation
   checks at handoff. Keep same-inode overlap, append and cross-directory rename
   ordered; make different files/directories and two datasets independently
   runnable. Do not replace the mutex with an `RwLock` while acquiring a read
   still mutates dataset selection. Do not put an `await` inside a borrowed
   Pool/engine guard or rely on undocumented lock ordering.
3. **Give heavy primitives their own executors.** Profile checksum, codec,
   crypto, parity and other compute-intensive primitives on actual callers.
   Enqueue batched, admitted transforms to their own bounded pools when one
   core of capacity can help throughput. Compress/decompress can use the same
   codec executor and encrypt/decrypt the same crypto executor. Do not have a
   pipeline worker occupy a slot waiting for another pool to run its next
   continuation: return it to the pipeline on completion. Keep cheap work
   inline; measure queue handoffs, copies and scaling as CPU availability
   changes. Budget threads, memory and completion slots across pools, and
   never use unbounded submission to force work onto a particular executor.
   Preserve what each digest covers, dedup identity, authenticated associated
   data and nonce uniqueness. Pool receipt generation, placement and root
   publication stay with their authority. The first write preparation slice
   may join pure chunk jobs before publication; that alone does not make the
   write callback asynchronous or qualify the separate primitive lanes.
   The live owner tracks admitted queue work and bytes, oldest job age and
   runnable/busy workers per pipeline. Grow primitive workers only when
   upstream demand and primitive backlog warrant it; shrink after sustained
   idleness rather than oscillating on each request. Effective limits come
   from Pool policy and, in a cluster, each node's local budget; node settings
   may limit that node without changing on-disk placement or peer durability.
   Report requested and effective limits, active workers and why a lane is
   throttled. Neither configuration nor live retuning may strand accepted
   work, admit more pinned bytes than can drain, or bypass a sealed frontier.
4. **Overlap member I/O with dispatch and CPU preparation.** Start with bounded
   positioned operations and completion notifications (blocking I/O workers
   are a valid first implementation); use native Linux async I/O only if it
   improves the same measured path. Keep per-member byte and queue limits,
   explicit offsets and append reservations, short-I/O/error checks and bounded
   read priority. Batch adjacent writes and allow independent members/ranges
   to overlap where recovery permits. A submitted write is not complete, a
   completed write is not durable, and a requested flush is not durable until
   its member completion meets policy. Validate data and receipt copies before
   root publication, including degraded/slow members and any reconstruct path.
   FUSE ingress, async member I/O and the ublk front end are separate interfaces.
5. **Use one publisher, not one synchronous execution lane.** Give the Pool a
   bounded admission budget for all attached filesystems, volumes and worker
   buffers, with completion credits and reserved space for maintenance and
   recovery. Let preparation continue while a sealed group publishes within
   budget. `fsync`, directory sync, `O_SYNC`/`O_DSYNC` and block FLUSH/FUA seal
   finite dependency frontiers; newer arrivals must not indefinitely postpone
   them. Wake each waiter only after its correct frontier is recoverable. Keep
   prepublication failure, uncertain publication (fence until recovery),
   durable success and post-publication cleanup failure distinct. Close batching
   must preserve read-your-writes, error ownership and existing acknowledgment
   semantics. Export drains accepted work or refuses safely; stale completions
   cannot commit to a new owner or dataset incarnation.
6. **Give each maintenance pipeline a worker budget.** Scrub/repair, trim,
   and rebalance/rebake use separate bounded pools; expensive scrub,
   verification, compaction/relocation, snapshot walks and cleaning run against
   pinned state outside long foreground critical sections. Return to the
   publisher for bounded ownership-changing steps. Give runnable maintenance a
   budget even under sustained load; snapshots or unavailable members must not
   hold all worker slots. Never free or reuse bytes still reachable from an
   admissible predecessor root, reader, snapshot or replay prefix. Reopen and
   recovery may parallelize verification of independent records after selecting
   the authoritative view, but must not parallelize competing root decisions.

Dispatch concurrency and short owner critical sections should ship together on
one real path before generalizing them. A read overlapping a blocked member
write is a better first acceptance test than a new worker count. Keep the
current fast serial path for small requests if it wins; parallelism must not be
required to preserve correctness. An `async fn` calling blocking syscalls
under the same mutex does not change any of these boundaries.

## Warm FUSE replies and cold-read overlap

On Linux 6.8.0-147, a single reader alternated between two cached 4 KiB
ranges on both writable noatime and fixed read-only imports. Page advice
sent each of the 1,024 reads per batch to the owner; all hit. With the
reader and daemon on separate vCPUs, the median time from `pread`
entry to daemon receipt was 35–48 µs. The daemon took 6–11 µs to post
its reply, and the reader took another 31–38 µs to return from `pread`
after the post began. These are traced intervals, not a CPU profile.
In untraced rounds on that guest, sharing one vCPU improved throughput
from 8,726–11,012 to 22,452–23,285 reads/s. This does not qualify
production CPU affinity or remove the synchronous FUSE round trip.

Test [FUSE over io_uring](https://docs.kernel.org/filesystems/fuse/fuse-io-uring.html)
separately. Linux gives it per-CPU queues, but still uses `/dev/fuse`
for some operations, including interrupts. Check request and reply
custody, control and unmount progress, and one-reader and concurrent
loads on the same kernel. Do not copy retained payload into
another cache to address a delay outside the cache probe.

The [libfuse transport control](../../validation/fuse-ring-control/README.md)
confirmed that ring delivery can help a 4 KiB reply from resident
userspace bytes on Linux 7.0.0-44. It spent nine extra daemon threads
on a nine-vCPU guest and gained less at 128 KiB. A TideFS candidate
must account for per-mount control and ring resources, and preserve
the existing handle, reply, and drain rules. Compare ordinary buffered
owner hits against the current receiver at the same cache and worker
budget. Include concurrent reads, cancellation, and unmount under
load before considering a runtime cutover.

### Separate kernel registrations from userspace receiver threads

Linux 7.0 waits for a slot on each possible-CPU FUSE queue before it
switches request delivery. It chooses the queue from the calling CPU.
That requires registering slots for all supported queues; it does not
require a separate userspace receiver for each one. The submission and
commit commands carry the queue identity. The [shared-ring control](../../validation/fuse-ring-control/README.md#share-one-userspace-ring)
used one userspace ring to serve every CPU and kept the classic receiver
for control operations. The isolated 4 KiB tail returned to classic FUSE
levels. Nine overlapping readers beat classic FUSE but ran at less than
half stock libfuse throughput. Do not integrate one shared dispatcher as
the TideFS warm-read fast path.

A future transport test should preserve CPU-local completion where it
matters without spending one thread for every possible CPU on every mount.
Account for per-CPU slot buffers separately. A smaller thread count does
not reduce the kernel's slot registration requirement.

The existing two-worker member lane addresses a different delay. Keep
at most two outstanding buffered read replies per fixed local import.
Both must own existing Pool and host worker credits; keep the existing
single-job rule if a direct read is involved. Release waits only for its
own admitted replies, and teardown drains all of them. A saturated or
unfunded read still takes the existing inline path. Qualify this with two
separately held member requests and a concurrent warm hit, exact data
after release, a one-credit control, and a matched ordinary stream. This
is not an attempt to speed up an isolated warm request.

### Separate dispatch from Pool ownership in the progress test

A cold read can keep its FUSE receiver from taking the next request.
A sibling dataset mount has another receiver, but shares the Pool
owner. Use that split to determine which boundary a warm read needs
to cross. Do not add a worker or change cache admission for this test.

On one writable local Pool, warm a file on the root mount and a file
on a sibling mount. Hold an ordinary inline buffered read at its
member transfer. Drop the clean Linux pages for each warm descriptor
and let both readers try their cached files before releasing the
member. Alternate which mount serves the cold read. Without a hold,
both readers must get exact bytes and record owner-cache hits. Under
the hold, count progress only if a reader returns exact bytes while
the cold request is still pending. Require both warm reads to return
after release and distinguish kernel page hits from owner hits.

Start the launcher for `pool status --cache-only --json` before
opening reader descriptors, then start the command during the hold.
Report separately whether the owner responds, whether each mount was sampled,
and whether the sample belongs to the same import. A refused or partial
sample cannot certify cache activity. Compare the final complete
counters and charges after release. Export and verify the data on a
fresh read-only import. Keep file size, cache and worker limits, member,
and byte checks the same for both mounts.

If the sibling read completes while the same-mount read waits, a
separate receiver is sufficient for that tested hit. If both wait, do
not recommend splitting mounts as a workaround; locate the shared
dependency first. A forced hold tests progress, not the throughput or
tail cost of mounting more datasets. Even a positive result needs an
unheld scan comparison before recommending a layout change.

### Compare an ordinary scan without moving the warm cache

Keep two writable mounts of one Pool in each arm, with equal warmed
sets and equal but distinct scan files. Warm both to the same
per-dataset byte limit. Move only the scan: on the foreground reader's
mount it shares the receive thread; on the other mount it still shares
the Pool and governor. Do not compare a full cache with an empty
dataset. Turn around the order of the layouts and the role of the root
and child mounts, and sample counters outside the timed interval.

Count exact owner hits on the foreground dataset and the same number
of scan misses and bypasses in both layouts. Reject a comparison that
changes cache fills, evictions, grants, or retained charges. Judge the
layout on both phases: measure all warm reads and the subset that
overlaps a scan `pread`, and measure the sustained scan rate. A lower
foreground tail alone is not a win if the scan loses throughput.
Report CPU steal and verify the data after export and read-only reimport.

This compares an existing layout choice, not a scheduler replacement.
A mount adds a receiver and uses another dataset's bounded cache;
creating extra mounts per reader would spend threads and RAM without
removing the Pool's shared data dependencies. Do not change defaults or
extrapolate across workloads from this test.

### Keep warm hits moving beside small fixed reads

An aligned buffered 4 KiB miss on a fixed local read-only mount
can block later warm reads even though they need no member I/O. Use
an existing worker only when a nonempty owner-cache page hit on the
same mount started less than 25 ms earlier. This signal predicts reuse;
it does not prove that a page is current or grant worker credit. Without
recent hits, a cold-only stream stays inline.

Keep the original reply slots, pinned view, Pool and host admission,
file-close join, and fill ticket. Verify the whole frame before copying
the requested page. The off-owner plan for this request accepts one
covering 4–128 KiB chunk; other layouts use the existing fallback.
Clip the reply to the pinned file size. The worker needs at least 2 KiB
of data; shorter tails and reads at EOF stay inline. This leaves the
FUSE round trip for an isolated warm read unchanged.

### Protect active metadata readers on a fixed import

A resident kernel page does not announce a competing owner workload.
Before an aligned fixed-page miss might block the dispatcher, a recent
extended attribute value reply for another inode can signal metadata
demand. The read cache keeps one mount-local witness with the same
25 ms horizon as the warm page signal. Failed and size-only requests
leave it unchanged. Clearing the read cache drops the witness. The
signal cannot predict the first metadata request, grant credit, or
attest to data.

The dispatcher, read authority, worker limits, and close and export
joins stay the same. In the [mounted comparison](../../validation/local-read-progress/README.md#check-a-fixed-read-after-a-metadata-reply),
metadata finished during the hold after a recent reply. The test kept
isolated scans inline and verified the same-inode, expired, failed, and
no-credit controls. No disk format or migration change is needed.

### Keep fixed reads moving when retained views fill

Two idle open files can occupy both retained read views. If a third
file qualifies for a fixed buffered worker, take the existing worker
credit and charge an exact clean view for that request only. Do not
evict an open view, add a retained slot, or cache a manifest for the
temporary view. Release its charge when the worker finishes, before
replying. Without credit or a clean view, use the inline read.

This applies to fixed buffered imports only. Direct I/O and mutable
views keep their existing admission. A new view still needs the exact
validated handle, committed inode and selected member receipts. The
worker and reply limits do not change.

### Reuse bytes from the verified fixed frame

An aligned fixed page miss already pays to verify the covering member
frame. When the read cache sees a repeat and has a fill ticket, let the
worker copy up to eight forward pages from that verified frame. Stop
at the frame boundary or the last complete page in the pinned file.
Leave short replies, holes, and unsupported frames on the existing
path. The FUSE response includes only the original requested bytes.

A wide fill must fit in spare cache bytes and a vacant entry. The Pool
governor charges table growth and the largest complete prefix that fits
its Pool, category, and dataset limits in one turn. No wide fill can
replace another entry, grow the entry limit, or ask another dataset for
credit. If fewer than two pages fit, use the normal one-page fill.
A revoked ticket installs neither copy. A first miss still copies only
the requested page, so an isolated scan cannot buy forward pages.

### Ascending page demand trial

Do not extend forward fills to three adjacent ascending misses. The
[trial](../../validation/local-read-progress/README.md#test-ascending-fixed-page-reuse)
used the same fixed worker, verified frame, fill ticket, and spare-room
limit as repeat-only admission. It installed no demand fallback on
refusal. It helped nearby reads but did not meet the sparse performance
gate. Keep repeat-only admission and the existing demand headroom.

### Leave room for demanded fills

Do not wait for an eviction to recover speculative bytes. When admitting
extra verified pages, leave one 4 KiB page for each vacant slot after the
fill. If the current tables cannot cover those slots, also leave an
allowance for table growth. Apply the same allowance to the local byte
limit and to the Pool governor's global, category, and dataset limits.
The allowance is not a charge and does not change ordinary fill policy.
It protects one-page demand while free slots last, not larger reads or
unbounded churn. Verify the 160 previously cached files with all, half,
and none of the next reads nearby. Keep the slice only if those files
survive and nearby reads still benefit over one-page fills.

### Fixed local FUSE ring trial

Do not adopt the single-dispatcher ring prototype. It registered two
slots per possible CPU queue on one userspace ring. It reused the
existing request parser and Pool cache, staged replies in the matching
slots, and kept `/dev/fuse` for non-ring operations. The two carriers
used the same 1 MiB transfer limit.

On Linux 7.0.0-44, three paired runs used 4,096 advised 4 KiB reads per
reader. A native reader checked the bytes and used separate warm files
under concurrency. An untimed trace observed 64 commit-and-fetch calls
for 64 advised ring reads and none on `/dev/fuse`. Pool counters
confirmed owner cache hits. The runs checked short EOF, sibling Pool
isolation, clean export, and legacy fallback with the kernel ring disabled.
They did not qualify interrupted reads or teardown with a held worker.

| Fixed read-only TideFS import | `/dev/fuse` reads/s | Ring reads/s |
| --- | ---: | ---: |
| One reader | 6,578–7,982 | 5,806–6,936 |
| Four readers | 27,552–29,968 | 16,177–25,590 |

A libfuse 3.18.3 control in the same guest used a patterned file with no
Pool. The native reader measured 6,591–10,527 reads/s on `/dev/fuse`
versus 13,840–18,408 on the ring with one reader, and 31,702–38,309
versus 39,789–64,432 with four. That control establishes neither a
TideFS gain nor the cause of the regression. A future carrier trial
should account for the difference between dispatch and reply ownership
before adding another queue. No product defaults or cache authority
changed.

### Sealed backing files cannot replace cache entries during an open

A fixed read-only import is the narrowest place to bypass the FUSE
read reply. One design would replace a complete, verified, charged
file in the Pool cache with a sealed backing file, then pass that file
to Linux. It would leave the Pool as the authority for source bytes and
would not expose member files. The ordinary carrier would still serve
files that have no backing, including when admission is refused.

Do not promote a live inode opportunistically. In three private Linux
7.0.0-44 probes, a disposable FUSE mount registered a sealed 5,020-byte
file. Passthrough reads returned exact data, the short tail, and EOF
without a daemon READ. Adding `FOPEN_DIRECT_IO` with the same backing
sent one read through the daemon. Switching to passthrough while an
ordinary buffered open was live returned `EIO`. Switching back to an
ordinary or an unbacked direct open while the passthrough file was live
also returned `EIO`.

Closing the descriptor and unregistering the backing did not invalidate
an outstanding read-only mapping. It still returned the exact 5,020
bytes. The kernel withheld RELEASE and refused normal unmount with
`EBUSY` until the mapping closed. An ordinary open then worked again.
This was a kernel carrier probe, not a TideFS mount or throughput test.

Keep the current FUSE carrier unless a replacement can choose inode
mode before the first open, preserve ordinary opens when no credit is
available, and hold the charge through mapping and teardown. A cache
entry eviction or a close of the backing descriptor is not the lifetime
boundary. Do not trade open compatibility, charged memory, or exact
source verification for a shorter warm path. A new design must compare
verified cold reads and mixed opens with the ordinary carrier as well as
warm throughput; do not time only files that already have a backing.

## Rebalance and rebake execution boundary

The mounted `device remove` path moves receipt-backed objects, reconciles
live and retained manifests, and publishes the reduced topology. It does
not consume rebalance intents or convert ingest extents to a new durability
shape. Dataset defrag merges compatible extent-map entries in place. It does
not relocate payload bytes.

The [mounted scrub bridge](../../crates/tidefs-local-filesystem/src/scrub_repair_integration.rs)
classifies rebake candidates, but its local scrub reports lack the placement
receipts needed to admit them. The mounted owner dispatches repair jobs, not
rebake entries. The [placement runtime](../../crates/tidefs-placement-runtime/src/runtime.rs)
returns capacity rebalance intents in its cycle report; no mounted owner
consumes that field. [`RebakeService`](../../crates/tidefs-shard-group/src/lib.rs)
has a serial read, encode, write, and commit step, but its scanner, reader,
writer, and committer have no live Pool implementations in the tree. Its
resume path reconstructs the cursor with no-op adapters and the default
policy. Resuming that cursor is not mounted recovery.

Qualify a serial [receipt-backed move](foreground-storage-redesign.md#select-a-rebake-replacement-through-the-current-pool-root)
under the existing Pool publisher before adding workers or changing the
protection policy. Only the owner can publish a verified replacement. The
[mounted install boundary](foreground-storage-redesign.md#install-the-sealed-successor-before-replying-to-the-mounted-caller)
specifies when that owner can reply and how to query an interrupted attempt.
Selecting a replacement and retiring the old placement are separate operations.

On disposable mounted media, verify exact live and snapshot bytes and the
selected receipt after cuts before and after the selecting commit. Include
a stale-source or changed-policy refusal and an interrupted retry without a
duplicate retirement. The [mounted admission contract](foreground-storage-redesign.md#admit-one-optional-move-without-waiting-for-the-mount)
threads one bounded move through the existing supervisor without waiting
for the Pool owner. It does not enable rebake. Compare serial and bounded
worker preparation with identical authority checks, including under active
foreground I/O. Threading the planner or no-op adapters cannot qualify the
maintenance lane.

## Mounted write preparation controls

`pool set <pool> perf.write-workers=<0..8>` sets the persistent ceiling
(default 4). `pool import <pool> --foreground --mountpoint <path> --node-write-workers <0..8>` can
lower it for the owner on that node. The effective cap also cannot exceed
that process's available CPU count. At a cap of 0 or 1, preparation stays
inline. The owner starts a new lane only for enough independent chunks in
an already admitted complete-file write. It keeps idle workers for reuse,
and joins any lane it retires before lowering the cap or growing a
replacement. It does not change affinity, placement, or durability.
The node option is local to this mounted owner, not a budget shared
across several Pools or a replicated worker count.

## Mounted parity controls

`pool set <pool> perf.parity-workers=<0..8>` sets the persistent ceiling
(default 2). `pool import <pool> --foreground --mountpoint <path> --node-parity-workers <0..8>` can
lower it for the live owner on that node. The effective cap also cannot
exceed the process's available CPU count. At a cap of 0 or 1, all parity
calculation stays inline.

The owner sizes the lane from independent byte windows in an eligible
stripe. Eight consecutive eligible jobs with a lower target shrink the
lane. Healthy reads and smaller stripes skip the lane. The owner joins
retired workers before starting a replacement or acknowledging a lower
committed cap. Neither limit changes affinity, shard geometry, placement,
or receipt publication. The node option limits this owner, not the sum
across several Pools, and is not a cluster-wide reservation.

### Use spare parity slots under contention

The mounted erasure writer calculates independent parity windows before
writing shard bodies and publishing placement receipts. Stock requests a
full worker grant and computes inline if it cannot get one. The candidate
tries smaller exact grants down to two and changes the executor's width
only after the old threads join. It leaves shard geometry, durability,
and the Pool publisher unchanged. `ParityWorkerLimit.v` and
`NodeWorkerSlots.v` passed Rocq checking for the grant bounds. The model
assumes refused probes return their slots; it does not prove the Linux
implementation or the correctness of shard bytes.

The Linux 7.0.0-44-generic fixture used disposable ordinary FUSE Pools
with five 128 MiB regular-file members (`erasure=3+2`). Each run created a
fresh Pool, set a three-worker mount cap and a four-slot host roster,
wrote 8 MiB, and synced the file and its directory. The fixture held
kernel file locks in a private mount namespace to leave two slots free.
It compared release builds in baseline/candidate, candidate/baseline,
and baseline/candidate order.

The baseline ran inline and the candidate took two slots in each pair.
Durable time includes the write and both syncs. Steal is the guest-wide
fraction of CPU ticks over that same interval, not the owner's CPU time.

| Pair order | Baseline, ms | Candidate, ms | Candidate elapsed change | Baseline steal | Candidate steal |
| --- | ---: | ---: | ---: | ---: | ---: |
| Baseline then candidate | 3804.317 | 2253.792 | −40.76% | 33.63% | 31.96% |
| Candidate then baseline | 1437.940 | 2096.160 | +45.78% | 23.47% | 30.76% |
| Baseline then candidate | 1977.297 | 1930.891 | −2.35% | 32.02% | 28.33% |
| Candidate then baseline, no slots held | 2437.840 | 2394.815 | −1.76% | 32.46% | 32.96% |

With one slot free, the candidate ran inline. With no slots held, both
builds used three workers. All ten runs reopened read-only and compared
every byte with direct reads. One candidate run killed the owner after
both syncs and before export. After each case the fixture acquired all
slots it had not kept locked. The locks simulate slot occupancy, not a
second mounted writer.

Keep the change off `master`. High common steal is not itself a reason
to reject a paired comparison. The first and third baselines reported
similar steal, yet their elapsed times differed by 92%. The near-balanced
no-hold control agreed within 2%, but both builds took the three-worker
path there. The altered path's observed effects span a clear gain and a
clear loss. One pair also differs by 7.29 percentage points of steal.
This sample supports neither a repeatable gain nor a repeatable regression.
Do not subtract guest-wide steal from a wall interval that includes I/O.

Repeat with alternating pairs and same-build repeats at the tested
occupancy to estimate actual noise. Record per-phase time and steal to
locate any residual imbalance; do not require a fixed absolute steal
ceiling. Both release builds completed. The focused unit test did not
run because its `anes` dependency was absent from the offline cache.
This trial did not cover degraded repair, a power cut during a barrier,
or performance against OpenZFS.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Mounted fixture on `experiment/mounted-parity-spare` | `b7c601f55c56e3183b69529927f5609b0442a451` |
| Baseline release binary | `84aa92dc8c0bafad255d3c4adc67222e51eba8b604dd82cf58cb2dbcc255ecb3` |
| Candidate release binary | `0caf33326a5590dda5dda9f7594e5dfd1968f4d9a457e89a701b9b6fa02529a3` |
| Full matrix transcript | `45c62b5eebcb12ea0792d85b2fe7e1aba099c49cce8685436522238e82b9b226` |

## Shared node worker budget

`--active-worker-limit` limits one mounted owner. On Linux, ordinary local
FUSE owners also share a host budget if they open the same
`/run/tidefs/worker-slots` directory. The host policy is independent of
Pool UUIDs. Snapshot exports, rebuild-only mounts, clustered owners,
remote FUSE clients and standalone block owners do not join this roster.

Before starting participating owners, configure the directory as follows:

1. Create `/run/tidefs/worker-slots` as root on a host-local filesystem.
2. Write the desired count, `0..=32`, to `limit`. Create that many empty
   regular files named `slot-0`, `slot-1`, and so on. The directory and
   files must be owned by root and not writable by group or others. Do not
   use symlinks or hard links for slots.
3. Start the owners with the same `/run/tidefs` visible to all of them.
   Recreate the policy before mounting after a reboot if `/run` is volatile.

A missing directory leaves owner-local behavior unchanged. A zero limit,
unreadable or invalid policy, or missing slot keeps extra work inline for
that owner. The owner reads the policy at startup and keeps the slot
files open. To change it, drain and stop all participating owners before
editing it. Do not replace slot files or the directory while owners are
running. Older binaries and owners in isolated mount namespaces are not
covered by this limit.

An eligible batch gets its per-Pool reservation and tries to lock its full
set of node slots before dispatch. If it cannot get enough slots without
waiting, it drops its partial reservation and runs inline. Worker slots
release when the work joins or the owner exits. These locks do not grant
Pool leases, replace import exclusion, or authorize publication. The budget
counts admitted extra workers, not idle threads, inline callers or bytes.

The foreground member read reserves two workers together. A single free
slot does not preserve parallel execution: the read uses the existing
inline path instead. The [mounted one-slot test](../../validation/local-read-progress/README.md#one-free-slot-does-not-preserve-a-two-worker-read)
observed that fallback in both owners and recovered two-worker execution
after release. Do not treat a free slot as measured read-service capacity.

The [two-owner Linux fixture](../../validation/local-read-progress/README.md#two-owners-on-one-node)
checks contention, inline fallback, normal return and return after owner
loss. Clustered coverage requires its own CLI owner test after the
[storage fencing prerequisite](locking-audit-checkpoint-and-recovery.md#mounted-posix-lease-expiry-is-not-a-storage-fence).

## Charge shared primitive workers until join

Reserve base capacity for READ, WRITE and the separate maintenance lanes
before admitting optional primitive workers. Use one ledger per node for
these worker grants; do not treat each Pool owner's local cap as a node
cap. A live Pool owner reports admitted work, the primitive backlog and
the pipeline workers ready or busy. Check the owner incarnation and
policy revision at admission. Use demand to propose growth, not to
create a grant. When demand drops, stop assigning jobs to excess workers
and let them finish their current work. Do not pin CPUs by default.

Charge a grant to the Pool and the node before spawning the worker. Use
an exact node incarnation, slot and use generation for start and join
notifications. Keep starting, running and retiring workers charged. A
failed spawn can return its grant only when no thread can start from it.
A stop request or late notification cannot free a grant. On a lower limit,
stop growth that would violate the requested limit and report it as
pending until enough exact joins complete. Unrelated Pool admission must
not wait for the retiring owner when its own capacity still fits.

This worker grant does not cover input, codec workspace or the result
entry. Charge those under the continuation and lane budgets before
posting. Release the worker when it joins, but retain any result still
owned by the original READ or WRITE lane until collection or discard.
Do not use a worker join to infer member I/O completion or publication.

[PrimitiveWorkerTurnover.v](../../proofs/local-root/PrimitiveWorkerTurnover.v)
checks one optional grant against current Pool and node counts, including
base reservations. It assumes serialized admission and true terminal
notifications. It does not choose demand thresholds or establish Linux
fairness. In a two-Pool trial, hold one worker at retirement, change the
limit and ask the peer to grow. Check that the peer cannot spend the held
slot, both base lanes still do useful work, and an exact join allows a new
grant. Repeat with failed spawn and stale notifications. Measure queue
age and throughput against fixed-width execution, and reject growth that
raises foreground tails without improving completed work.

## Return from a shared transform without new ingress credit

Give each admitted foreground request a continuation entry in its original
READ or WRITE lane. Keep the entry charged at Pool and node scope while a
shared primitive runs. Reserve room for its input, bounded output and
completion before handoff. The source worker yields its execution slot;
it does not hold a Pool lock or wait for the primitive. If the primitive
cannot admit the work, keep it under the original ingress charge and
backpressure there. Do not start a private worker on that path.

The primitive publishes a result into the reserved entry after it has
finished using the buffers. The completion names the source lane, Pool,
owner, slot, slot-use generation and executor incarnation. A stale or
undrained result cannot become ready. A ready entry waits for a worker in
its original lane; it does not take another ingress slot. Pick ready
continuations before accepting more work once ingress is full. This
requires a runnable source worker and an independent completion wakeup.
It does not give the primitive credit to mutate a mapping, write a member
or select a root. The Pool still validates the read view or the write
predecessor before using the result.

[ForegroundComputeReturn.v](../../proofs/local-root/ForegroundComputeReturn.v)
checks the transitions for one admitted entry and one transform use. It
checks that the handoff releases the worker while retaining storage,
that only an exact terminal result can resume in the source lane, and
that owner loss cannot release undrained storage or resume a dead owner.
The model assumes a live source worker can be scheduled. It does not
establish fairness, buffer custody in the kernel, or an end-to-end memory
bound for multiple entries.

For the first mounted trial, reuse immutable chunk inputs from the
existing encode and verified decode paths in
[`content.rs`](../../crates/tidefs-local-filesystem/src/content.rs).
`WriteChunkWorkers` joins complete-file batch preparation in the caller.
The read path checks stored chunk bytes and may need a second Pool lookup
for a dedup redirect. Leave redirects and media authority with the Pool;
submit only the bounded transform to the shared executor. These existing
paths are candidates for the seam, not proof that both directions are
already routed through a shared executor.

Count codec workspace as well as payloads. In a macOS diagnostic with
Zstd 1.5.7, a 512-byte chunk from the existing level-22 encoder used
134,706,976 bytes of retained streaming decoder context. Streaming into a
fixed, manifest-sized destination used 227,040 context bytes. Both counts
exclude the input and destination buffers. The bulk alternative used less
context but accepted an oversized advertised window and an empty payload
that the existing stream refused. The experimental branch keeps streaming
checks and requires complete input and exact output. Calls without a
manifest length still use the existing path.

The Linux builds at `ff0a918746` and `755ec1ef4` wrote identical plain,
Zstd, and LZ4 chunk frames on disposable FUSE mounts. In each direction,
the other build recovered the exact inode and bytes after `fsync` and
owner `SIGKILL`. The candidate also passed ten focused Linux checks,
including the streaming window boundary, damaged trailers and allocation
receipt validation.

### Separate decoder workspace from mounted read throughput

A Linux probe held four Zstd 1.5.7 contexts live after decoding exact
output. With stable output, the four contexts retained 908,192 bytes at
both encoder levels. The original buffered stream retained 10,345,632
bytes at level 3 and 538,827,936 bytes at level 22. These counts exclude
input, output, transport and allocator overhead. The probe used 512-byte,
64 KiB and 1 MiB decoded chunks and reported the same context sizes at
all three widths. It did not establish a maximum across all valid input.

The mounted trial measured a separate question. On a six-vCPU Linux
guest, both optimized CLIs read the same member for each codec, through a
fresh read-only mount for each sample. Each client opened its own 2 MiB
file with `O_DIRECT` and reread it 128 times in 64 KiB requests. The
fixture checked the stored codec and compared all bytes on the first and
last pass. Six paired trials per cell balanced which binary ran first.
These are repeated reads on file-backed media, not cold-device results.

| Stored codec | Clients | Baseline median MiB/s | Candidate median MiB/s | Paired change (median; range) |
| --- | ---: | ---: | ---: | --- |
| Off | 1 | 130.01 | 119.38 | −4.9%; −18.1% to +1.6% |
| Off | 4 | 171.69 | 171.05 | −0.9%; −20.0% to +7.2% |
| Zstd level 3 | 1 | 262.23 | 270.08 | +1.0%; −6.8% to +18.3% |
| Zstd level 3 | 4 | 412.29 | 421.42 | +3.7%; −0.6% to +33.5% |

Four-client Zstd runs increased sampled anonymous resident memory by
248–256 KiB for the baseline and 188–196 KiB for the candidate, relative
to the same owner just before reads. The sample includes other owner
work and can miss brief peaks. Neither the single-Pool trial nor four
outstanding readers proves four concurrent decodes or qualifies a shared
codec lane. The throughput results do not establish a repeatable gain;
the single-client plain control also needs an explanation. Keep the
runtime on the experiment branch. Before assigning shared credits, debit
workspace together with the carried buffers and verify actual overlap,
terminal release and the cap across Pool processes.

| Decoder evidence | SHA-256 |
| --- | --- |
| Native Linux build log | `a5402e512dd6a1abced3df5b084bdb6b8f4f5a22432b010e7fe21e3cd5a01107` |
| Cross-build FUSE log | `70d8c16755cbe59a50fe67449edeba488fcac1f9bd8faa163cb185fa05947adb` |
| Optimized Linux build log | `c157d74cceec92905ddc1fba389972e94f26eac497416c138bdac35a80862b02` |
| Four-context workspace log | `fd29409475a54698ed258f7bc1b20d7f596c7f2dbc4a774b080d8496037919ea` |
| Mounted paired reads, baseline first | `d1c9ce39ab6f3a0df68ab0ea82044a0a7f133eac9b2cb978968255acfa8a48cb` |
| Mounted paired reads, candidate first | `0915f056a42bb79ef0e856640de64fcf18143e38f41d400e998a66060b93bf0b` |

Hold a transform from one Pool on disposable Linux. Show that an
already-admitted request on the same lane that needs no transform can
run on the yielded worker. Keep all ingress entries charged when you
release the transform, then require an exact result through its own lane.
Stop the owner before completion
in a separate arm and require drain before any reuse. Then reverse the
codec direction and the Pool roles. Reject a design that needs a fresh
ingress entry on completion, grows retained bytes beyond the configured
bounds, or occupies a foreground worker while waiting on compute.


## Separate writable read completion from the owner

An ordinary writable direct read can finish both member transfers and
still wait for a disjoint `fsync()` on the Pool owner. The
[mounted attribution](../../validation/local-read-progress/README.md#attribute-the-writable-direct-read-reply-wait)
locates the wait after payload I/O. Raising the number of optional
workers does not remove this dependency. The current guard also enforces
real authority: the existing read reselects bytes or EOF if an overwrite,
truncate, or rollback withdrew the view while the read was in flight.

For a successful exact result, test a narrow completion check against the
retained view and an owner-published fence. Use the existing dataset, view,
and handle generation together. A local change must withdraw its affected
views before their new bytes or EOF become visible. A Pool-wide invalidation
must close that check before an uncertain publication can authorize another
reply. An implementation needs an explicit order between withdrawal,
fencing, and acceptance of a result. Today the fence is read under the
owner, and a registry match by itself does not prove that the Pool can
complete a read. Audit every caller that can change the fence, including
volume flush and lifecycle paths, before testing a split. Keep raw pin
custody separate: it protects addresses until the worker has finished
reading, not the authority of the resulting bytes.

Keep the current authoritative read when a result cannot pass the narrow
check. Do not retry on the shared payload worker while holding the raw pin
or charging new data ingress. When the check is eventually off-owner, make
sure a stale result that needs the owner cannot take all host read worker
threads out of service. Keep the existing reply and its charged storage
until the completion is delivered or discarded. This is a proposed seam,
not a claim that the current per-Pool worker is host-wide.

The [live-gate experiment](../../validation/local-read-progress/README.md#check-the-live-writable-read-completion-gate)
passed a later sync hold. It refused earlier holds with the raw gate closed.
The [next comparison](../../validation/local-read-progress/README.md#price-the-writable-read-completion-change)
sampled receipt authorization closed at the two early sync holds, with the
selector and transition bits clear. It did not qualify the candidate under
unforced mixed load. The [transition trace](../../validation/local-read-progress/README.md#trace-the-first-receipt-reservation-on-a-writable-import)
identified the high-water reservation at both early holds. The first
allocation after writable import starts above the prior owner's durable
ceiling. A prior durable mutation moved its reservation ahead of one
held read, but did not remove the write, barrier, or readback.

Keep the guarded early path. The current pending state covers both an
in-flight marker update and failure to finish that update. It grants no
receipt issue in either case. An independent completion proposal needs
its own evidence that the earlier selected view is still authorized:
exact handle and view, live selector and layout authority, and an ordered
way to stop admission on failure. Showing that one old file survived a
failed reservation does not establish those conditions. The
[prepaid startup trial](../../validation/local-read-progress/README.md#reserve-the-first-receipt-before-writable-ingress)
moved the existing marker operation before ingress and tested failure
before mount. It did not establish a timing gain and advanced the
ceiling on idle startups. Keep lazy reservation by default. Any future
proposal that moves this cost must count the marker write, barriers,
and readback through the full foreground completion boundary.

The first mounted gate must return the exact 256 KiB reply before releasing
the sibling sync in all held pairs. Repeat the overwrite, truncate, rollback,
and exact reopen controls. Add a publication-fence cut, a stale handle
control, and a two-Pool capacity test before expanding the route. An injected
hold establishes progress only; qualify production timing with the matched
foreground workload and OpenZFS at the same persistence boundary.

## Host executor completion custody

Start with positioned reads of exact immutable member ranges. The Pool
owner retains the read view, receipt and member custody; the host executor
does not interpret a path, choose a placement, or send an application
reply. The owner verifies the returned bytes for the same view. A shared
worker cap without shared submission and completion does not exercise this
handoff.

1. Charge descriptor, byte, and completion budgets at the Pool and host
   lane before submission. One slot covers the request, its pinned or
   copied bytes, and its result. Store the result
   in the same slot instead of requiring a second free entry on completion.
   A data-full lane cannot use the control or recovery reserve. Completion
   and drain never wait for new ingress credit. Do not copy the whole
   buffer into the control message.
2. Identify one use by lane, slot, Pool, owner incarnation and slot use
   generation. Allocate the last two inside the service, not in the
   frontend. A completion must match the exact ticket. Retire a slot before
   its generation wraps. Use a fresh executor incarnation after restart;
   keep the preceding session memory unavailable for reuse until providers
   can no longer access it.
3. If an owner stops, stop admissions for that incarnation and suppress
   replies for it. Cancellation acceptance is not evidence that the worker
   or device has stopped touching the buffer. Hold the slot, the member
   reference and its byte charge until the backend proves terminal release
   and the result is consumed or discarded. If release is unknown, leave
   the slot charged. Another Pool's eligible work can use its own reserved
   capacity; it cannot reclaim the stopped owner's slot.
4. A terminal result releases only the use it names. It is not a storage
   acknowledgment. Start with reads so the handoff cannot introduce a late
   media write. A subsequent write path needs an exact reserved destination,
   a proven drain before reuse, and the existing publication fence for
   uncertain effects.

Treat a full endpoint as backpressure only when the transport proves it
sent nothing. Park the continuation without holding the dispatcher or an
execution slot. A partial descriptor transfer, or a full post without an
exact completion, is not permission to retry a write; retain the fence
until recovery can exclude a late effect.
[HostExecutorSubmission.v](../../proofs/local-root/HostExecutorSubmission.v)
checks this distinction for an abstract send. It assumes the transport can
tell a zero-byte attempt from a partial send; it does not prove that the
kernel, provider or owner honor the fence.

Apply the same distinction to each member of a read group. If a later
submission definitely sent nothing, stop submitting the group and do not
return its bytes. Drain the members already posted, then discard the
group before reusing its slot. If a transfer is uncertain, it still
owns custody. A request generation can reject a stale notification;
it cannot stop a late write into a reused result buffer. Keep checking
completions without acquiring more ingress credit.

[HostExecutorCompletion.v](../../proofs/local-root/HostExecutorCompletion.v)
checks the per-slot state machine. It treats terminal provider release and
the ordered observation of owner stop as inputs. It does not prove a provider
reports those events correctly, that completion dispatch makes progress, or
that the aggregate lane budgets are enforced. For carrier acceptance, hold
one member read before completion, stop its Pool owner, and check a second
Pool returns exact bytes while the first slot stays charged. After releasing
the held read, reuse that slot and check that the next request receives only
its own result. Exercise the same-mount progress case separately.

**Is this good enough?** This design can remove a shared-owner wait, not a
serial member barrier. On cheap hardware, one shared lane per direction and
in-slot results avoid a worker or extra queue per request; leave cheap hits
on the existing direct path. For wide hosts, partition by local CPU and
backing queue so a stalled member cannot occupy a global completion loop.
Reject the handoff if an extra copy or cross-process wakeup spends more than
the owner wait it removes. Compare exact useful completions, p95 and full
drain at the same guarantees before claiming an advantage over OpenZFS or
Ceph. This design does not qualify supercomputer-scale scheduling.

### Reserve progress in a shared lane

The [mounted WRITE saturation test](../../validation/performance/hosted-singleton/HOST-SELECTOR-PAIR.md#fill-the-shared-write-queue-with-mounted-requests)
shows why socket backlog is not enough. The prototype prepares the prefix
before it attempts to connect; a full queue then fences the live owner.
Reserve the exact slot and byte charge before advancing tentative owner
state, and preserve the dirty write if admission refuses before transfer.
Once the owner sends the descriptors, keep the charge until terminal
collection or discard. Owner exit and client timeout do not release it.

The [pre-staging credit trial](../../validation/performance/hosted-singleton/HOST-SELECTOR-PAIR.md#reserve-host-write-capacity-before-mounted-staging)
proved live retry and queued custody for the private singleton. It used
one fixed host roster and a separate control socket. It did not back
separate Pool reservations or reserve actual service for the control
socket. Use those stronger requirements for the release design.

The [protected selector trial](../../validation/performance/hosted-singleton/HOST-SELECTOR-PAIR.md#protect-service-for-prepared-selectors)
reassigned one worker within the same WRITE budget. An already-prepared
selector on a disjoint member made progress under a prefix stall. The
same partition reduced active throughput in the matched single-Pool
workload. Treat this as a service isolation result, not a release default
or a guarantee against a shared device stall.

Start with two Pool reservations and a separate control reservation. Back
their sum with actual host capacity before admitting either Pool. Within
each reservation, admit the descriptor and worst-case resident bytes in
one step. Charge overlapping input, scratch, and output for as long as
they coexist. Keep the reservation and charge in the slot; a completion
message cannot choose which reservation to refund. Use fixed reservations
in the first trial. Lending idle credit to data requires a separate design
that cannot strand the lender behind an uninterruptible request.

[HostExecutorLaneBudget.v](../../proofs/local-root/HostExecutorLaneBudget.v)
checks that admission and collection respect the slot and byte limits.
A Pool at its limit cannot consume another Pool's or control's reservation.
Exact completion updates the charged slot without taking another credit.
Only collecting or discarding that exact result returns its credit; stale
results and in-flight work leave the counters unchanged. The model assumes
the service selects an authorized reservation and obtains the refund from
the trusted slot record. It does not prove that the backend drains or that
the scheduling policy submits runnable work promptly.

Separate reservation accounting from physical progress. The two-Pool
carrier trial needs independently serviceable backing queues. Keep the
completion loop runnable while a member is stalled; do not make it wait on
a blocking I/O worker. Verify that Pool B finishes an exact read and that
control can still run while Pool A holds its full reservation, both before
and after A's owner stops. On a shared stalled device, claim bounded memory
and prompt refusal when credit runs out, not bounded data completion time.
On a small host, reserve only as much as the useful concurrency warrants.
On a wide host, make the reservation local to the backing queue rather
than introducing one host-wide lock on every I/O.

Slot and byte reservations do not fund service on a shared backing queue.
The [deferred service budget](deferred-service-budget.md) keeps foreground,
control, and durable drain capacity separate before admitting optional work.

#### Redistribute surplus without lending protected reservations

Keep the fixed reservations as the baseline. If measurements justify
retuning, redistribute only the surplus after funding the carrier buffers,
protected Pool slots, and control capacity. Keep protected and surplus
charges separate, even when both use the same fixed worker pool. Optional
work cannot borrow protected capacity, and one Pool cannot borrow another
Pool's protected reservation. Neither an in-flight provider nor an
uncollected result frees capacity for redistribution, even if its owner
has stopped.

Recompute both dimensions at the existing lane owner on a bounded policy
turn, not on each request. Publish a new pair of surplus limits only if
each still covers its live charges and the sum fits the backed surplus.
Check and install both limits together with admission serialized against
the change. Check the executor incarnation and current limit generation
to reject a delayed resize, including one from before an executor restart.
Do not reset balances or change the reservation named by an existing slot.
If the donor cannot shrink yet, stop issuing new surplus work there and
wait outside the owner for exact collection, then quote again. Keep
protected admission and completion available through the wait. Do not
claim that resizing can make a stalled provider finish.

Use the [marginal payback check](adaptive-marginal-payback.md) before
enabling this policy. On a small host, zero surplus is a valid choice and
keeps the fixed path unchanged. On a wide host, retune within one backed
lane, keeping common media, CPU, and link service limits separate. Compare
against the fixed policy under the same offered read, write, and sync load,
including drain. More admitted jobs are not a win if the same barrier
stalls their completions. No equal-guarantee performance gain follows from
this accounting rule alone.

[HostExecutorLaneBudget.OptionalResize](../../proofs/local-root/HostExecutorLaneBudget.v)
checks that retuning preserves backed limits and leaves protected
reservations and live charges unchanged. For the carrier test, hold the
donor's result after provider release, try a one-slot or one-byte-short
shrink, and complete protected work in the peer. Then collect the exact
result and retry. Repeat with a delayed resize from the previous generation.
No executor policy is enabled by this design.

#### Budget the whole request in each reserved slot

The disposable compact WRITE service uses shared limits and per-Pool
caps, not the fixed reservations above. On the pinned carrier it
starts three host workers for Pool cap two. It charges one job slot
per request and one or two 128 KiB payload grains. Its shared payload
cap is workers plus one grain; its per-Pool cap is Pool slots plus
one grain. A 256 KiB `alpha` write and a 128 KiB `beta` write can
therefore hold two jobs and three grains in one Pool. A second Pool's
128 KiB write fits in the remaining slot and grain. Its 256 KiB
write does not fit, even though a worker is free. The earlier mounted
two-Pool tests exercised narrower contention states. A per-Pool cap
neither reserves payload bytes nor gives a Pool progress ahead of
other contenders for the same free worker.

[HostExecutorWideAdmission.v](../../proofs/local-root/HostExecutorWideAdmission.v)
checks the counterexample and the reservation size needed to cover
maximum-width requests. For the compact fixture, two protected jobs
in one Pool plus one full-width job in a peer require three worker
slots and five payload grains (640 KiB), not four. The proof uses the
fixture's limit of one wide and one narrow job in the first Pool. If
two wide jobs can run there, reserve six grains (768 KiB). Neither
number includes buffers outside the admitted payloads: worker scratch,
prepared input, bytes queued before authentication, descriptors, and
results retained by a mount need their own bounds.

For the first protected trial, fund exact Pool reservations against the
configured host ceiling before accepting the workload. Keep both Pools
on one host WRITE pool and keep READ on its separate pool. For each
promised slot, reserve enough of every resource for the largest request
that slot can accept. Attribute credits to Pool identity, not to the client or live owner process. Owner
turnover does not refund a provider that can still touch those bytes.
Do not lend reserved capacity or add a per-mount fallback in this trial.
Keep the broker's terminal provider charge separate from the owner's
publication and retained-result charges. This does not change who grants
media ranges or selects the Pool root.

Test both reservations with real mounted clients. Hold both bodies in
one Pool. Under the unreserved control, a peer wide write must get
`EAGAIN` before placement, and a peer narrow write must use the last
worker. Under the protected profile, the peer wide write must stage,
select, and return backed by its own credit without releasing either
held body. Swap the Pool roles. Exercise READ and control independently,
then repeat across owner death with a held provider and verify cold live
and retained bytes. Check that the host refuses unfunded promises before
use, and that multiple contenders cannot consume a protected reserve.
Measure idle reserved capacity and tail latency under mixed-width load.
This reservation arithmetic does not prove prompt scheduling, fairness,
or progress on a stalled shared backing device.

| Evidence | Pin |
| --- | --- |
| Compact lane credit checks and two-inode fixture | `5b7860b6c18c049a66f9531113eb2c59c9459807` |
| Protected reservation model | `HostExecutorWideAdmission.v`; six closed results checked by Rocq 9.3 |

#### Charge before staging a broker offer

The protected compact profile bounds admitted WRITE payloads, not the
memory retained by submissions. The owner hashes and copies the request
into a sealed memory file before it connects to the broker. It sends a
112-byte ticket per grain and three file references: member, import
custody, and body. A wide offer sends two tickets but still uses three
references. The socket can retain those references before the broker
receives, authenticates, and charges the job. Busy means the broker did
not place a body; it does not mean the owner avoided the copy or that no
bytes waited in the transport.

| Lifetime on the pinned compact carrier | What the existing limit covers |
| --- | --- |
| Owner receives the FUSE WRITE and makes the offer | Two pending writes and three payload grains per writable fixture mount. The receive loop has a separate fixed buffer of 16 MiB plus 4 KiB per session despite negotiating a lower WRITE width. This is allocated buffer size, not measured resident memory. |
| Before the broker accepts the job | The broker keeps at most 32 accepted handshake sockets and requests a listener backlog of 32. Neither parameter prices the queued file references, their referenced bytes, or the mount's input copy. Do not add them together and report that sum as a byte bound. |
| Broker has admitted the offer | Three WRITE jobs and four payload grains in the default three-worker profile, or five grains in the protected profile. The charge covers provider work until the broker collects its terminal result. Worker scratch is separate: one reusable grain per worker by default and one temporary second grain for a wide transfer; paired-read mode uses two reusable grains per worker instead. |
| Broker has collected body completion | The owner keeps the WRITE reply, placement grant, and import custody through publication. The publisher uses its own one-grain readback buffer. The separate READ path keeps its output file through result collection and can hold a copied grain while it replies. Budget both lifetimes rather than treating body completion as a refund for the mount. |

For the first prepaid trial, reuse the existing reserved job as the
right to stage its body. Before allocating or transferring a payload,
ask the service for a slot using bounded metadata only. Authenticate the
owner and charge the Pool and host for the maximum input, result, and
references that this use can retain. Keep the kernel and mounted receive
buffers and worker scratch in a separately backed fixed allowance. Do not
hold a provider thread or the Pool owner lock while waiting for a slot.
Return Busy without creating the body or issuing a media destination.
The Pool still decides the exact destination and when it is safe to use;
a broker slot gives it no placement or publication authority.

Choose a handoff that enforces the limit before a sender can queue an
unfunded body. A length check after receiving an arbitrary file reference
is insufficient. Compare a bounded slot backed by broker-owned buffers
with a metadata-first grant and a per-use payload channel. The latter
needs an explicit limit on how many unconsumed attachments the channel
can retain. Do not add a per-write round trip to the required path until
measuring its cost; a bounded batch of grants or reusable slots can avoid
that cost without permitting unbounded offers. Do not share writable
buffer access between owner incarnations; a ticket check cannot stop an
old mapping or provider from writing into a recycled slot.

Post only the exact immutable input and original ticket. If submission
could have started provider work, keep it in flight until it drains.
On owner loss or a timeout, stop issuing grants to that incarnation.
Keep the charge until queued references are gone, providers are terminal,
and someone consumes or discards the result. For a grant that never
posted, still prove the attachment channel drained before refunding it.
Do not require new admission credit to collect a result or revoke a
closed use. The owner separately keeps the placement fenced until
provider release and selected recovery allow reuse. READ and WRITE keep
independent lanes and no mount runs work on a fallback executor.

[HostExecutorPrepaidOffer.v](../../proofs/local-root/HostExecutorPrepaidOffer.v)
checks admission before attachment, bounded length, charge lifetime,
stale results, and generation advance in one slot. It assumes the
transport can enforce metadata-only offers and report a drained endpoint.
It assumes the provider reports terminal release and the caller reports
actual consumption or discard. It does not prove a Linux socket or
mapping makes those statements true, or that the system schedules fairly.

Test the prepaid and current carriers with the same mounted workload and
backing. Fill one Pool's slots and show that a refused request creates no
body or transferable reference. Fill the handshake path separately. Hold
one use at grant, attachment, provider execution, and result retention;
kill the submitting owner at each boundary. An eligible peer must still
complete using its own credit. Verify one exact refund after a real drain,
no refund for a stale attempt, and exact cold data after takeover. Count
stage-specific peak bytes, descriptors, copies and wakeups in a diagnostic
run. Compare throughput and per-Pool tails without instrumentation at the
same durability boundary. Reject designs that move the unbounded work
into kernel queues or buy the same bound at an unmeasured foreground cost.

| Evidence | Pin |
| --- | --- |
| Compact submitter, broker and private fixture | `e023d4a7d71e51ecf2cc056247944dfb01deb4cd` |
| Prepaid offer state machine | `HostExecutorPrepaidOffer.v`; eleven closed results checked by Rocq 9.3 |

#### Reserve trusted WRITE offer slots at owner admission

Try a fixed set of grants before each compact owner starts processing
writes. This tests whether the existing sealed-file path can avoid a new
round trip per write. Fund the two-inode leader for two offers and three
payload grains, and the peer for one offer and two grains. The node funds
the entire roster, including idle grants; no Pool lends its reserve. These
numbers cover the trusted fixture body files, not total process or kernel
memory. Budget descriptors, kernel queues, scratch and publication
separately. Do not claim a bound on arbitrary files a privileged process
could send before the broker authenticates it.

Bind the grant to the exact live import record, owner incarnation, Pool
and lane. Before hashing, reserving a destination or allocating a body,
the mount must check out one slot and charge its width. Send only one
packet and one sealed body per use. Validate width and the current grant
at the broker before starting a provider. The broker grants capacity;
the Pool alone grants destinations and selects roots. Keep READ on its
own pool. The trial does not change write acknowledgement, barriers,
or the ordered publisher.

A socket can hold import custody even if no provider has started. In the
local queue probe, the receiver had not read the packet when the sender
died. The queued file reference still blocked a conflicting lock. Closing
the queue released it; receiving first kept the lock until the received
reference was closed. A second probe saw the lock held when `Busy` was
sent before dropping the received files. The private broker patch closes
this offer's received files and service custody before sending `Busy`.
That reply cannot certify drain for a different packet or queue. Neither
probe exercised the mounted Linux broker.

Keep the reservation charged through staging, the queued offer and the
provider. A definitely unsent offer may release its slot after it drops
its local body. A completed offer may reuse the slot after the mount
collects the exact terminal result and knows its transport references
have drained. Keep separate owner credit for placement and publication.
A lost or uncertain terminal reply fences the owner; do not make a
second offer using that slot.

On owner loss, fence the whole Pool reservation against the exact old
grant. Keep its capacity charged until the old producer can no longer
stage input, queued file references are gone, providers are terminal,
and someone has collected or discarded the results and released custody.
An empty worker table says nothing about unread offers. Neither a timeout
nor restarting the broker proves that the old grant is drained. After
proving drain, advance the grant generation before activating a replacement.
A separate per-use generation still identifies each offer within that
grant. The peer Pool keeps its own reservation throughout the handoff.

[HostExecutorOwnerRollover.v](../../proofs/local-root/HostExecutorOwnerRollover.v)
checks the reservation transition and peer isolation. It takes exact
producer, queue, provider and custody evidence as inputs. It does not
establish how a replacement Linux broker recovers or observes that
evidence. The compact import path already checks the predecessor's exact
record under the import-directory lock before replacing it. Qualify how
that check joins the queue and provider drain before treating a new import
record as authority to issue grants.

Compare this path with the earlier broker and the metadata-first grant
on the same mounted workload. Block receive before admission, then kill
the submitting owner; test exact refusal and recovery across broker
restart as well as clean queue discard. Count retained references and
bytes at each cut. Confirm that a refused request either allocates no
body or has dropped the rejected body by its exact refund boundary.
Measure tail latency and throughput at the same durable endpoint. This
trial assumes trusted, cooperating owners and does not qualify generic
peer admission or change the default runtime.

| Evidence | Pin |
| --- | --- |
| Private broker Busy ordering | `95967ea170cb61fe309a7f72e22bfe756da9a432` |
| Local queue probes and pending Linux transport arm | `11b12cd9c18d2ec0d9ba65835bafe1e016ced881` |
| Startup reservation rollover model | `HostExecutorOwnerRollover.v`; eight closed results checked by Rocq 9.3 |

### Linux backend drain probe

Three diagnostic runs on Linux `7.0.0-44-generic` used one `io_uring`
with two read-only loop images. A suspended device-mapper target held the
first direct 4 KiB read. The second queue returned exact bytes and a control
no-op completed, both before and after the stand-in requester was killed.
The probe kept the ring and both buffers. It observed the held read's
completion only after resuming the target, discarded that result, and
reused the same buffer for a different range and tag. All three reads of
that second range returned exact bytes.

Three follow-up runs on the same setup gave each asynchronous cancellation
its own completion tag. Cancellation of the held block read reported
`ENOENT` while the original read was still outstanding. It completed with
exact bytes after the target resumed. A pending Unix socket receive served
as a positive control: the successful cancel completion arrived before the
receive's separate `ECANCELED` completion in all three runs. Both buffers
were reused only after their original request completed, and each reuse
returned exact bytes.

For this single-shot backend, match the original request's completion before
releasing its buffer. Do not treat either a successful cancel result or
`ENOENT` as proof that the original completion has arrived. The
[liburing cancellation guide](https://github.com/axboe/liburing/blob/master/man/io_uring_cancelation.7)
describes the two completions and why their order is not guaranteed.

The images share guest storage; they are not independent physical failure
domains. Neither probe used a mounted Pool owner, enforced lane credits,
or measured performance. Mounted buffer custody, same-mount progress,
and Pool isolation still need carrier tests.

## How to measure and qualify it

- Use a disposable Pool and the exact installed build, kernel, members and
  policies. Compare the same revision with release and debug builds to avoid
  attributing debug work to scheduling. Run the existing uncompressed
  source-tree gate, syncs and manifest checks; also run a separate compressed
  archive to attribute decompression. For copies, separate userspace read/write
  from the observed `copy_file_range` path and use a source that is not the
  bottleneck. Include small files, large sequential, sparse overwrite, cached
  and cold reads, one synchronous stream and 2/4/8 independent clients. Sweep
  CPU workers independently from I/O depth; vary one and two members and
  single/multiple datasets. Repeat and bracket the production candidate with
  same-host references at equivalent durability, including timed xfstests as
  required by the [performance gate](../TEST_SIGNAL_POLICY.md#performance-acceptance).
- Attribute wall time separately to client, FUSE pending/dispatch, queue wait,
  Pool/engine lock wait and hold, CPU transforms, member submit-to-complete,
  flush and receipt readback, publisher and reply. Track throughput, p50/p95/p99,
  per-thread runnable CPU and off-CPU time, in-flight bytes and requests,
  memory peaks, per-member depth/barriers and physical bytes, oldest sync
  frontier and reclaim progress. Reuse the
  [adapter latency and admission counters](../../apps/tidefs-posix-filesystem-adapter-daemon/src/observability.rs)
  where useful. A real gain is overlapping the intended work, improving its
  paired result, and keeping tiny foreground operations and the oldest barrier
  responsive under overload, not simply seeing more cores busy.
- Force one slow member and saturate each bounded queue. Exercise interrupts,
  duplicate/late completions, ENOSPC/refusal without partial mutation, error
  delivery on close and fsync, O_APPEND, overlapping and disjoint writes,
  truncate/hole punch versus reads and writeback, mmap coherency, hard links and
  rename, open-unlinked handles, snapshots, read-only/degraded states, export
  and reopen. Check bytes and metadata both live and after cuts around data
  preparation, receipts, publication and retirement. Owner kill is distinct
  from guest or device power loss. Check the owning formal models before
  changing behavior, including the [close barrier](../../proofs/mount-admission/CloseBarrier.v)
  and [Pool copy publication](../../proofs/local-root/PublishCopies.v); extend
  them where queue ownership, late completion or pin/reuse assumptions are new.
- Do not claim full POSIX or persistence behavior from the profile, a worker
  microbenchmark, or a passing model. The first deliverables should each name
  the specific work that now overlaps and the mounted failure case that
  continues to pass. Within-file close batching, mounted reclaim time bounds,
  physical reuse and tiering remain separate work in the backlog.

### Attribute the writable archive's two read passes

Use the same writable mount and exact oracles after the owner cut.
The [8,192-file archive prefix](../../validation/source-tree-slice/linux-7.0-full-owner-cut-comparison.md#measure-the-two-writable-read-passes)
repeated every payload read at the daemon despite no guest-carrier reads.
The cache admitted and evicted payload in both passes; it was not disabled.
The measured callback windows explain only 1.48 s of the 7.35 s warm byte
pass. A cache improvement that leaves the same FUSE request traffic in
place cannot eliminate the whole observed gap by removing time inside
`READ` alone. The remainder includes client, kernel, scheduling and work
outside the measured callback window. The trace does not divide it.
Do not use these data to justify retaining mutable kernel pages. A change
that does so needs a checked handoff for mutation and invalidation,
including same-size writes, mmap, content replacement, and fresh reopen.

### Test the cost of a serial round trip

The [guest placement comparison](../../validation/source-tree-slice/linux-7.0-full-owner-cut-comparison.md#place-the-client-and-owner-on-guest-cpus)
kept the same writable filesystem and archive verifier. Placing the
verifier and FUSE owner on one guest CPU instead of separate guest CPUs
cut the median warm byte pass from 7.17 s to 3.44 s with no carrier reads
in either case. The same-CPU owner had *more* counted run-queue wait,
not less. The experiment identifies a placement-sensitive cost; it does
not assign the whole difference to runnable wait or identify a single
kernel call. OpenZFS still took 1.27 s. Do not hard-pin the production
owner or count the diagnostic as a product gain. A change to request
traffic still needs the same coherence and error boundaries and a
comparison with production scheduling and concurrent clients.

## Supporting live observation

On December 7, 2026, an existing local extraction on Linux 6.8.0-147 had one
FUSE owner, a mounted root and a mounted child, and a file-backed member. The
running executable matched the retained `2b073f37c54c4a7d8dd28016d96a9bfb08bb4821`
build artifact by SHA-256. It had 48 allowed logical CPUs and no CPU quota in
its cgroup ancestry. In two two-second samples, one of five owner threads used
100% and 99.5% of one CPU (userspace); the other four showed no measurable CPU
use in either window. `tar` was waiting for a FUSE reply when sampled. This was
read-only observation of an existing workload, not a controlled benchmark.

In one six-second userspace profile, 289 of 294 samples on that thread passed
through `plan_pool_wide_placement_with_credit`. The build executed the debug
assertions in `LocalObjectStore::stats`, which walk the live index to check
cached counters. Placement calls the broad stats helper even in the credited
case where it then substitutes append credit. Use a release baseline and, if
needed, separate planner inputs from diagnostic index scans without weakening
validation; do not parallelize a redundant scan. This window does not rank
compression, checksumming or member I/O for other workloads, and no copy run,
release comparison, or live setting change was performed. The FUSE and owner
serialization points exist independently of that debug hotspot.
