# Userspace guest interfaces: one filesystem export or one block volume

**Proposed design.** Bind the VM to an operator-selected TideFS object and export policy at attachment time. Do not mount arbitrary host paths for virtiofs or turn an existing filesystem export into a block device. The guest owns its VFS caches in the first case and its *entire guest filesystem* in the second. An implementation can share queue machinery, but it must not share a fabricated definition of “flush complete.”

Reference boundary: [VIRTIO 1.2 CS01](https://docs.oasis-open.org/virtio/virtio/v1.2/cs01/virtio-v1.2-cs01.html), §§2–3, 5.2 and 5.11; [QEMU 9.2.0 vhost-user control](https://github.com/qemu/qemu/blob/ae35f033b874c627d81d51070187fbf55f0bf1a7/docs/interop/vhost-user.rst); [Linux 6.12 guest driver](https://github.com/torvalds/linux/blob/v6.12/fs/fuse/virtio_fs.c). These are modeling pins, not deployment version recommendations.

## Shared control and memory lifetime

The VMM hosts the guest-visible virtio device and is the trusted vhost-user frontend. A userspace TideFS backend processes admitted queues. The control socket is host-local and scoped to one authorized export. A guest UID, filesystem tag, queue number, memory-table entry or inherited file descriptor cannot select another tenant or object. Guest-supplied requests are untrusted; the VMM and host OS enforce isolation for the memory ranges passed to this backend. If the VMM itself is untrusted, this profile is insufficient.

| State / transition | Required action and visible outcome |
|---|---|
| Detached → negotiated | Authorize export, bind volume/filesystem identity and access policy, establish a new device generation. Distinguish virtio device features, vhost-user protocol features, and (for filesystems) the later FUSE INIT negotiation. Reject an unsatisfied required profile before serving requests. |
| Negotiated → mapped → ready | Establish memory regions and rings with negotiated sizes, indices, address model, kicks/calls and enable state. Reference uses modern little-endian PCI, split ring, fixed mappings, no platform-IOMMU/packed-ring/migration extension; deployments requiring another address model need a different profile. Do not access guest buffers merely because control setup began. |
| Ready → in-flight → returned | Bind `(device generation, queue generation, descriptor head, admission sequence)` to a private request; a wrapped ring index is not a globally unique operation ID. Validate bounded ranges, direction and export before access. Hold region references for the full operation. Copy control fields once into backend-owned state; copy write payload to owned storage before returning its buffer. Publish reply/status and data before publishing used-ring ownership. |
| Stop/reset/disconnect → quiescing | Stop admission. Fence writes under the old storage owner; drain or cancel outstanding guest-memory access and device DMA. Record unknown storage outcome for requests that may have committed; never blindly replay them on reconnect. A stale completion is discarded, but a generation check **alone** cannot stop DMA into reused memory. |
| Quiescing → detached/rebound | Acknowledge queue stop/unmap only after no worker/device can reach the old mappings. If quiescence cannot be established, retain mappings and isolate the failed backend; do not assign their bytes to another tenant. A new ordered attachment reacquires authority and recovery state; it is not transparent migration. |

Use vhost-user protocol negotiation, memory table, vring size/address/base, notification FDs, start/stop and config read where needed. Separate the control-plane `REPLY_ACK` from a data-plane result. Enable protocol `MQ` for configurable queue counts; do not confuse it with guest block `MQ`. An implementation plan must include the actual QEMU initialization/stop transcript, including no-FD modes it admits. Baseline declines live migration, inflight migration buffers, postcopy, logging of guest RAM and dynamic memory hot-unplug. Frontend must prevent unsupported migration; disconnect alone cannot make an in-progress migration safe. A mandatory isolation or transport feature that cannot be negotiated prevents startup, not silent downgrade.

## virtiofs: files, directories and guest caches

Candidate baseline: one writable attachment per dataset; no simultaneous host writable mount. Guest receives a fixed export tag (not a credential), one hiprio plus one ordinary request queue, a FUSE session, and no DAX window. The protocol allows multiple ordinary queues sharing that same session; additional queues are a later performance variant, never additional namespace authorities. Map node IDs and handles to one export generation. Resolve names in the exported namespace, not by using caller strings as host paths. Return no host UID privilege by implication: map guest credential IDs to the export's permitted identities, or refuse operations/policy combinations whose credentials cannot be represented.

- **Notifications.** VIRTIO 1.2 names `VIRTIO_FS_F_NOTIFICATION`; Linux 6.12's `virtio_fs.c` has an empty device-specific feature table. Do not design the pinned profile around a guest-initiated negotiation of that queue. In particular, do not infer availability of `/dev/fuse` cache invalidations. Use the single-attachment rule; when live remote mutations are required, restrict cache use or prove another revocation mechanism before accepting a second writer.
- **Forward progress.** Reserve independent request records and worker progress for hiprio traffic; normal queue saturation cannot prevent draining forgets. A forget has no FUSE reply even though the virtqueue buffer is eventually returned. The pinned guest does not transmit ordinary cancellation through its interrupt hook. Session loss must still unwind credits.
- **Mapping and time.** No DAX shared memory region and no `SETUPMAPPING` path in this baseline. Any later DAX profile must revoke guest PTE access, drain dirtied ranges and pin file/version across reset before reassignment. Guest atime mount flags do not independently select storage behavior on this pin; document the backend's timestamp contract.
- **Recovery.** FUSE file and directory sync invoke the corresponding TideFS durable floors, not merely a guest-to-host transfer. Guest-only reboot discards guest handles/cache; a surviving host may still own committed operations. Fence the old attachment before restoring live write access. Backend failure, guest reset, host power loss and member loss have separate histories.

### Implemented read-only virtiofs profile

The Linux `tidefs-virtiofs-worker` takes one authorized QEMU connection and fixed guest RAM. It serves an `AttachedNamespace` opened read-only at the requested generation floor and optional supervisor-supplied root digest; there is no passthrough host directory or guest-specific on-disk namespace. The [mounted probe](../../../validation/guest-virtiofs/README.md) read two files, including 4,032 bytes with embedded NULs, checked `ENOENT` and read-only refusals, and verified the entire member image unchanged. An exclusive writer was refused while mounted and admitted after shutdown. The worker handoff is a trusted caller interface, not a general-purpose export manager. This result does not cover writable guest mounts, migration, DAX, or hardware durability.

### Linux card attachment

The first x86-64 kernel boot through the simulated PCI card delivered
`OPEN` with `0x8002` and a `SYNCFS` on the root. The strict profile
refused the open and the second request stopped the ordinary queue. Let
the trusted caller select an x86-64 profile that recognizes only the
`O_LARGEFILE` modifier on regular files. Do not select ARM64 because it
happens to recognize that bit as `O_NOFOLLOW`. Preserve the access mode,
grants and handle checks on every operation. Do not rewrite packets in
the card or peer.

For `SYNCFS` require the attachment owner, node 1, eight zero argument
bytes and only the reply header. No file handle identifies the filesystem.
Use the namespace barrier for the whole attachment, as for root directory
sync. An error must reach the guest as `EIO`, not `ENOSYS` which Linux
can treat as success. The ordinary publication gate still applies. Test
damaged storage, bad arguments, denied flags and a mounted guest sync.

### Implemented guest unlink profile

The supervisor may grant one worker permission to unlink regular files from the root of one canonical filesystem. It must supply the exact committed root digest. The worker checks that digest and the dataset type under the exclusive member lock before takeover; guest credentials and mount flags cannot upgrade a read-only export. The root is writable in this profile, but regular files are not. File creation, rename and data writes are not part of this grant.

The [mounted unlink test](../../../validation/guest-virtiofs/README.md#mounted-unlink) checks that another writer is excluded, removing a name leaves an open descriptor readable, and a successful directory `fsync` precedes unmount. An independent host reopen finds the name absent and the neighboring file intact. This is orderly recovery on local software, not a power-cut test.

### Implemented same-root guest rename

The supervisor can grant rename **instead of** unlink for the selected root. Both grants bind to the exact committed root before takeover. Rename may replace an existing destination even though explicit unlink is denied. Legacy `RENAME` and `RENAME2` use the canonical host rename transaction; no intermediate unlink is published. The [Rocq check](../../../proofs/virtiofs-rename/GuestRename.v) maps guest flags to the existing host rename modes. Neither grant permits data writes or cross-directory operations.

The [mounted replacement test](../../../validation/guest-virtiofs/README.md#rename-and-worker-loss) checks both open inodes across replacement and verifies the recovered directory and contents after killing the worker following a successful directory `fsync`. This establishes one local process-loss history, not power-loss or distributed durability.

### Implemented guest data writes

A separate `--allow-write` grant permits writes to existing regular files, not edits to the root directory. A writable open records the inode and access mode; subsequent requests cannot grant write access to a read-only or released handle. The worker checks all input and output extents for overlap, snapshots the input bytes in descriptor order, then calls the shared namespace writer. A failed operation does not return a successful byte count. The current canonical file-size limit is 4,032 bytes; append, truncate, create and writeback caching are outside this profile.

The [mounted file-write test](../../../validation/guest-virtiofs/README.md#file-write-and-worker-loss) verifies exact recovery after a successful `fsync` and worker process loss, before close or unmount. The [Rocq policy](../../../proofs/virtiofs-write/FileWrite.v) checks the write admission conditions and supplies the guard compiled into the receiver. Neither result establishes hardware durability or a full writable POSIX mount.

### Resize through a guest file handle

A worker started with `--allow-resize` accepts changes to the size of an existing file through a live writable handle. It rejects data writes, namespace changes, path-only resize, and mixed attribute changes. The worker calls the same bounded resize operation as the host and returns the verified inode attributes. The [Rocq model](../../../proofs/virtiofs-resize/FileResize.v) supplies the admission guard and proves that shrinking then growing a byte list preserves the retained prefix and appends zeros. The [mounted Linux test](../../../validation/guest-virtiofs/README.md#file-shrink-regrowth-and-worker-loss) checks that behavior before and after worker loss. It does not establish a general writable POSIX profile.

### Hard links in the exported root

`--allow-link` lets the guest give a linked regular file a second name without replacing an existing entry. The source must have a live lookup reference in this attachment. A positive entry reply adds exactly one lookup reference for the same inode; a failed entry adds none. The [credit model](../../../proofs/virtiofs-link/GuestLink.v) checks this accounting independently of the persistent link count. The [mounted Linux test](../../../validation/guest-virtiofs/README.md#hard-link-and-worker-loss) verifies that both names and the updated link count survive directory `fsync` and worker loss. It does not test host power loss.

### Staged replacement in one guest attachment

The supervisor can combine file-edit permissions on one exact root. `--allow-ops resize,write,rename` lets the guest rewrite an existing staging file and install it by rename; it does not grant create, link or unlink. The [grant model](../../../proofs/virtiofs-grants/FileGrants.v) checks that membership in the supervisor's list is necessary and sufficient for the operation bit. Credential, handle, namespace and storage checks still apply. The grant is root-wide, not a path restriction or transaction over multiple syscalls.

Two [mounted guest tests](../../../validation/guest-virtiofs/README.md#staged-replacement-at-two-worker-loss-boundaries) distinguish file sync before rename from directory sync after rename. The old destination survives the first cut; the replacement survives the second. An open descriptor to the displaced inode retains its bytes. Neither test establishes intermediate crash states, host power-loss durability, or FPGA behavior.

### Exclusive regular-file creation

The supervisor can grant `create` on the exported root. The guest must request `O_CREAT|O_EXCL` with the effective owner-only mode of the export. An existing name is not replaced. The worker checks handle and lookup capacity before asking the shared namespace writer for a fresh inode, and returns a verified entry plus a direct-I/O handle. The new handle does not confer write authority without the corresponding file grant. The [Rocq model](../../../proofs/virtiofs-create/GuestCreate.v) checks the resource preconditions and supplies the owner, writer, grant, and parent guard. The [mounted Linux test](../../../validation/guest-virtiofs/README.md#exclusive-create-and-worker-loss) verifies recovery after file and directory sync and worker loss. General mode persistence, nonexclusive create, and hardware durability are outside this result.

## vhost-user-blk: sectors, not files

Candidate baseline: one writable attachment and a single request queue. Use 512-byte protocol sector addressing; advertise the logical block size (reference 4 KiB) and fixed segment limits. Capacity is an integer count of protocol sectors. Validate complete range and capacity arithmetic. Online growth requires negotiated vhost-user `CONFIG` and `BACKEND_REQ`, a configured backend-request channel, and a frontend that can notify the guest and reread the capacity. Publish the larger storage size durably first, then signal configuration change. Without the complete path, require detach/reprobe. Baseline refuses online shrink. Offline shrink requires no protected references to truncated space and clear operator consent. Device ID identifies this export, not the physical backing path.

| VIRTIO 1.2 block feature or request | Proposed profile |
|---|---|
| `SIZE_MAX`, `SEG_MAX`, `BLK_SIZE`, `TOPOLOGY`, `GEOMETRY` | Offer accurate request/segment and block-size limits. Omit topology hints and synthetic legacy geometry unless truthful for the actual pool. |
| `RO`, `IN`, `OUT`, `GET_ID` | Return correct bytes and a stable bounded ID; enforce readonly at both backend admission and storage authority. Readonly writes fail without mutation. Unknown/unwritten addresses never expose recycled guest data. |
| `FLUSH`, `CONFIG_WCE` | Always offer flush; do not expose mutable cache mode. With flush negotiated, a successful ordinary write must at least be live/visible to subsequent ordered reads; flush persists the volume cut. If guest declines offered flush and configurable cache is absent, use stable-on-write before reporting success. This is not a license to run a volatile backend as writethrough. |
| `MQ` | Start with one queue. In the multiqueue design, assign a volume-wide sequence before publishing any successful write completion. Capture a volume-wide cut on flush admission. Ensure every completed-before-submission write across all queues is represented and its latest ordered effects persisted before returning flush success. An overlapping write need not be included just because it has a lower queue index. |
| `DISCARD`, `WRITE_ZEROES` | Optional later profiles, not advertised initially. If offered, define segment limits and flags. Discard relinquishes allocation without promising read-zero or erasure; write-zeroes must yield zeros on subsequent ordered reads, even if implemented by unmapping. Failed multi-range requests cannot be assumed all-or-nothing unless TideFS implements that stronger contract. |
| `LIFETIME`, `SECURE_ERASE`, legacy `BARRIER`/`SCSI`, Linux `ZONED` beyond the chosen VIRTIO revision | Do not advertise. A virtual pool cannot claim hardware lifetime or media sanitization by clearing labels. No SCSI pass-through or invented FUA opcode. Emulate an upper-layer FUA guarantee only with an actual stable completion or correctly ordered flush. |

Fixed reference budgets for the design, not performance claims: 128 slots per ordinary queue, 16 independent hiprio slots for files, 128 KiB maximum data transfer in the reference backend, and at most 32 payload segments per request. Negotiate compatible limits at each interface; split/reject as its protocol permits. Never confuse the split size with filesystem-call atomicity. One-queue and multiqueue block backends have distinct proof and benchmark configurations. Normal load cannot borrow the final hiprio progress reserve.

**Block outcomes.** Return protocol `OK`, `IOERR` or `UNSUPP` as appropriate, not host errno on the guest wire. A bad header with no safe writable status byte is a device/queue failure, not permission to store a status at an unchecked location. Reads/writes succeeding in the reference profile transfer the entire admitted request. A failing write in the presence of media/transport uncertainty need not have transferred zero bytes: recovery follows the storage fault model. A failed flush must not be reported as success to release a queue credit. Attachments never derive a guest file/rename guarantee from the host block status.

### Implemented read-only block request path

The [read-only service](../../../crates/tidefs-guest-volume/src/lib.rs) binds a single canonical volume before serving a direct split ring. It opens the member under a shared lock, verifies both retained graphs when present, and uses the same volume selection and range reader as the host writer. On each read it rechecks the pinned root, catalog, volume map and requested data frames. A missing map entry can supply zeros only after the map verifies. An I/O error returns a status byte and no payload, even when the fault is in the last frame of a multi-frame read. The service never publishes a root. A negotiated flush acknowledges no writes: this attachment accepts none.

The [request model](../../../proofs/guest-queue/ReadOnlyBlock.v) emits the Rust planner. It admits whole 512-byte sectors up to 128 KiB within the selected capacity; address calculation widens before multiplying. The [Linux handoff test](../../../crates/tidefs-guest-volume/tests/guest_volume.rs) reads the complete volume through a mapped ring after a real ublk flush, backend loss and interrupted takeover. Its frontend constructs descriptors directly. This checks the data path, not vhost-user socket negotiation, a booted guest block driver, or writable guest service.

On little-endian Linux, `tidefsctl block guest-read-only` now serves that same attachment to one local VMM over a private Unix socket. It supports one direct split ring, one fixed shared-memory region, and a read-only device; socket disconnect ends the export. The guest must negotiate both `SIZE_MAX` and `SEG_MAX`. The advertised 4096 bytes per segment and 32 segments fit the backend’s 128 KiB request limit. Sector capacity is checked before the socket is bound. See the [operator command and driver test](../../../validation/guest-block/README.md).

The [driver test](../../../apps/tidefsctl/tests/canonical_guest_block.rs) boots Linux with the recovered volume as its only disk, checks that `virtio_blk` owns it, and compares a full-device hash against the ublk producer’s expected bytes. The socket path has now been exercised beyond the direct-ring test. This is not a writable export, live migration, or a hardware durability result.

Stopping a queue does not end this read-only export. Before a ring is bound, the server can return its configured index only if the owner and base are present and the stop names queue zero. It drops the provisional queue fields and notification FDs before replying, without mapping guest RAM. Once bound, even a disabled queue must instead return the index reached by completed requests. The fixed memory region and volume remain available for fresh queue setup on the same connection. The Linux probe checks an actual `virtio_blk` unbind and rebind with full-device reads on both sides; a separate socket test covers a stop before binding and a paused queue whose index wrapped. Neither test establishes reconnect or migration.

### Implemented single-queue writable block path

`block guest-writable` requires an exact committed root digest and exclusive custody of one fixed canonical volume. It uses the same range writer and flush operation as host ublk. The [guest write policy](../../../proofs/guest-queue/StableWrite.v) checks sector arithmetic and descriptor direction before calling the writer. Only a successful publication permits an OK status. Negotiated flush rechecks the current root; declining flush does not weaken the write guarantee. A completion lost after commit is ambiguous, not evidence that replay is safe. Discard, write-zeroes, online resize, migration and multiple request queues are outside this implementation.

In the [driver test](../../../apps/tidefsctl/tests/canonical_guest_block.rs), the guest completes a direct write without a new flush, then the backend is killed before guest shutdown. A new read-only backend serves the expected full volume to another booted Linux guest. Separate mapped-ring tests inject damage into retained data and require I/O errors from writes and flushes without reviving the fenced writer. These are local software checks, not physical-media or FPGA durability evidence.

## Acceptance histories for the guest contracts

1. Guest file rename, then `fsync(dir)` and guest-only power-off: successful barrier fixes the namespace transaction under the admitted host storage failure profile; merely returning a ring buffer with no successful FUSE response is insufficient.
2. All file request slots busy, forget on hiprio: reserved work can drain without acquiring a saturated ordinary slot. A valid session retains its namespace even when lookup references drop to zero.
3. Block write A completes on queue 1; guest then submits flush on queue 0; B overlaps flush on queue 1. After successful flush and host crash, the recovered volume includes A or a later legal overwrite. B alone has no guaranteed stable completion from its queue number.
4. Driver declines offered flush: a successful write must already survive the selected stable-write failure envelope. This separate negotiation history catches a backend that simply hides the flush command while retaining a volatile write cache.
5. Reset while data copy, backend I/O or future accelerator DMA is pending; reuse the same ring index in a new generation. No old completion reaches new guest memory; no duplicate mutation is inferred. Failure to establish the fence prevents reattachment.
6. Configure a read-only volume then issue trim, zero, write or resize through a second route. No route changes bytes or capacity. An unsupported optional request cannot silently succeed.

The read-only guest service accepts a minimum generation and an optional root digest, using the same locked member reader as the host block export. The digest confirms the verified tip; it cannot select a retained predecessor. A mismatch refuses to open the service before it exposes a serial, capacity, or data.
