# TideFS concurrency: recommendation and acceptance

This concludes the source passes in the [locking audit](locking-audit.md).
**Remove Pool-wide exclusion from ordinary work; keep an ordered Pool
selection frontier for the current format.** Use dataset-scoped admission
and byte-range conflicts inside a fenced owner. Neither adding an interval
table under the current owner mutex nor adding queues in front of it meets
that goal. This is a proposed implementation order, not a feature claim or
approval to change the media format.

## Native and guest boundaries

Source pin `0a5a073cb`. The shared canonical member format is not evidence
that these carriers share a dispatcher or authority protocol.

| Carrier | Actual path and custody | Limit |
| --- | --- | --- |
| Native Linux block, read-only canonical member | [`queue_rq`](../../crates/tidefs-block-kmod/tidefs_block_main.rs) branches on `queue_data.image` before the mutable-device mutex. [Admission](../../crates/tidefs-block-kmod/src/canonical_volume.rs) verifies a selected immutable root and retains the member source and required pages. The read uses checked offsets, request-local scratch, and verified graph bytes in the callback. | This is bounded verified volume read admission, not ordinary dirty-mounted named-volume reads; there is no quorum or write path behind that branch. More hardware queues are not a benchmark. |
| Native Linux block, writable canonical member | The [writable route](../../crates/tidefs-block-kmod/canonical_rw.c) uses one blk-mq queue and ordered workqueue; the callback submits work and the worker owns completion. Writer custody outlives queue work; teardown drains the workqueue. This is a bounded append-only local profile, not the general volume engine. | Existing synchronous write, FUA and flush ordering must survive moving any completion. Use the actual Kbuild route, not a Cargo-side `BlockBackend` fixture, to qualify it. |
| Native Linux VFS, read-only canonical member | The [tested handoff](../../crates/tidefs-kmod-posix-vfs/README.md#canonical-read-only-handoff) selects an exact root over the supplied private file. The native mount pins the backing inode against writes until unmount. | A read-only native handoff does not establish a native writer, shared mounted VFS/ublk engine, or clustered native mount. The broader kernel entry points are not evidence of such a route. |
| Guest vhost-user-blk | [`run`](../../crates/tidefs-guest-block/src/lib.rs) owns one socket and mutable disk export, polls control and kicks, and executes `serve_one` inline. Control is checked between requests; it cannot complete stop while that thread is inside synchronous storage. Read-only holds a selected view; the writable path uses exact root admission and exclusive local member custody. | A negotiated flush rechecks the held root. A lost reply does not roll back a successful publication. [Guest reset and host handback](../../validation/guest-block/README.md) are named histories, not transparent migration, reconnect or hardware DMA fencing. |
| Guest virtiofs | The [worker](../../crates/tidefs-guest-ring/src/bin/virtiofs-worker/linux.rs) accepts an authorized socket and bound RAM window. [Activation](../../crates/tidefs-guest-ring/src/file_activation.rs) builds one `FileExport` over an exact `AttachedNamespace`. [The synchronous turns](../../crates/tidefs-guest-ring/src/lookup_reply.rs) transfer the binding and credits and return stop cursors after the turn; distinct request and forget queues are not parallel filesystem engines. | Keep setup timeout, request completion, queue stop, guest RAM lifetime, and member handback distinct. [Mounted guest histories](../../validation/guest-virtiofs/README.md) qualify named behaviors only. |

`e37b7e40f` adds a completed virtiofs sync/reset and FUSE handback witness,
not an off-thread commit or authority change. For clustered ublk, `04692a48a`
and `50fd18b9f` distinguish a failed pre-receive lookup (refuse that block
and recheck on the next request) from uncertain posted work (drain first).
Neither changes the requirement for a fresh majority. The bounded exact
return retry in `ecf1522ec` and lost-return witness in `abf25b0b2` improve
reconciliation, not the proof needed to return an undrained grant.

## Keep four boundaries separate

1. **Admission and custody.** Identify work by Pool and stable dataset ID,
   plus mount/export incarnation. Acquire the short-lived right to enqueue
   while that incarnation is live. Charge pinned bytes and descriptors and,
   for mutation, reserve placement and publication space. On shortage, wait
   or refuse *before* taking conflict guards. If a later reservation changes,
   release and re-admit, or fail without partial edits. Capacity ownership is
   a reservation, not a lock held during I/O. Stop, completion, final commit
   and recovery must be able to run when new-work credits are exhausted.
2. **Logical conflicts.** Shard by dataset and inode/volume incarnation. Use
   half-open byte intervals for overlapping data operations; expand only to
   the unit the implementation must update atomically, such as a dirty page
   or indivisible read-modify-write record. Append conflicts at EOF, truncate
   affects EOF and the removed tail, and resize takes a volume geometry gate.
   Use parent/name keys plus inode identity for link, unlink and rename;
   order keys by dataset, object identity, and range, or reserve the entire
   set before holding any part. Retain the namespace cycle and lifetime
   checks. Rollback/destroy close one dataset to new work and advance its
   incarnation. Do not equate POSIX advisory locks with these conflicts.
3. **Views and execution.** A read that can linearize on an immutable view
   captures the exact logical generation, authenticated placement and raw
   birth before releasing its guard. If dirty bytes are visible to the
   caller, capture the appropriate dirty overlay or stay on the guarded
   route. Run codec, positional member work, notifications and reply copies
   outside unrelated state mutexes. Publish or discard the completion under
   the correct cache/handle generation. A versioned pin may live until
   completion; a mutex that another completion needs must not. Device
   timeout is not completion. Protect against release, relocation, reset
   and repeated physical address reuse as well as same-file writes.
4. **Commit order.** A ready delta owns its exact dependencies and a
   scope-specific version/sequence. An ordered per-Pool publisher composes
   disjoint deltas against the currently selected predecessor, not against
   entire old catalog images; stale conflicts revalidate or fail. Only ready
   work may occupy the selection lane. If an earlier operation is not ready,
   a later independent operation may pass only when its required frontiers
   exclude that operation. Preserve each file's fsync/datasync and directory
   guarantees, and each volume's flush and preflush/FUA order across queues.
   Release conflict reservations before the caller's durability wait **only
   if** an immutable intent or visible version now carries ordering through
   sync and replay. No new early acknowledgement is proposed.

The cross-boundary wait rule is simple: admit or close under short registry
state; obtain bounded reservations without holding conflict locks; capture
or install the version under its own conflict set; perform only the exact
physical work under its lifetime pin; then publish and reply. A reservation
may transfer to the publisher, but it may not depend on a request slot that
is waiting for it. Never take a frontend or registry mutex from a completion
path while its caller holds that mutex waiting for completion. Keep a Pool
quiescence transition for export, media/custody change, or format surgery.
Even there, close admission with a short transition record and drain off the
registry lock. Do not require ordinary I/O to acquire a Pool-wide read lock
whose waiting writer can gate every dataset.

Reject a Pool-wide `RwLock` as the end state: a queued writer can make all
new readers wait, and taking its write side through member I/O preserves the
original bottleneck. Also reject per-dataset complete root replacement under
the existing format: two concurrent replacements can discard each other's
deltas. Preserve one selector and move work before it. If that selector is
later the measured limit across independent datasets, revisit sharded commit
ordering as a media/recovery design, not as the first lock change.

## Fairness and failure

- **Conflicts:** queue by age among overlapping requests. Once an older
  writer is waiting, newer overlapping readers cannot bypass it indefinitely;
  readers of disjoint ranges remain eligible. Grant a multiple-key operation
  only once it can acquire its entire set. Cancel or expire queued work by
  removing the reservation, not by leaving a ghost blocker. Measure smallest
  and oldest runnable jobs; strict FIFO across disjoint datasets is unnecessary.
- **Shared resources:** reserve credits for control/recall, completion,
  commit and reclaim, all the way through CPU, descriptors, transport, member
  dispatch and free-space accounting. Account in bytes and requests so large
  streaming I/O cannot exhaust every slot. Start with one bounded executor or
  a small worker set; schedule turns among runnable datasets and work classes
  and reserve a bounded service share for reclaim as append credit falls.
  A job parked on pins, a failed device, or quorum cannot consume the last
  slot needed for unrelated work or for the event that would unblock it.
  Queue age must be reported separately from device/peer latency.
- **Unknown outcome:** stop new conflicting work on that authority; preserve
  operation identity, exact operands and outstanding custody until completed,
  reconciled, or fenced. Refuse boundedly where independence cannot be proved.
  One physical device, a required replica, or a selecting receipt may really
  be unavailable. Report what cannot progress instead of promising successful
  completion on a failed dependency. For independent ready work, the acceptance
  condition is completion or an explicit resource refusal, not silence behind
  that failed lane. Reopen chooses exact admissible history, not the newest
  in-memory state. Do not silently downgrade guarantees to meet a latency gate.

## Cluster scope: fence the dataset, not each request over the network

Use one fenced mutation authority per dataset or volume as the initial
**design target**. Under that authority, the same local namespace/byte-range
rules apply. Use the current Pool lease or voter domain until safe scoping is
implemented; a dataset field in an RPC header is not a dataset lease. A
shared raw member cannot accept independent cross-host appends simply because
the datasets differ: its allocation births, placement receipts and Pool root
still share authority. Before splitting writers across nodes, either route
those mutations through one accepting authority with exact epoch checks, or
partition placement and prove how its publication and allocator fences compose.
Preserve the current fail-closed behavior until either is established.

A grant needs the exact pool, dataset, generation/term and holder incarnation.
Apply and publication must reject stale authority, including work delayed
between verify and write. An orderly return proves admitted work, consumers
and provider completions drained. A forced handoff needs a downstream fence
that invalidates retained work before a successor can be acknowledged; no
amount of timer checking at ingress supplies this. Persist or reconcile an
operation's exact outcome across reconnect when the carrier promises that
behavior. Keep clustered ublk's committed grant/replay semantics distinct
from POSIX frontend custody, and keep advisory lock forwarding separate from
ordinary data I/O. Clustered POSIX advisory locks must be wired and tested or
explicitly refused at the advertised boundary.

Later remote range grants are an option only if contention *inside one hot
dataset* remains a demonstrated limit after local parallelism and multiple
datasets can scale. Batch or delegate grants for repeated work instead of a
lease RPC per small I/O. Compare the cost of revocation, exact-epoch reject,
disjoint merge and crash recovery against simpler ownership before adopting
that scheme. Start with a separate bounded control/completion path and safe
read-check cohorts for clustered ublk; do not cache majority authority past
its checked cohort or let a warm read pass on a known minority.

### Recover a managed ublk writer that never admitted a device

The managed `block attach-writer` launcher burns its holder incarnation
before it asks for a direct grant or queues for handoff. If the launcher dies
after the voter commits the grant but before the holder can save a return,
`cluster volume-recover-return` has no proof of drain. Linux device absence or
launcher death is not sufficient: the kernel or an opener can still own an
admitted device.

Before either acquisition request, persist an authenticated no-admission
record under the existing private holder directory, bound to the exact
incarnation and deployment roster. Hold its exclusive file lock through the
launch. Before the managed device path can begin, append a durable one-way
invalidation to that same file. Do not remove the file or restore the original
bytes, even after a clean device return. A torn invalidation refuses recovery
if any extra byte is visible; an error must prevent admission. This sacrifices
recovery by this route even if admission later fails before creating a device.
Do not add an I/O-path write or a second quorum command to ordinary I/O.

`cluster volume-recover-return --unused-ublk --grant N` may use the original
record only under the lock and only for the exact committed writer row, or
replay the exact saved drain. It requests the existing committed recall,
checkpoints the return, and waits for a verified committed receipt. It cannot
reopen the holder or acquire a grant. A missing or changed record
cannot be replaced by an operator assertion; the original non-rollback holder
state and exclusive originating node are trusted. A certificate reissue can
replay the existing saved return without this flag; it cannot start a recall.
Guest, card and native carriers do not use this proof.

On Linux, kill the real managed launcher with the committed acquisition reply
withheld and recover after restarting all voters. Verify that a distinct
managed writer can attach, read the exact earlier content, write and sync new
bytes, and hand back. Also cut after invalidation, reject an active launcher,
wrong binding, damaged state, and minority, and replay a lost return receipt.
This changes the one-time attachment cost, not per-write durability; it does
not replace the equal-durability OpenZFS gate.

### Recover an admitted managed ublk writer after a Linux reboot

Same-boot launcher loss is not a fence. The recovered node might still
have an opener or a retained kernel request even if the device path is
absent. Keep that case refused. A real reboot of the original, exclusive
holder node ends its old kernel and local consumers. Reuse the one-way
admission record: before the managed ublk adapter can allocate a device,
append the exact granted serial and the current Linux boot UUID with an
HMAC bound to the original holder, volume, and roster. Persist the append
on the same locked file before giving the offer to any device code. The
ordinary no-admission record and its recovery remain unchanged. A missing,
short, old-format, or unauthentic append is not reboot evidence. The new
record costs no extra flush per write or per admission.

Use a separate explicit `volume-recover-return --rebooted-ublk --grant N`
option, on that same node with the original protected state and enrolled
identity. Re-read the canonical boot UUID locally, not from an operator
argument. Recover only under the exact record lock, with a different boot
and exact serial. This is not a proof of node identity from a boot UUID:
operator custody must keep the original private directory and credential on
one node without cloning, moving, rollback, nested bind-mounted fake procfs,
or resuming an old kernel or VM snapshot. A lost or inaccessible node, a
same-boot kill, and external guest, card, native or multi-node consumers do
not qualify. Do not recover grants without this recorded evidence.

The reboot ends local admission; it does not decide a request already sent.
Under a fresh majority, commit the exact recall before issuing a saved
return. The voter applies volume writes against the exact *open* grant at
apply, not only ingress. A delayed write ordered before recall remains in
the quorum prefix; one ordered after recall cannot change the volume.
Existing exact results are historical, not another mutation. Never replay
from the holder's old buffers, infer a drain from a lack of new writes, or
use a read-only observation as a commit receipt. Repeat from the exact
saved return after a lost reply. This does not claim that unacknowledged
kernel data survived or repair local filesystem caches after a crash.

Extend the existing writer machine cut: hold a live Linux block opener,
verify acknowledged guard data, and require the reboot-only option to
refuse while still in the original boot. Kill the writer VM, restart all
three voters, show a distinct writer still blocked, and boot the original
writer with its unchanged state. Check same grant, no minority mutation,
wrong serial, saved receipt replay, and a distinct writer's exact old
blocks plus a newly synced successor block. Use the existing machine-cut
refusal as control. If custody, exact quorum recall or the acknowledged
bytes cannot be demonstrated, do not enable this route on that carrier.

### Native block on clustered backing

**Opt-in first route, not a supported attachment.** Keep the native
Linux `blk-mq` disk and its request validation. Send logical operations to
the existing quorum `BlockQueue` under a single holder pin. The service
runs in the holder process; it opens neither a raw member on the holder
nor a second Linux block device. Reuse the same voter journal, applied
member state, receipt lookup and grant return as clustered ublk or guest
block. Do not layer the native driver over ublk or route it through the
managed ublk socket. That would add another disk, cache and teardown
boundary without owning the logical transaction.

At `tidefs/tidefs@2c1b7b8e8`, the [native worker] validates request shape,
handles preflush and completes a stable-on-write request. Its [member
claim] excludes local Linux writers, not another host. The [clustered
queue] owns the grant, allocates the operation identity before submission,
checks reads against the exact committed root, and retains an uncertain
write for reconciliation. Use that queue instead of teaching the driver
to publish to quorum members. Reject direct member submission using a
copied grant: member selector writes, Linux cache hits and outstanding
provider I/O would not all pass through that grant. Moving Raft and TLS
into the kernel would repeat the current authority implementation.

Use a private endpoint whose lifetime pins exactly one disk incarnation.
Bind the device to the authenticated Pool, volume and grant serial before
registering it. Only the trusted holder gets the endpoint; no caller tag
or userspace-provided path establishes authority. Start with one ordered
4 KiB command at a time, one bounded transfer buffer, and a reserved
stop/completion path that stays usable while I/O is parked. The kernel
worker owns one request and completion; the holder queue owns the logical
operation ID and its saved operand. Require exact endpoint incarnation,
command identity, operation kind and result length on every completion.
Never allow fast tag reuse, disconnect, or a late result to satisfy a
request from a different incarnation. After recall closes the gate, only
reconciliation and definite completion cleanup may proceed. Gate the
Linux request's completion as well as dispatch: a response staged before
recall is not permission to copy bytes or report success afterward.
The stop event and the final data copy and completion must serialize in
the kernel. The holder must wait for the kernel's stop confirmation; an
RPC reply or a message sent to the kernel does not prove that the local
gate is closed. Define a finite wait for the caller, but keep the pin if
that wait expires.

The Linux 7.3.8 generic block file operations can use `filemap_read` and
`mmap` without presenting a fresh request to `blk-mq`. A check in
`queue_rq`, a udev rule, or a benchmark that voluntarily uses `O_DIRECT`
therefore cannot qualify a clustered disk. The first candidate must either
use an originating-kernel admission path that rejects buffered I/O and
mappings for this disk, including aliases, or check them at the actual
cache-serving boundary. Start with enforced direct I/O for the experiment.
Explicitly refuse stacking and mounts that introduce independent cached
consumers until those consumers can be accounted for and drained. This is
a first acceptance test, not permission to omit required mounted or
buffered profiles from M5. Native VFS needs its own future hooks at cached
name, page, handle and mapping boundaries; the block result does not
qualify it.

On the pinned kernel, enable a per-disk direct-only bit before publication.
It must not be a sysfs setting, a caller flag, or an option set after
`add_disk`. Reject internal block-device opens in the common open path,
including a whole-device alias, and disable partitions on this disk.
Allow a real file open only with `O_DIRECT`. Revalidate the actual
operation, not just the original open. `F_SETFL`, a passed file and an
in-kernel iterator can all bypass an open-only rule. Initially accept
only a synchronous user iterator for one aligned 4 KiB command. Never
translate a short direct result into cached I/O. Deny `mmap`, both splice
directions, fallocate, raw `uring_cmd`, topology-changing ioctls and
loop use of an inherited descriptor. Limit generic and compat ioctl
access to immutable geometry queries. The upper shape check does not
replace the driver's independent request validation.

A successful file sync must pass through the ordered queue. A generic
block inode sync can report success when the lower queue has no
advertised write cache, or translate unsupported flush to success.
Require a real flush and propagate refusal. Verify the advertised behavior
during attach and recheck it at the originating boundary. Buffer and opener
restrictions apply to the Linux disk, not to userspace applications that
copy bytes out and cache them independently. A malicious kernel module
or replacement running kernel is outside this custody model. The
[direct admission model](../../proofs/cluster-delegation/NativeBlockAdmission.v)
covers modeled routing and its link to completion. The installed Linux
tests still have to establish the actual hook coverage.
Rocq 9.1.1 with Stdlib 9.0.0 compiled and checked the admission and
completion models together. The seven admission theorems are closed.
Manifest SHA-256: `70369b9e0d468b44c3debb06fda8ca1aacbea80acbfa4475bcbe34818dd9479c`.
No Linux hook or clustered disk changed in this model check.

A private Linux 7.3.8 test then exercised a candidate origin gate on the
ordinary **local** native block carrier, without a lower ublk device.
With the gate off, buffered read and mmap worked as before. With it on,
Linux refused buffered opens (including an alternate node), operations
through a duplicated description after clearing `O_DIRECT`, mmap, splice,
fallocate, mutable ioctls, a loop using the passed description, a
device-mapper holder open, and sysfs write-cache disable. It also refused
out-of-range, unaligned and two-block direct reads. The test read and
wrote exact 4 KiB blocks, observed a successful ordered flush in the
actual driver queue, killed QEMU, and read all 2,048 expected blocks on a
fresh native boot without changing the cut member during verification.

The test used matching kernel and module builds from private
`70e07695429c5c610c4082a7db185e595ccfd26a`. Build manifest:
`0242181d3473c4de9d6736c16e63ce586df51d38182a745e9119c8946af5a957`.
Carrier manifest: `b615e0c0cade1b6a382a6d4c9943e15e8449c47886321d6c2a837e0918ed7ea6`.
The patch remains private. This does not test compat or io_uring
entry points, a short-result fault, recall, or clustered authority.
The normal file flush path needs care: Linux can suppress an empty flush
both at bio submission and at blk-mq flush insertion when the queue lacks
write-back cache. A qualified clustered gate cannot accept that no-op as
an ordered-cluster completion.

A successful write requires its exact committed receipt. Flush requires an
ordered, settled queue under a still-open attachment, not an empty kernel
work list. On daemon death or an ambiguous write, stop new dispatch and
completion publication, retain grant custody, and reconcile only the
saved operation. For orderly return, close admission first, settle the
exact operation, drain completion and copy paths, and prove that the
Linux disk, its descriptors and other enrolled consumers can no longer
expose the old view. Only then can the holder request and confirm the
quorum return. A deleted disk, absent PID, timeout, or forced unmount
is not proof of those conditions. A forced transfer still requires an
independent downstream fence; keep the existing refusal without one.

Compare the exact same fixed volume and receipt histories with installed
clustered ublk: write, flush, cold native-to-ublk readback, then ublk-to-native
readback after grant return. Warm a direct read before losing majority and
require the same read to fail; attempts to open buffered, map or stack must
not bypass that check. Hold a completed reply before kernel publication,
recall, and prove that neither it nor its bytes reach the old descriptor
or a replacement request. Hold a Linux opener and separately drop the
holder with a saved operation; neither may clear the committed grant.
Exercise committed-reply loss at the voter, duplicate rejection and a
fresh successor after a checked return. Use independent machines for M5.
The VM tests can reject a design but do not certify downstream fencing.

Count kernel/user crossings, bytes copied, time to stop under a hung
provider and latency through the exact final return. On small hosts one
kernel copy and the holder's bounded buffer should suffice; do not pin
arbitrary caller pages while waiting for quorum. At scale, the sole
writer queue and the committed applied floor serialize this first path.
If the extra hop cannot meet the matched release target, revisit the
transport rather than dropping the majority or cache-serving check.

[native worker]: ../../crates/tidefs-block-kmod/canonical_rw.c
[member claim]: ../../kmod/src/ordinary/member.h
[clustered queue]: ../../crates/tidefs-pool-log/src/write_rpc/block_queue.rs

### Native VFS on clustered backing

**Experimental, not a supported profile.** The installed `5c71cc3ad` CLI
rejected `cluster filesystem-mount --owner kernel`. The newer experimental
mode attaches a private quorum control descriptor to a `tidefs` superblock.
It supports uncached lookup, attributes, reads, rename to an absent name,
and sync on a provisioned flat dataset. It serves neither directory
iteration nor general POSIX mutations. See the [nested VM checks][native VM checks] for handback, loss, minority and staged reply refusal. The ordinary
member-backed path, its `cluster_node_id` and `transport_carrier` strings,
and a separate filesystem over a quorum-backed block volume are not this
attachment. The rest of this section describes the required design and
validation boundaries, not claims that the prototype satisfies them.

[native VM checks]: ../../validation/clustered-filesystem/README.md#clustered-native-vfs-rename-and-stop

Use a separate kernel superblock instance backed by the existing quorum
filesystem service, with the same exclusive dataset grant used by FUSE and
virtiofs. Keep Linux inode, dentry, open-file, iterator and completion rules
in the kmod. A private endpoint transports typed filesystem observations and
edits through the existing authenticated client and `FilesystemQueue`. It
must not carry FUSE requests, ask a helper to serve Linux VFS callbacks, or
access a member locally. The voter remains the only persistent mutation and
receipt authority. The transport process is still required: this would be
a native Linux mount with a userspace quorum transport, not proof of the
full-kernel or daemonless target. Putting a second quorum or TLS stack in the
module would duplicate a correctness boundary without fixing cached VFS
access. Do not select either local storage or FUSE when this attach fails.

Start with an already provisioned flat dataset, a fresh root observation
from the pinned queue, and `lookup`, attributes, directory iteration,
open/read, rename and sync. Use rename of an existing name for the first
persistent operation because the installed quorum service already has an
exact rename decision and replay mechanism. Take the mounted ABI to the
same logical operations as the other carriers, not to the existing
FUSE request numbers or its file handles. No new on-disk format, independent
journal or replacement allocator is needed. The current quorum service does
not implement the full native namespace: remaining edits must extend that
shared service and its checked codec, not add a native-only replay path.

* **Attach:** A private control fd binds one committed grant, Pool, dataset,
  holder incarnation, first verified view and local mount incarnation before
  `get_tree` can publish the superblock. The transport is trusted to carry
  authenticated queue results, but a pathname, mount-option string or integer
  reported by another client is not authority. Kernel references, not an fd
  number in an ioctl argument, hold endpoint identity. A failed or interrupted
  mount cannot return custody just because no mountpoint appeared.
* **Observe and edit:** Admit one ordered request at a time with fixed sized
  metadata and bounded value/data buffers; size the bound from the existing
  filesystem codec, including the largest admitted flat directory. A sleeping
  request must not hold locks needed by stop or final `put_super`. Bind a
  response to its endpoint, mount incarnation, request sequence and expected
  result kind/length. Use queue-verified root observations and the existing edit
  identity and receipt lookup. A Linux request sequence is not an edit ID.
  Reply only after verified quorum commit for edits; on an uncertain edit, do
  not translate lost transport into a definite abort or create a fresh edit ID.
* **Serve Linux:** Start with zero reusable data/attribute authority. Revalidate
  positive and negative dentries on sleepable pathwalk; return `-ECHILD` from
  the RCU path when fresh validation may sleep. Do not admit generic page-cache
  reads, readahead, mmap, splice/copy or surviving detached inode data through
  an unverified shortcut. Use kernel-held object identity on open descriptors,
  never re-resolve them by current name. Gate directory iteration (including a
  held cursor), lookup including a warm negative and inode reads after recall.
  Before adding cached or mapped data, account for every cache-serving path
  and drain/invalidate before return. Unsupported operations in the first
  experiment are explicit refusals, not exemptions from the release profile.
* **Stop and return:** Serialize stop against the last Linux-visible result,
  not just the transport submission. A staged reply after stop may settle the
  one exact pending operation but cannot publish data, names or success to
  Linux, or complete another mount's request. Stop must wake a parked wait
  even if the transport process disappears. Before the holder asks for return,
  require kernel drain (including handles and provider completions) and a
  definite quorum outcome for the saved edit. Deadline or missing evidence
  retains custody. An unconfirmed holder cut admits no replacement; a successor
  requires authenticated return or the existing independent fence protocol.

Extend the existing filesystem attachment and native block completion models
with a mount incarnation and a Linux observation publication step. Check that
late completion cannot mutate any mounted namespace or user buffer, that drain
cannot retire a live consumer or unresolved edit, and that replay binds to the
old logical operation even when a Linux call received failure. A proof of this
abstract gate alone does not establish that the C shim covers all kernel paths.

**Reject the design if the mounted gate cannot enforce stop.** On the exact
installed kernel and module, provision once through the quorum service and
verify the mount type is the TideFS kmod, with no FUSE or lower ublk attachment.
Keep warm positive and negative dentries plus a held descriptor; rename and
sync; then hold an authenticated reply before the kmod publishes it and stop
the holder. Check the old call receives no stale success, a replacement is
refused without a return or fence, and the next admitted holder sees exactly
one committed rename, unchanged bytes and correct grant history. Separately
warm the same observations and isolate a minority: a warm cached name,
attribute, directory entry or data read must not pass without fresh authority.
Use matched FUSE semantics for the cross-carrier comparison and independent
machines for acceptance; the nested-VM version is only a design rejection gate.

Measure the endpoint crossings, copied bytes, quorum round trips per ordinary
lookup/read/rename sequence, and the bound on stop while a transport waits.
A small host must not pin an unbounded page list or wait for a worker slot to
stop. Different datasets may progress independently where the existing voter
placement/root authority permits it; an active dataset initially serializes
one request and its applied floor. If pathwalk cannot validate every relevant
return, add the necessary origin hooks or revisit the design. If the measured
latency misses the matched gate, try bounded verified cohorts rather than
silent attribute/cache TTLs or weakening quorum. Neither the first rename nor
an improved timing qualifies the full M5 interface matrix.

### Publish clustered native directory entries at the syscall boundary

The pinned Linux 7.3.8 `fs/readdir.c` does not give a module a safe
publication boundary through `iterate_shared` alone. `filldir64` can
fault while writing the current record and the preceding record's
cookie. The syscall then writes the final cookie after `iterate_dir`
returns. Wrapping `dir_emit` in the endpoint mutex would block STOP on
userspace page faults and would still leave the final cookie outside
the gate. Prefaulting alone does not pin the mapping. `fault_in_writeable`
also writes bytes; using it for preparation would clobber the caller's
buffer even when STOP wins. The original implementation therefore refused with
`EOPNOTSUPP`; that refusal was not a successful empty listing.

Use the clustered FUSE cursor as the semantic reference. The flat root
captures one authenticated view per open directory description. The
capture supplies stable names, inode numbers and cookies across a
concurrent rename; it supplies no permission to answer. Each `getdents`
request, including EOF and an explicit seek followed by a read, must still
obtain a current majority and publish against the exact live mount. A new
open after the rename captures the renamed entry. Do not select an arbitrary
new view mid-stream, retest against the current pathname, or let a cached
capture keep a revoked grant readable.

Prototype a narrow opt-in in the **matching packaged Linux kernel** for
64-bit `getdents64`. Keep the ordinary fd-position serialization, inode
lock, LSM, fsnotify and atime path. The kernel syscall owns the record
layout, available byte count and cookie convention; the module must not
reverse-engineer an opaque actor or use `container_of` to find its buffer.
Pass only a bounded kernel-owned batch to a syscall-owned prepared output
operation. The kernel packs complete records (including the final cookie)
into that batch. Before committing, make only the actual destination
range writable with a **non-destructive** preparatory operation outside the
endpoint gate. A concurrent remap may still race: do one bounded nofault
copy under the gate, report `EFAULT` if it is incomplete, and advance no
cookie on failure. As with other faulting Linux user copies the failing
buffer may be partially written while the gate is open. If STOP wins, no
user bytes, cookie progress or EOF success may be published. `getdents64`
must not perform a second final-cookie write after this operation. Do
not add a generic late finishing callback for legacy or kernel-only
actors. Leave those unsupported on this experimental mount unless their
complete copy and offset semantics are implemented and tested explicitly.

Use at most one Names-frame capture per admitted open and one prepared
output batch per active syscall. Bound both retained captures across a
mount and total memory across mounts; account for allocation rounding and
names, not just row count. The work within the gate must be bounded by
bytes touched, with no allocation, fault or network progress necessary.
Do not wait for destination faults during STOP; a blocked thread still
owns a live descriptor and prevents drain even if STOP has closed the
endpoint. Copies, transport crossings and majority rounds should be
measured separately from CPU packing. Batch records at one fresh
confirmation per syscall; one new confirmation per name is not the
intended fast path. Do not infer the all-filesystem performance gate
from the existing bounded workload or the clustered FUSE timing.

Reject the design if short buffers skip a record, a saved cookie resumes
at a different row, or minority/recall changes the buffer or cursor. On
pinned Linux compare FUSE and native on the same rename, per-record small
buffers, expired/stopped output, EOF, seek, cold voter restart and exact
successor readback. Additionally test a demand-zero/COW destination, a page
boundary and a destination stalled before commit: the stalled fault must
not block the real recall from closing publication, and resolving it must
not leak the old capture or advance its cookie. Use `FilesystemMount.v`
for authority over a retained capture and `NativeFilesystemPublication.v`
for stop ordering. Extend the model to include prepared bytes, the last
cookie and failed copy before enabling the ABI. The matching packaged kernel now opts in this carrier, and the mounted
checks are in [clustered-filesystem validation](../../validation/clustered-filesystem/README.md#clustered-native-vfs-rename-and-stop).
Neither the model nor the bounded VM cases establish correspondence for
all Linux paths or qualify same-contract performance.

## Earliest safe work, in order

| Slice | Exact pass/fail boundary | Deliberately unchanged |
| --- | --- | --- |
| 1. Independent cold selection and read | In `validation/local-read-progress`, open an eligible file on an attached `noatime` child before the cut, but request a cold nonzero range that cannot use the one-shot parked first-read plan. Hold an unrelated root writer's actual member barrier. The child read must complete with exact bytes before that barrier is released. Check both stall orders, same-inode rewrite, cancellation, and a reclaim/rotation attempt while pinned. | Single plain raw member first, existing FUSE fallback for other shapes; no new writer, no new media records, no early ack. This targets a wait not already covered by the parked-first-read fix. Explicitly coordinate with the existing mounted read-progress owner. |
| 2. Dataset/range admission and staged local writes | On ordinary FUSE and named ublk, demonstrate disjoint work prepares while another dataset's barrier is held; exact overlapping results, older-writer progress, and no lost dirty edit on ENOSPC. Hold a ready reclaim or control turn under continuous load and check admission separately from device time. | One durable selecting Pool frontier and existing mirror receipt verification. Add real frontend execution only when reply lifetime and ordering are checked. Increasing kernel tags alone does not count. |
| 3. Clustered POSIX and canonical ublk | Two mounted peers prove unrelated data/control progress under a held apply, exact overlapping conflicts, no stale apply during custody transfer, and correct same-incarnation retry or explicit failure. Managed block tests must preserve warm and cold refusal after majority loss, exact write receipt recovery, and withheld handoff with an unresolved provider or opener. | No forced handoff on timeout; no new remote range grant until downstream fencing is proved. Native/guest results are not substitutes for these carriers. |

The first slice is deliberately bounded by the current detached-read shape:
one read lease per member, up to 1 MiB of file data and 2 MiB of planned
payload and receipts. Bound any added version index and retained physical
bytes separately; do not silently make them proportional to history. Preserve
the other shapes' existing fallback and exercise the new route before adding
worker count. The first success metric is completion before the held barrier
is released, not a percent improvement on a warm throughput test.

Use [existing models](../../proofs/local-root/LeasedRawRead.v) for leased raw reads, held
Pool views, dirty volume maps, receipt selection, and retirement; extend them
rather than creating unrelated proof islands. Before a behavior change,
check the production transition and failure branches for: conflict ordering
and no lost wakeup, complete admission/release accounting, exact view and
birth lifetime, scope-correct fsync/FLUSH, no stale mutation, exact replay and
no double apply. Use a separate liveness property with explicit finite-work,
nonfailed-resource and fair-service assumptions. Model crash at every durable
boundary used by the changed route and compare the affected implementation to
that transition. For cluster custody use the [delegation models](../../proofs/cluster-delegation/README.md)
and test the actual carrier on a lost reply, failed drain, or held apply. A
proof here does not verify a storage device, kernel, or network provider.

Roll out the narrow compatible branch first. The trigger to withdraw it is
stale data, an acknowledgement the recovered root cannot explain, early reuse,
loss of the control/reclaim service share, or a repeatable small-host regression
without the expected independence. Use the existing guarded path for unchanged
shapes. If state is already uncertain, require quiescence/reopen; do not attempt
a live fallback that retries or runs the same mutation twice.

For standalone FLUSH on a complete raw mirror, pin both member
windows under the owner, then read each predecessor root and its touched
descendants without it. Each map can use up to ten descendants for two
paths, or eight for wider walks. A ready pair still needs the same joint
write and receipt budget before selecting. A cold pair on a raw singleton
or complete mirror can first fund a receipt reservation on every member.
Reprice the joint checkpoint after verifying the marker; fence both callers
if the marker outcome is uncertain. Select each child only from verified
parent bytes. At each node the two mirror receipt copies must agree, and both payloads
must match the digest in the committed graph. Recheck both physical births
under the selecting owner. If a pin or verification fails, use the existing
mirror reader, including its healthy-copy fallback. The ready slot or serial
preparation permit still funds the private pack; a pin grants no scratch
credit. Keep incomplete rosters and larger walks on the guarded path. There
is no new worker or selector. While the pins are held, neither member can
reuse a pinned window, and append credit remains subject to the same checks.
Mounted ublk uses the same verifier under its existing preparation credit.
It can read up to ten descendants for two paths, matching the mounted
singleton limit. Three or more paths still share an eight-descendant
limit. Test that an unrelated FUSE file can sync during a held bottom map
read, and that a wider walk falls back to the guarded path.

For a clean standalone mirror read of at most 64 KiB, use the same
two-copy verifier for the committed map and up to two leaves. Drop both
pins before rejoining checkpoint admission. Under the owner, check the
selected volume root and the physical births of both copies at every
node before reading payloads. If either path refuses, discard both and
retry from the map under the owner. Mounted ublk uses the same verifier
for clean reads of up to 64 KiB across up to two leaves, through up to
five levels below the root. It drops both pins before taking the mounted
owner again. A clean mounted singleton read of up to 64 KiB can
verify up to two adjacent leaves through the same five levels with one
pin. Revalidate each observed birth before using data or absence. Mounted
and standalone mirror allocation pairs use the same verifier outside the
owner, including verified outer holes and at most one interior hole block.
Keep wider gaps and unsupported allocations on the guarded path.

If a clean mirror range fits inside one plain allocation of at most
64 KiB, the owner pins the exact current receipt and allocation slots on
both members without reading media. Outside the lock, require both
receipts to agree and match the allocation binding. Keep only the first
target's pin and verify the entire allocation before copying the slice.
On refusal, drop all pins and retry through the ordinary guarded reader,
which may select the peer. Mounted and standalone reads of up to 64 KiB
can also include adjacent holes within one leaf or across two checked leaves when
exactly one plain span intersects the range. Add the zero padding only
after verifying the whole allocation. A clean range of up to 64 KiB
can also read two distinct plain allocations in one leaf or one
in each of two adjacent leaves. Verified outer holes can pad the request;
keep the interior gap to one block. The same two member leases cover both
bindings; verify both receipt pairs and both whole allocations before
returning any slices or zeros. Keep packed reads and other shapes guarded.

For a clean, positioned FUSE overwrite on a complete raw mirror, verify
both copies of a bounded predecessor manifest outside the owner. Check
both receipts again after the payloads. Release both pins before
admission and recheck the selected dataset, inode version and physical
births before using the layout. A clean positioned write extending EOF
may use the same verifier if it starts in the existing short tail and
touches at most its immediate successor, with or without a gap. Recheck that bound against clean live EOF
and the stored grain before using the layout. A buffered positioned write of 4–128 KiB
can use the same verifier at unchanged EOF if it overlaps the only dirty
extent and their union fits in at most two adjacent chunks. Recheck the
live overlap and bound against the stored grain after reading. Dirty
admission and durable publication
stay on their existing paths. A clean `O_APPEND` of 4–128 KiB at an
aligned EOF can use the same manifest verifier. From a partial tail,
the append may touch that chunk and at most one new chunk. The retained
layout does not reserve an offset. After dropping the pins, recheck the
clean inode, exact layout and span using its stored grain, then select
live EOF and admit space under the owner. A buffered append can borrow
its committed manifest if the buffer is one contiguous extent shorter
than one chunk from an aligned base EOF. The new suffix may span the
rest of that chunk and at most one more. Recheck the base and geometry
after the read; never carry dirty bytes, space credit, or an append
offset across the unlock. A clean whole-chunk hole punch or in-bounds
keep-size zero range can verify the same mirror manifest off-lock without
fetching boundary data. Punch may clip to live EOF to cover a whole short
tail. Recheck the live inode and whole-chunk geometry in the stored layout.
For up to two materialized plain boundary chunks, verify both copies and
receipts outside the owner. Reuse the edges only if all required rows
verify and their births and geometry still match the live manifest. If
one of two partial boundaries is a hole, the live manifest must prove
its absence before reuse of the other boundary. An edit with no data
boundary or a zero range extending past EOF stays guarded. Clean sparse
seeks can use the same strict mirror manifest verifier. The query still
checks the selected inode and manifest births under the owner and derives
the offsets from the live size and data ranges. Dirty inodes stay guarded.
Warm clean shrink to a nonzero EOF can verify the mirror manifest outside
the owner. Reuse requires current authenticated allocation rows and both
live manifest births. For a partial shrink into a plain materialized
chunk, also verify both copies of that chunk off-lock and recheck both
births before using the shortened prefix. Cold, buffered, growth and
zero-truncate paths remain guarded.

For mirrored FUSE sync, a bounded dirty image that covers each touched
chunk without changing EOF can use the same detached manifest verifier.
With unchanged EOF, one dirty extent within one stored plain chunk or
across two adjacent chunks can verify its predecessors off-lock. Each
chunk is at most 128 KiB. For stored data, both copies and both receipt
observations must match the exact manifest row. A crossing edit may use
one hole proven by that manifest, never a failed payload read. Discard
the entire preparation if either side refuses. Before materializing,
recheck the dirty image, the manifest, and each chunk birth or hole.
A contiguous suffix at committed EOF may also borrow the stored short
tail if the suffix fits in that chunk and at most one new chunk. Only
the stored tail needs an old seed; the suffix supplies the new chunk.
The same receipt, dirty image, and physical birth checks apply. Other
partial edits stay guarded.
Fsync still waits for the existing publication and barrier.

Before a bounded mounted or standalone edit, verify both copies of the committed map
paths and their leaves. The existing limit is two paths and five levels
below the root. Drop the pins before staging, then recheck the selected
volume and both copies of every observed node under the owner. If any
observation fails or changes, recapture all fresh leaves under the lock. A
bounded two-leaf recapture reads its shared prefix once from the current
root; it does not reuse any bytes from the failed detached observation.
The verified bytes do not grant capacity or permission to publish.
Mounted local writes, discard and zeroout use the same two-leaf bound
as standalone, up to 1 MiB. Clustered admission and the existing space
and FLUSH rules do not change. Standalone edits also drop both pins
before waiting to rejoin checkpoint admission. The reserved checkpoint
retry remains singleton-only. An already observed singleton hole within
a verified one- or two-leaf map plan can finish during drain. Recheck
the import, root, and all observed physical births from memory, and
require absence across the entire range. Populated or stale observations
still wait for ordinary admission; the hole starts no new member I/O. Decide
whether admission is closed under the owner, so a turn reserved after the
map read cannot make a current hole wait for a media stage it does not need.
A new clean local standalone FLUSH waits without the owner for the
entire reserved turn, including while read pins drain. A FLUSH already
admitted keeps its real barrier and receipt checks. The writer still
uses the same deadline; withdrawal also wakes waiting FLUSHes.
A Store-classified transfer error may trigger one fresh checkpoint plan
before that deadline, only if the owner remains unfenced. The original
unstaged edit gets one admission only if the checkpoint succeeded and the
turn is still live. The deadline does not cancel member I/O once the
checkpoint starts. If it settles after expiry, keep the resulting
inventory and return the original space refusal without staging the edit.
A transfer or publication failure still returns its own error. The ordinary local foreground retirement pass can
also replan once after the same class of error, while still unfenced
and before staging the edit. The idle and clustered rules are separate.

On a raw singleton, the idle worker can pin the next small inline
superblock and manifest and verify them outside the Pool owner, for the
primary or a writable attached filesystem. After releasing the pin,
recheck access, the exact cursor, the selected generation and both
physical births. If the owner is busy when verification finishes, the
worker keeps one verified result without keeping the pin or waiting for
the lock. It performs the same checks on the next owner turn. A detached
or replaced child cannot adopt its old walk. The read grants no deletion
authority. Mirror and pressure reclaim still
verify under the owner.

Once the singleton idle worker finishes its last protection walk, it can
use the remaining visit budget for one small, strict reclaim handoff
without yielding the owner to a queued foreground writer. A due
checkpoint keeps its place. Incomplete walks still yield, and a member
call can outlast the planning window. This does not reserve the worker's
initial entry under sustained load.

In Linux ublk, hold a real predecessor read after the pair has formed.
A third export must complete a clean FLUSH before that read returns. Both
pair requests must wait for one selecting generation and reopen byte-exact.
Check flat maps and a two-path edit in a five-level map, plus a short peer
read and selector faults. A shorter lock hold alone does not establish a
throughput gain.

Mounted ublk can pack bounded dirty leaves under its existing preparation
credit before waiting for a committed map. The exclusive export owns the
same dirty image throughout. Complete the map with the existing detached
verification or guarded capture; a private pack does not grant capacity or
select a Pool root. Preserve the final predecessor, credit and barrier checks.

### Admit a repeated volume read during a file operation

On `bb34de897`, [the first owner acquisition](../../validation/local-volume-snapshot-identity/README.md#where-the-busy-reader-waits)
accounted for nearly all the time in 747 slow mounted reads. Moving more
payload work outside the second acquisition cannot address that wait.
Keeping a verified page in the block adapter could hide damage. Keeping
raw pins between requests could stop the very inventory that let the file
finish. Instead, test one parked **plan**, not data, per imported Pool.

1. **Runtime:** Start from a successful clean mounted mirror read. Keep
   the export incarnation, selected volume root, range, authenticated path
   through one leaf and one plain allocation of at most 64 KiB. Park both
   member leases. Do not retain decoded payloads. A different request or
   a dirty leaf takes the ordinary route. The exclusive export and logical
   read pin must outlive the request.
2. **Mounted owner:** Before a file-only operation, check the selected
   volume root, complete local mirror, exact current births and checksums
   against the parked plan. Never grant a clustered, pending or fenced
   owner this shortcut. Admit only during that operation. Close before
   servicing the checkpoint, on error and on unwind. Do not wait for
   media under the slot lock. A file operation cannot edit the volume.
3. **Pool and Store:** Take the plan and pin both saved raw generations
   together with admission. A failed second pin must release the first.
   Reread the selected path on both members, both allocation receipts
   and the whole preferred allocation. Use the same verifiers as a cold
   read. A refusal drops both pins before the ordinary guarded fallback,
   including peer selection. A successful read can linearize at admission.
   Closing stops new requests, not the physical protection of accepted
   I/O. Only unpinned plans can be parked again. Reopen starts empty.

[FileTurnRead](../../proofs/local-root/DirtyVolumeMap.v) checks admission,
partial pin failure, closure and completion. A verified plan can serve
again in the same file turn. If that turn closed during the read, park
it until the owner checks it again. The model assumes correct graph
identity, verification and [physical pin protection](../../proofs/local-root/LeasedRawRead.v).

This trades one bounded path check per eligible file turn for avoiding a
Pool wait on repeated reads. It neither changes placement nor saves the
media reads. Reuse existing plan storage and member handles. On small
machines bound retained descriptors and memory independently of request
count. On wide machines distinct readers can evict each other. Do not
multiply slots by exports or sites without a demonstrated benefit and
credit for every retained plan. Checkpoint pressure, no locality or a
busy slot must still permit the ordinary reader to make progress.

Reject the trial if a repeated eligible read cannot finish while an
unrelated file operation holds the owner, if stale or damaged data passes,
or if a parked plan prevents inventory installation. Repeat `mirror-busy`
on the same Linux FUSE and ublk stack. The late median must fall below the
10 ms inter-request pause without losing file syncs, delayed FLUSH, clean
export or cold recovery. Track stalls separately: a faster reader issues
more requests, so pooled percentiles can hide missed turns. Compare file
completion and total work as well. This is a rejection test for the owner
handoff, not the OpenZFS comparison or a fix for the quadratic file scan.

### Recheck a parked plan between file operations

A diagnostic build of `21df738cd` timed each owner acquisition in the
mounted read arm and logged the slot state on a miss. In `mirror-busy`,
46,976 direct reads passed. Of 71 backend calls taking at least 100 ms,
63 saw a parked plan, five a busy slot, two a pin refusal and one an
empty slot. Together they spent 25.591 s on the first owner acquisition
and 7.874 s on later acquisitions out of 33.489 s. None of the slow
calls completed through the offered plan. The file, FLUSH, export and
cold checks passed. This diagnostic separates waits, not CPU costs.

A parked plan is not permission to read. A reader that gets the owner
between operations can perform the same live checks itself and pin both
members **before** releasing the owner. Close this one-request admission
immediately. A file operation that starts during verification cannot
inherit it. Finish outside both locks, using the existing path, receipt,
payload and fallback checks. Never wait for the owner with the slot locked.
If the file operation offered the plan first, take that offer instead.
A miss must not keep retrying and starve an inventory or another export.

This trades a bounded index check under the owner for a second owner
acquisition after reading the map. No extra pinned bytes, handles or
queues. Cold and unrelated requests keep the normal map walk. Do not
cache recovered bytes, poll until an offer arrives, or assume an
unchanged export protects physical locations. The same import-local
limit applies on small hosts and across many attached exports. There is
no change to placement, recovery, remote authority or on-media state.

Reject if the reader holds the owner across member I/O, if a second
request can use an expired admission, or if damage or relocation no
longer causes refusal. Repeat the Linux `mirror-busy` gate above. Require
less aggregate time in late ≥100 ms reads than the 33.941 s diagnostic
and 52.580 s integrated run. Retain the file, inventory, FLUSH and cold
checks. Monitor total time separately: this cannot remove the file sync
work [measured with fixed read counts](../../validation/local-volume-snapshot-identity/README.md#hold-the-number-of-reads-constant).

### Wake a blocked reader when the file owner offers a plan

[One owner acquisition still missed the stall target](../../validation/local-volume-snapshot-identity/README.md#recheck-the-plan-between-file-operations).
In a diagnostic build of `1d83e9a2b`, count new offers from the first
slot check until the reader acquires the owner. In `mirror-busy` 35 of
53 waits of at least 100 ms overlapped a new offer. These waits took
20.392 s of 28.214 s. For the 32 that saw a parked plan, the last offer
arrived 110–418 ms after the check. A brief spin cannot reliably bridge
that gap. An offer may expire before the reader runs. These times are
not predicted savings.

**Wait for either event, once.** Keep one waiter alongside the one plan
per import. Runtime can register a matching clean reader under the slot
lock, release that lock and try the mounted owner without blocking. If
busy, sleep only while still armed and parked. The condition wait releases
the slot lock. Signal under that same lock on a new offer or **after**
unlocking the mounted owner. Remember a signal that precedes the wait.
Retire the registration on every exit. A wake is not admission. Recheck
the live offer, request and pins. On no offer, contention or timeout,
use the normal owner path. Never wait again on that request. Leave the
checkpoint cutoff and verification unchanged.

[FileTurnRead](../../proofs/local-root/DirtyVolumeMap.v) checks the early
signal and closed-offer cases. Scheduling and mutex progress remain host
assumptions. Bound the extra wait at 500 ms even if notification fails.
Use a condition variable and one state word, not a thread or queue.
The uncontended owner pays a flag check on release. Many contenders can
share a hot cache line, but only one can register. No extra pins, retained
payload, placement decision or recovery state. A cold read need not wait
for an offer.

Test both orders, release without an offer, a withdrawn offer, and a
second contender. Reject if a reader can use stale permission or miss
an available offer while the writer holds the owner through the test.
Repeat `mirror-busy` with the same file, inventory, FLUSH and cold checks.
Require less than 33.941 s in late calls of at least 100 ms. If that still
fails, revisit the file operation's owner scope rather than extending the
wait. Report total cost separately. This cannot establish equal-durability
OpenZFS performance.

### Standalone FLUSH: do not join an unfinished pack

The ready slot bounds one leader and one follower. At owner admission
an offered follower may publish with the leader after the existing live
checks. A follower still packing is not a dependency: the leader can
publish serially from the current root without waiting for it. Keep the
slot charged until that private pack ends, even if the leader finishes
first, so repeated arrivals cannot accumulate speculative work. The
follower then takes the ordinary serial path, retaining its original
export, dirty state and reply. A member sync or uncertain publication
still fences or delays any request that depends on it. Two serial
publications cost an extra barrier compared with a ready pair; do not
pay it once the follower has offered. The Linux probe must hold only the
follower pack after releasing the prior member sync, prove the leader
selects and replies before release, and check every volume after reopen.

If no follower joined and no private follower pack is draining, a lone
standalone FLUSH that can pin its predecessor may transfer its scratch
charge to the existing serial permit before releasing the Pool lock.
The permit must be available immediately; otherwise keep the ready slot.
Later requests can form one pair without increasing peak scratch or pin
counts. This changes neither shared member sync nor recovery authority.
Hold the lone mirror predecessor and a later guard's member sync, then
require two ready arrivals to select together during the first hold.

## Matched performance judgment

| Compare against | What its sources establish | What TideFS must match before claiming a win |
| --- | --- | --- |
| OpenZFS 2.3.4 filesystem and Linux zvol | The [Linux filesystem locking notes](https://github.com/openzfs/zfs/blob/zfs-2.3.4/module/os/linux/zfs/zfs_vnops_os.c#L72-L120) separate range locks, transaction assignment and log commit; held ZPL locks require nonblocking assignment. [Zvol write](https://github.com/openzfs/zfs/blob/zfs-2.3.4/module/os/linux/zfs/zvol_os.c#L267-L305) can wait on transaction assignment inside a range, then drops it before synchronous log commit. [TXG](https://github.com/openzfs/zfs/blob/zfs-2.3.4/module/zfs/txg.c) has open, quiescing and syncing work. | FUSE versus filesystem for namespace and file durability, named ublk versus zvol for durable block I/O. Match sync points, bytes/replay, media topology, sized working set, queue depth, cache state, checksums and compression; report the actual block sizes and whether VFS or kernel dispatch changes the claim. |
| Ceph Squid CephFS | [Inode capabilities](https://docs.ceph.com/en/squid/cephfs/mdcache/) separate metadata arbitration from client access to data objects. The [epoch barrier](https://docs.ceph.com/en/squid/cephfs/eviction/#background-blocklisting-and-osd-epoch-barrier) prevents reassignment from racing an evicted client's access. | Compare multiple clients at the same coherence and fsync/failover guarantees. Keep the network hop and server-side placement in the measurement; record cache warmup, recall, progress during a held client and failure behavior. |
| Ceph Squid RBD | [Image exclusive lock](https://docs.ceph.com/en/squid/rbd/rbd-exclusive-locks/) orders holder transitions; a forced break waits for storage-side blocklisting. [Data placement](https://docs.ceph.com/en/squid/architecture/#calculating-pg-ids) distributes objects among placement groups. | Compare clustered ublk against one and many images, same writer custody, replicas/failure domains, acknowledged durability, fresh-read contract and settings. If a Ceph configuration does not promise the same minority or cached-read behavior, show it separately rather than hiding the mismatch in throughput. |

Do not treat prior results as a current scorecard. For example, the
[single-member ublk baseline](pool-writeback-and-reuse.md#ordinary-single-member-checkpoint-publication)
recorded 92.1–93.1 durable 4 KiB operations/s against 560.3–572.1 on OpenZFS
before later barrier reductions. The warm shared-volume gap in the
[backlog](../PRODUCT_BACKLOG.md#shared-pool-read-cost) had no timed member
reads and cannot be blamed on media. These are different bottlenecks and
both need a current matched rerun before claiming faster service.
The opportunities are less repeated map and receipt work, batched verified
member work, and less contention between independent datasets. A new cohort
or lock is worthwhile only if it reduces measured work or tail wait at the
same durability and fencing; it is not an advantage merely because it moves
work to recovery or adds more runnable threads.

Keep a software-only small-host row and a scale row with disjoint datasets,
ranges, queues and nodes. Report throughput **at an agreed tail-latency
budget**, not just peak IOPS; include p50/p95/p99, oldest runnable age,
completion versus refusal, CPU, peak retained bytes, member and network
work, and recovery time. Separate cold versus warm and same-range versus
independent traffic. Set the workload and regression tolerance before running
comparisons. The held-barrier cut is a causal gate, not a benchmark. Existing
TideFS timings include substantial gaps; this audit ran no new performance or
carrier campaign and makes no parity claim.
