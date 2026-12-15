# Publishing a guest lookup with one reference

`ReadOnlyFileExport` resolves a root-level name in a locked, read-only canonical
TideFS dataset. It uses one ordinary split ring for `LOOKUP` and the same
attachment's high-priority ring for `FORGET`. Only the configured guest UID/GID
pair can look up a name. The pair is an export policy, not host authentication.

The local member returns `ENOENT` only after verifying the names table. A hit also verifies the inode table; a failed check returns `EIO` without granting a reference.

A successful lookup reserves one reference before writing the 128-byte entry,
then the 16-byte FUSE header, used element and release index. At the limit for distinct inodes, a repeat lookup can still grant a reference
on an existing row unless its count has reached the maximum. A hit requiring
a new row returns `ENOMEM`; a missing name still returns `ENOENT`. Resolution
and credit errors return only the error header. If a
bound queue fails, the export cannot process another lookup or forget; the
caller must fence the attachment instead of replaying an uncertain request.

Run `./proofs/virtiofs-lookup-reply/check.py`. Rocq checks that a prepared
positive reply adds exactly one credit, an error adds none, and the release
of a positive reply follows successful entry, header and used-element stores.
The checker compares the emitted credit decision, write sequences and lengths
with the expressions compiled by the ring. It does not prove the wire codec,
namespace implementation, guest-memory access or atomic memory ordering.

Run `cargo test --locked -p tidefs-guest-ring --features canonical-lookup --lib`
for the file-backed namespace and shared-ring tests. They check all guest
bytes for positive and error replies, two grants followed by two forgets,
attachment isolation and failure before any store to an invalid destination.
The Linux 6.12 reference uses separate input and output headers and argument
buffers; see `virtio_fs_enqueue_req` in the [pinned guest source inventory](../../openspec/changes/design-verified-tidefs/linux-fuse-inventory.md).
This implementation accepts four direct descriptors and no extensions.

The caller supplies initial ordinary and hiprio bases when it opens the export.
Each successful queue visit retains its own stop cursor; later calls cannot supply a
replacement. If the mapping's used index differs, binding fails before any
request runs. The [cursor model](../virtiofs-resume/Cursors.v) proves that the
other queue stays unchanged and that a nonempty turn of up to 128 requests
rejects its previous base, including across 16-bit wrap. The checker compares
the emitted resume program with the Rust used by both queues. The ring tests
cover the used-index check, which queue gets updated, and the remaining credits.

`FileQueueMemory::new` takes ownership of one mapping, its guest base, and
both ring layouts. It refuses overlapping tables before either queue runs.
The service method cannot substitute a new mapping. Both queues check payloads against the
descriptor, available and used tables of **both** queues. A clean stop returns
the owned mapping and ledger together; a failed bound turn closes both.
The [memory model](../virtiofs-pinned-memory/Memory.v) proves table separation
and retention of the same abstract pin across successful turns. The checker
compares the overlap expression with the Rust implementation. The tests use
both queues in one shared mapping; they are not a proof of Rust ownership,
physical page lifetime or VMM isolation.

`service_turn` visits at most one high-priority FORGET and then at most one
ordinary request. Call it again to continue service. If the high-priority visit
fails, the ordinary queue is untouched. If only the ordinary visit fails,
`FileTurn` reports both the completed high-priority cursor and the ordinary
error. A failed store can still have guest-visible effects; never infer that a
partially published request is safe to replay.

The [service model](../virtiofs-service-turn/Service.v) checks the visit order
and the FIFO progress bound: with repeated successful turns, a pending forget
with *k* heads ahead reaches service on turn *k + 1*, regardless of ordinary
occupancy or later arrivals. The checker compares the emitted schedule with
Rust. The shared-ring test fills all ordinary descriptors and the lookup-credit
table. The pending forget releases its credit before the first lookup; the
second lookup's buffers remain untouched until the next turn.

On Linux, `run_until_stop` drives these turns with a kick and a completion
(`call`) eventfd for each queue, plus a stop eventfd. It scans at startup
and repeats after either cursor moves. It consumes readable kick counters
*before* scanning; a kick arriving after an empty scan stays readable at the
next poll. Stop takes priority when the poll observes it. A completed forget
gets its call notification even when the following lookup fails.

The [wake model](../virtiofs-kick-worker/Wake.v) assumes that a frontend
publishes work before its kick and that nobody else consumes that kick. It
shows that pending work has a promised kick, a latched kick, or a worker
rescan. The checker compares the stop/serve/wait decision with the compiled
Rust expression. ARM64 Linux tests exercise actual eventfds, including one
kick for two buffers. They do not prove Linux polling or memory ordering.

At startup the export accepts only the extended four-descriptor INIT shape
(40 + 64 input bytes, 16 + 64 bytes of reply capacity). It returns Linux `EPROTO`
for major versions below 7 or a 7.x offer with a minor below 38. For a newer major in this
shape it returns a version proposal, not admission. A compatible offer gets
the lower of its offered minor and 41. If the guest offers `FUSE_MAX_PAGES`,
the reply sets that bit and `max_pages = 1`. All other capability bits stay clear.
Without that offer the reply sets neither the flag nor the limit. The limit
lets a one-page direct read with three fixed descriptors fit the 16-slot
request queue used in the mounted probe. It does not relax descriptor checks
or guarantee that a busy queue makes progress. No lookup or forget is admitted
until this accepted reply has been published and its queue visit stops cleanly.
Malformed chains, premature operations and duplicate INIT fence the attachment.
The [admission model](../virtiofs-init-admission/Init.v) checks the version
decision and the publication cut. The checker compares all three emitted reply
programs and their byte counts with Rust. To compare field sizes and offsets
with installed Linux UAPI headers, compile `proofs/virtiofs-init-admission/check-abi.c`
as C11. That comparison checks layout, not driver behavior. Legacy descriptor
shapes and a full mounted filesystem are outside this profile.

After INIT, the configured guest UID/GID can use `GETATTR` on root inode 1
without a file handle. The export verifies the held catalog entry and filesystem manifest, then reports an
owner-only, read-only directory (`0500`, two links, zero attribute cache TTL).
The request neither grants nor consumes a lookup reference. A credential
mismatch gets `EACCES`; nonzero request flags get `EOPNOTSUPP`. Neither error
writes the attribute body. If either identity record cannot be verified, the admitted request gets `EIO` and leaves the attribute body untouched.

The [root attribute model](../virtiofs-root-getattr/RootAttr.v) checks the
admission conditions and credit neutrality. Root and regular-file replies now use
the same [field encoder](../virtiofs-file-getattr/FileAttr.v), which checks field bounds.
The [common attribute projection](../mount-admission/CanonicalAttrs.v) supplies the
values for both host FUSE and virtiofs. The checkers compare the emitted policy,
field encoder and reply sequence with Rust. Compile
`proofs/virtiofs-root-getattr/check-abi.c` against Linux UAPI headers to compare
field offsets and widths. The host and Linux tests compare the entire guest
memory image, including bytes left unchanged on error.

For a regular file, plain `GETATTR` requires a lookup reference in this
attachment. After the last `FORGET`, it returns `ESTALE` until the guest
looks up the file again. With `FUSE_GETATTR_FH`, the worker checks the open
handle instead: it must name the requested file in this attachment. The last
`FORGET` does not close it. After `RELEASE`, using that handle returns
`EBADF`, even if the guest still holds a lookup reference. Both requests
check the configured UID/GID first and leave both lifetimes unchanged. After admission, both forms verify the file’s linked placement through the local member. An unreadable table returns `EIO` with no attribute body; the same read-only handle can retry.

The [handle attribute model](../virtiofs-handle-getattr/HandleAttr.v) checks
these two rules. The shared-ring regression sends the handle flag explicitly
and checks the entire reply. A successful mounted `fstat` alone does not
establish that Linux sent a handle-based request.

`OPENDIR`, `READDIR`, and `RELEASEDIR` enumerate the root of the pinned,
read-only dataset. A directory handle cannot read a regular file or close a
file handle. After checking flags and handle capacity, `OPENDIR` asks the local member to verify the manifest and names table. Failure publishes an error, not a handle. `READDIR` pages the successful handle’s snapshot rather than reading metadata again. A page contains whole Linux directory records: `.` and `..`, then
names in byte order. The offset in each record is the index of the next row.
The last offset returns an empty page; an out-of-range offset or a buffer too
small for the first remaining record returns `EINVAL`. Listing a file does
not grant a lookup reference. Nested directories and `READDIRPLUS` are outside
this implementation. The [directory model](../virtiofs-root-readdir/RootDir.v)
checks the guest access rule, record alignment, and page budget. Cookie validation
and whole-entry progress use the [same page rules as host FUSE](../mount-admission/DirectoryPage.v).

`STATFS` on the root or a referenced file reports the pinned pool’s data area
in 4,096-byte frames. `bfree` counts the unused suffix at the recovered
frontier; `bavail` is zero because the attachment is read-only. File counts
use the selected dataset’s inode slots, not the number of directory entries.
This reports neither the host’s free space nor a reservation for future writes.
The [accounting checker](../virtiofs-statfs/check-space.py) compares the
canonical space rules with Rust. The [wire model](../virtiofs-statfs/GuestStatfs.v)
checks the request shape, access rule, and bounds of the 80-byte reply.

`LISTXATTR` reports an empty list for the root or a referenced regular file
in this read-only format. It checks the guest owner and the pinned namespace
without granting a lookup reference. A size query returns an eight-byte
zero record; a data query succeeds without writing a name or touching the
supplied buffer. The [list model](../virtiofs-listxattr/ListXattr.v) separates
these replies from stale nodes, failed metadata checks, and inconsistent
buffer sizes. This operation neither reads individual keys nor stores xattrs.

`GETXATTR` distinguishes a missing `user.*` key (`ENODATA`) from a present
value of length zero. The [key model](../virtiofs-getxattr/GetXattr.v)
checks the name and reply decision. A well-formed key outside `user.` gets
`EOPNOTSUPP`, not `ENODATA`. The read-only export stores no attribute values;
neither size queries nor data queries write a value to the reply buffer.

`LOOKUP` and regular-file `GETATTR` copy the same 88-byte Linux `fuse_attr`
into their respective replies. The [file attribute model](../virtiofs-file-getattr/FileAttr.v)
relates admission after `FORGET` to the remaining count. The checker compares
the generated admission decision, field encoder and placement in both replies
with Rust. The shared-ring tests compare the payloads and exercise file sizes
of 0, 512 and 513 bytes.

`OPEN` returns a direct-I/O handle for a regular file with a live lookup
reference. This narrow profile accepts plain `O_RDONLY` (both input flag
words zero) from the configured UID/GID. It rejects write access and truncation
with `EROFS`; it does not silently ignore other open flags. Each attachment
has 128 handle slots. A full table or exhausted 64-bit handle counter returns
`EMFILE`. Releasing a handle frees a slot, not its ID.

`RELEASE` matches the node and handle within this attachment. It can retire
that pair after the last `FORGET`; lookup credits are not open handles. A
mismatch or duplicate release gets `EBADF`. Release is cleanup, not a new
credential-based permission to access data. This profile requires zero flags
and does not implement flush-on-release or lock-owner cleanup. Its reply is a
16-byte header with no fourth descriptor.

The [handle model](../virtiofs-open-release/Handles.v) checks allocation bounds,
freshness and single retirement. The checker compares the open policy,
allocation decision and both publication sequences with Rust. The map container
itself is not formally verified. The shared-ring tests exercise table exhaustion,
wrong-node and duplicate release, and release after the final forget.

`LSEEK` accepts `SEEK_DATA` and `SEEK_HOLE` for an open regular file. It checks the guest owner and the handle's node, even after the guest forgets its lookup reference. Before EOF, `SEEK_DATA` returns the requested offset and `SEEK_HOLE` returns the pinned file size. Both return `ENXIO` at or beyond EOF. This dense-file view treats zero bytes as data; it does not report physical allocation. The [wire model](../virtiofs-dense-seek/Seek.v) checks owner, handle, padding, signed offset and whence before storage access. The [shared position model](../local-namespace/DenseSeek.v) supplies the rule compiled by the local member for both FUSE and virtiofs. Metadata failure returns `EIO`, not `ENXIO`.

`READ` returns bytes from the immutable canonical file through a live handle.
It checks the configured guest UID/GID and the `(node, handle)` pair; it does
not require a lookup reference. It accepts zero read flags or the single
`FUSE_READ_LOCKOWNER` bit. The token grants no access or lock. File-status
flags must normalize to zero under the configured guest ABI. A nonempty READ can have up to 32 direct writable data
descriptors. Each must be nonempty; together they must hold exactly the
requested size, at most 128 KiB. A zero-size request uses only the reply header.

The worker asks the local member to read an exact range from the open file. The
member verifies the pinned inode before it can return bytes or EOF. A verified
empty range needs no payload read. A nonempty range requires the authenticated
frame; failure gives `EIO` without publishing any bytes. At EOF or on a read
that crosses EOF, the unused guest buffer stays unchanged.

The [storage model](../local-namespace/FileWindow.v) supplies the range
calculation to both host and guest reads. The [wire model](../virtiofs-handle-read/Read.v)
uses its bound and checks the handle gate and publication order. These checks
do not prove the underlying storage or guest-memory I/O. Shared-ring tests
inject faults into both the inode table and the payload.

The worker validates and saves the entire descriptor chain before reading the
file or writing the reply, even if the request crosses EOF. An invalid final
buffer closes the attachment without modifying earlier buffers or advancing
the used index. For a valid read it fills buffers in descriptor order, not
address order, and publishes one completion. Other operations still reject
split reply bodies. A failure during an actual guest-memory store can leave a
partial copy; validation is not rollback.

The [scatter model](../virtiofs-scattered-read/ScatterRead.v) checks the count
and byte budgets, ordered byte partition, unchanged suffix, and rejection of
a bad tail. The checker compares its admission and per-buffer length expressions
with Rust. The model assumes the lower-level address checks; it does not prove
physical page lifetime or mounted-driver behavior.

On Linux, `FileQueueMemory::from_vhost_user_ram` constructs the worker's shared
mapping from one **previously authorized** file and RAM window. Its inputs are
native-endian `SET_MEM_TABLE`, `SET_VRING_NUM`, `SET_VRING_ADDR` and
`SET_VRING_BASE` message bodies. The independently supplied guest address,
length and file offset must exactly match the advertised region. Each complete
ring table must fit in the **frontend virtual address** window; descriptor
payload addresses remain **guest physical addresses**. The binder never uses
a frontend address as a local pointer. Queue 0 is hiprio, queue 1 is the
request queue, regardless of setup order. Logging and IOMMU translation are
outside the profile.

With dirty logging disabled, `SET_VRING_ADDR` may carry any value in its
log-address word. The binder does not decode that word. It still rejects any
nonzero flags and translates and checks the full extents of the descriptor,
used and available tables. The binding proof checks that varying the unused
word cannot change either a rejected plan or an accepted plan.

The binder checks both `F_SEAL_SHRINK` and `F_SEAL_GROW` before measuring the
backing file, then maps only the approved window. Seals keep the size fixed;
they do not authenticate the file or freeze guest writes. The [binding
model](../virtiofs-vhost-memory/Binding.v) checks the offset calculation and
complete table extents. A Linux test uses different frontend and guest bases
and a nonzero file offset, runs file operations through the resulting queues,
and checks that sentinel bytes on each side stay unchanged. This API does not parse socket
headers, receive file descriptors, negotiate features, or enable queues.

`FileControlStream::from_authorized_peer` accepts a connected Linux Unix
stream. Its `next_setup` method answers feature queries and returns complete
setup requests. Before returning one, it requires `SET_OWNER`, device features
`VERSION_1 | PROTOCOL_FEATURES`, and protocol feature `MQ`. The two-queue
profile rejects reply-ack, other feature masks, and event messages without a
descriptor. Queue-enable messages carry intent only; they do not start a worker.

QEMU 7.2.22 sends call and error descriptors after `SET_OWNER` and
`SET_PROTOCOL_FEATURES` but before `SET_FEATURES`. The receiver can hold one
of each per queue. QEMU can replace a parked call descriptor while device
features are unselected. The receiver closes the old descriptor; it cannot
use the replacement or disturb the other queue. A second parked error
descriptor is rejected. The receiver does not expose either notifier to setup
until the exact device features are selected. During setup, the frontend can replace each provisional
notifier once. Disconnect or a negotiation error closes parked descriptors.
The [preboot model](../virtiofs-preboot-call/Preboot.v) checks their admission
and replacement guards.

`SET_VRING_ERR` (14) installs an optional, distinct nonblocking eventfd in
counter mode. It is not a call descriptor or a prerequisite for activation.
A failed queue visit, kick read or completion notification attempts to write
one to that queue’s error counter before the worker exits. A FUSE error
reply still counts as a completed request and does not signal a queue fault.
If the error counter is full, the original queue failure still reaches the
caller. Stopping a queue releases its error descriptor with its kick and call
descriptors. The [error model](../virtiofs-queue-errors/QueueErrors.v) checks
queue-local routing, independence from readiness, and preservation of the
original outcome. It does not prove that the kernel delivers the notification.

The receiver reads the first byte separately. Only a memory table, kick,
call, or error notification message may carry a file descriptor, and it must
arrive with that byte.
EOF between messages is a clean disconnect; EOF partway through a message is
an error. A protocol or transport error drops the stream and any pending file.
The [frame model](../virtiofs-control-frames/Frames.v) checks the request
shapes, header conditions, fragment byte counts and negotiation gate. The
checker compares the emitted shape table, header test and gate with Rust.
Linux socket-pair tests cover split frames, descriptor lifetime on rejection,
and passing a received memfd to the RAM binder. They do not authenticate a
peer or establish mounted-guest compatibility.

`serve_authorized_file_peer` connects this receiver to the worker. Supply an
already-authorized stream, an independently opened approved RAM file and
window, and a local read-only export selection. The server waits for one RAM
file and for the size, addresses, base, kick, call and enable flag of **both**
queues. It accepts setup in any order, rejects duplicate resources, and lets a
disable cancel a pending enable. Before serving, it checks that the received
RAM file matches the approved device and inode, both used indices match their
bases, and all supplied eventfds refer to distinct nonblocking counters. Checking
eventfd identity and counter mode requires a trusted Linux procfs. The caller
must keep the eventfds dedicated and must not change their flags while serving.

EOF during incomplete setup drops the resources without serving guest work.
Once active, the worker polls control before each service turn. EOF stops the
attachment and releases its mapping and handles. A stop cannot cancel a
synchronous turn already in progress.

QEMU can replace the completion notifier of an active queue with
`SET_VRING_CALL`. The worker validates the incoming nonblocking counter and
swaps it between service turns. It neither drains the old counter nor replays
its notifications. The replacement cannot alias either kick, either error
counter, or the peer’s call counter. Reinstalling the same call counter is
allowed; a stopped queue cannot be restarted this way. The [live-call
model](../virtiofs-live-call/LiveCall.v) checks the protected roles and shows
that replacement preserves the cursor, kick, error notifier and peer queue.

To stop one queue, send `GET_VRING_BASE` (11) with its index. The backend drops
that queue's kick and call descriptors and replies with the index and its own
saved 16-bit cursor, not the value supplied by the frontend. The other queue
can still serve work. Optionally send `SET_VRING_ENABLE(index, 0)` first: it
stops the queue silently and leaves its cursor available for a later get. A
second get for the same queue, re-enable, or unsupported runtime message ends
the attachment with an error. When both queues have reported, the worker drops
the mapping and handles before sending the final reply. A failed reply never
restarts a queue. Restart requires fresh setup; this is not migration support.

If the guest already finished `FUSE_DESTROY`, QEMU can still send one final
`SET_VRING_CALL` per queue after the last cursor reply. The backend keeps
only the control socket for this step. It validates and closes each eventfd;
it never installs or signals it. A duplicate queue index or a different
request is an error. EOF or silence between frames ends cleanup normally;
a partial frame that stalls is an error. Both messages share one deadline:
one second, or the caller's socket read timeout if shorter. Without a completed
`DESTROY`, the final cursor reply ends the connection as before. The
[terminal-call model](../virtiofs-terminal-calls/TerminalCalls.v) checks the
release order and the two-message bound. The deadline assumes a working
monotonic clock and does not guarantee OS scheduling latency.

The [queue-stop model](../virtiofs-queue-stop/Stop.v) checks that stopping a
queue preserves the peer's state, excludes the stopped queue from service,
and returns the frozen cursor. The checker compares the decision, visit order,
and release-before-reply code with Rust. Linux socket-pair tests cover both
stop orders, a 16-bit wrap, unread kicks on stopped queues, and control that
arrives before a posted `INIT`. The first reply releases only one queue: the
shared mapping stays pinned for the other. A partial control frame can delay
service until the caller's configured read timeout.

The [activation model](../virtiofs-control-activation/Activation.v) proves
that a start requires every slot and a successful validation decision. The
checker compares the per-queue and whole-attachment readiness predicates with
Rust. The model treats OS-level validation as an input; it does not prove
Linux file identity or polling behavior. The socket-pair test posts `INIT`
before the last enable, observes exactly one completion after it, then serves
both queues and stops on disconnect. It uses a test frontend, not a mounted
guest.

The caller must supply fixed authorized RAM and distinct nonblocking counter-mode eventfds. Both device-owned used-ring
flags must start at zero; this worker never suppresses kicks or negotiates
`EVENT_IDX`. It cannot bound the duration of a synchronous handler, establish
external reset fencing or authenticate a VMM. These tests use a test frontend,
not a mounted guest.

The trusted caller chooses a guest ABI. `GuestOpenAbi::Strict` strips no
flags. `LinuxX86_64` recognizes only `O_LARGEFILE` on regular files. On
read-only opens of the root directory, it recognizes `O_LARGEFILE` and
`O_DIRECTORY`. Check the flag values and `SYNCFS` layout with `cc -fsyntax-only
proofs/virtiofs-guest-open-flags/check-x86.c` on Linux x86-64. For a regular
file, the ARM64 profile accepts `O_RDONLY` with any combination of
`O_LARGEFILE`, `O_NONBLOCK`, and `O_NOFOLLOW`. The guest resolves the path;
the worker receives a regular node, not a path to follow. These flags do not
change the bytes a read returns. This does
not promise a latency bound. `OPEN`, `READ` and `RELEASE` share this rule;
`GETATTR` and FUSE-specific flags do not. Adding a write, truncate, or unknown
bit does not make the request acceptable. The
[flag model](../virtiofs-guest-open-flags/GuestFlags.v) checks the exact set
of accepted words and preservation of the access mode and truncate bit. Do not select the guest ABI from the
host architecture.

[SYNCFS](../virtiofs-syncfs/SyncFs.v) takes no handle. The checker compares
the emitted decision with `syncfs-status.inc`. For an owner request on the
root with zero padding, success requires `view.barrier(None)` to succeed.
A storage error returns `EIO`. The model assumes correct barrier semantics
and a validated chain. The ring test checks a damaged writable member and
rejects a reply body before publication.

`FSYNC` accepts a full or data-only sync on an open regular file in the pinned read-only export. The caller must match the guest owner and the handle must still name that file; it remains valid after `FORGET`, but not after `RELEASE`. Neither sync changes the handle or flushes the backing store. This is not a durability guarantee for writable files or volumes. The [file sync model](../virtiofs-readonly-fsync/FileSync.v) checks the admission rule and its refusal on writable attachments.

`FSYNCDIR` uses the same flags and status codes, but requires a live directory handle for the pinned root. A regular file handle, a released handle, or a non-root node returns `EBADF`. The [directory sync model](../virtiofs-root-fsyncdir/DirSync.v) checks that success preserves the handle table. The mounted guest calls `fsync` and `fdatasync`, then enumerates all four directory entries on the same descriptor.

`FLUSH` accepts a live handle for the named node, even after `FORGET`. It
checks the reserved fields and returns a header-only reply. The read-only
export has neither writeback nor POSIX locks, so the lock-owner token does not
change the result. Flushing does not close the handle or promise storage
synchronization. The [flush model](../virtiofs-readonly-flush/Flush.v) checks
repeatability and rejection after release.

`DESTROY` ends the FUSE session, not the vhost-user control connection. The
worker accepts a 40-byte request header followed directly by a writable
16-byte reply header. Both extents must pass the same memory and overlap
checks as other requests. After publishing the reply and saving the queue
position, the worker discards the handles and lookup references. Empty visits
still report their queue positions, but neither queue accepts another FUSE
request on that attachment. The [destroy model](../virtiofs-guest-destroy/Destroy.v)
checks admission and the terminal state; the conformance checker compares the
header, descriptor and reply programs with Rust.

An isolated QEMU 7.2.22 ARM64 guest negotiated FUSE 7.38, mounted the export
read-only, and observed `ENOENT` when it opened `/mnt/absent`. Without
remounting, it read `/mnt/other` and compared the six bytes with
`second`, then used BusyBox `cat` to read a 4,032-byte file containing embedded
NULs. The second byte comparison and the unmount also succeeded. The backend returned both final queue
positions and discarded one final notifier for each queue. The guest and QEMU
exited successfully without the previous notifier errors. This verifies the
read-only mount, bounded read, unmount and shutdown for this configuration;
it does not establish general filesystem or VMM compatibility.

To repeat the mount, byte comparison and shutdown checks, run the [opt-in
mounted virtiofs test](../../validation/guest-virtiofs/README.md). Its
[acceptance model](../virtiofs-mount-probe/MountProbe.v) specifies the ordered
guest observations and the independent backend, process and diagnostic checks.
