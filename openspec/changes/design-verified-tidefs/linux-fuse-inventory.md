# FUSE reference surface: Linux 6.12, protocol 7.41

**Design input, not a feature declaration.** This inventory fixes what is being modeled. An opcode in a header is not a supported syscall; a flag in a kernel offer is not an accepted mount feature. The application contract must survive the kernel's interpretation of both replies and omitted requests.

Source pin: Linux `v6.12`, commit `adc218676eef25575469234709c2d87185ca223a`. Start with [the wire vocabulary](https://github.com/torvalds/linux/blob/v6.12/include/uapi/linux/fuse.h), [negotiation and superblock operations](https://github.com/torvalds/linux/blob/v6.12/fs/fuse/inode.c), [files](https://github.com/torvalds/linux/blob/v6.12/fs/fuse/file.c), [directories](https://github.com/torvalds/linux/blob/v6.12/fs/fuse/dir.c), [device-channel notifications](https://github.com/torvalds/linux/blob/v6.12/fs/fuse/dev.c) and [the guest transport](https://github.com/torvalds/linux/blob/v6.12/fs/fuse/virtio_fs.c). Pin upper/lower bounds of minor negotiation separately from the native module build. A different pin needs a delta review, not an assumption of compatibility.

## Requests, including non-service entries

Names omit the `FUSE_` prefix except CUSE entries. Each of the 53 assigned enum entries occurs in the first column below; gaps in numeric values are not operations. The obligation concerns a negotiated carrier, not necessarily a callback on each invocation.

| Request | What to model and distinguish |
|---|---|
| `INIT`, `DESTROY` | Establish connection generation and accepted limits before serving requests. Clean destroy is not guaranteed after transport loss. Neither is permission to destroy the pool. |
| `LOOKUP`, `GETATTR`, `STATX` | Negative vs positive dentry, lookup references, attribute validity and requested/returned stat masks. Kernel may answer from cache. `STATX` not implemented can lead to basic `GETATTR`, not an invented birth time. |
| `FORGET`, `BATCH_FORGET` | Consume lookup counts, not link or open counts. No protocol reply. Draining a transport buffer is not the missing reply. Teardown must not depend on receiving all forgets. |
| `SETATTR`, `ACCESS` | Select changed fields including size/time, idmap and credential checks. Permissions can be decided on the kernel side. Define invalidation and privilege stripping when content or ownership changes. |
| `READLINK`, `SYMLINK`, `LINK` | Distinguish reading target bytes from following a link. Hard link adds a name for the same object; link count and data identity must not diverge. |
| `MKNOD`, `MKDIR`, `CREATE`, `TMPFILE` | New name vs unnamed inode; node type vs regular-file fallback. On `CREATE` not implemented the kernel may try regular-file `MKNOD` then open. Do not lose exclusive-create or allow a forbidden type through fallback. |
| `UNLINK`, `RMDIR`, `RENAME`, `RENAME2` | Multi-name mutation, directory emptiness and cycles, overwritten open targets, flags, parent identity and generations. `RENAME2` not implemented can become `EINVAL` for a flagged operation; no silent plain rename. |
| `OPEN`, `OPENDIR`, `RELEASE`, `RELEASEDIR`, `FLUSH` | Separate connection handles from kernel open descriptions and descriptor-close events. A zero-message open path can suppress release. Flush can occur more than once for the same description; release is not a data barrier. |
| `READ`, `WRITE` | Model offset, actual count, append reservation, ranges and leftovers on failure. Cached writes need not be visible as one `WRITE` per caller; writeback can read a partially overwritten page even for a write-only open. |
| `READDIR`, `READDIRPLUS` | Cookie scoped to stream and mutation rules. PLUS may create lookup obligations in addition to emitting entries. EOF and short buffers must not be confused with deleting entries. |
| `FSYNC`, `FSYNCDIR`, `SYNCFS` | Three scopes: one file, one directory, one filesystem. Carry datasync where applicable; distinguish kernel writeback, device persistence and application return. See fallback histories below. |
| `SETXATTR`, `GETXATTR`, `LISTXATTR`, `REMOVEXATTR` | Distinguish absence, permission, invalid namespace, length query, insufficient buffer and create/replace semantics. A security attribute is not an arbitrary untrusted user attribute. |
| `GETLK`, `SETLK`, `SETLKW`, `INTERRUPT` | Conflict query, nonblocking acquisition and wait. Model who owns locks, cancellation racing grant and what signals can actually interrupt on the transport. |
| `STATFS`, `FALLOCATE`, `LSEEK`, `COPY_FILE_RANGE` | Report capacity from a defined viewpoint. Classify each allocation/seek flag, reservations and sparse extents separately. Range copy can be short. Kernel seek fallback can legally expose less hole information. |
| `BMAP`, `IOCTL`, `POLL` | Do not expose physical mapping or arbitrary control passthrough. Classify command by command; readiness, poll wakeup and actual progress differ. An unimplemented poll can return the default ready mask. |
| `SETUPMAPPING`, `REMOVEMAPPING` | Optional DAX window lifetime, range alignment, revocation and outstanding CPU mappings. Without a proved mapping profile, do not advertise a window; ordinary reads do not imply DAX. |
| `NOTIFY_REPLY` | Kernel response to a userspace notification that requires one, not an application syscall. Correlate with the right outstanding notification. |
| `CUSE_INIT`, `CUSE_INIT_BSWAP_RESERVED`, `INIT_BSWAP_RESERVED` | Character-device initialization or reserved endian markers; outside mounted filesystem service. Never interpret as mutations. |

## Negotiated features and returned handle modes

The 41 bit positions 0–40 and the obsolete alias are accounted for below. The first column omits `FUSE_`. Treat `init flags sent`, `flags returned`, negotiated protocol minor, kernel build options, `mount state`, and `open reply flags` as separate variables. Each proposed mount profile must supply **both** its selection and a reason for accepting, refusing or not using each group.

| INIT flag | Consequence for the model |
|---|---|
| `ASYNC_READ`, `BIG_WRITES`, `MAX_PAGES`, `ASYNC_DIO` | Admit bounded sizes/concurrency; response order need not match submission across independent requests. Limits cap physical work without promising atomicity at that size. |
| `POSIX_LOCKS`, `FLOCK_LOCKS` | Distinguish remote lock authority from a merely local kernel lock. A cluster profile cannot offer cross-host exclusion by relying on local fallback. |
| `FILE_OPS`, `INIT_RESERVED` | Historically defined but not supported by this pin's offer, and reserved, respectively. Neither is a product feature. |
| `ATOMIC_O_TRUNC`, `NO_OPEN_SUPPORT`, `NO_OPENDIR_SUPPORT` | Distinguish truncate within open versus a separate setattr. Zero-message opening must not bypass access checks or create a release obligation for a nonexistent server handle. |
| `EXPORT_SUPPORT`, `NO_EXPORT_SUPPORT`, `SUBMOUNTS` | Export lookup behavior, explicit export restriction and automatic submount behavior are different. Do not promise stable NFS handles or guest cross-mount rename. |
| `DONT_MASK`, `POSIX_ACL`, `HANDLE_KILLPRIV`, `HANDLE_KILLPRIV_V2`, `ALLOW_IDMAP` | Choose which layer applies umask/ACL, strips privilege and maps IDs. Record legacy/v2 behavior separately. In this pin idmap negotiation without default permission checking fails initialization. |
| `SECURITY_CTX`, `CREATE_SUPP_GROUP`, `SETXATTR_EXT` | Carry creation security context, limited supplementary-group information and extended xattr input. Do not reconstruct a full process credential set from a subset. |
| `SPLICE_WRITE`, `SPLICE_MOVE`, `SPLICE_READ` | Device-channel data movement options; they do not prove zero copy, application `splice` support or data persistence. |
| `HAS_IOCTL_DIR`, `ABORT_ERROR` | Distinguish directory ioctl capability from safe command admission, and errors at the FUSE device from errors returned at mounted paths. |
| `DO_READDIRPLUS`, `READDIRPLUS_AUTO`, `PARALLEL_DIROPS` | PLUS vs adaptive selection; allow directory work to overlap without losing lookup counts, cookie meaning or namespace consistency. |
| `AUTO_INVAL_DATA`, `EXPLICIT_INVAL_DATA`, `CACHE_SYMLINKS`, `HAS_EXPIRE_ONLY` | Specify positive/negative, attr, page and symlink caches separately. If both data-invalidation flags are returned Linux selects automatic first. Expiring validity is not proof every old open handle or mapping stopped reading. |
| `WRITEBACK_CACHE`, `DIRECT_IO_ALLOW_MMAP`, `DIRECT_IO_RELAX` | Distinguish writeback vs direct and mapped aliases. Last name is the obsolete alias of the second, not another bit. Exclude unsafe combinations or supply a cache/revocation proof. |
| `MAP_ALIGNMENT`, `HAS_INODE_DAX`, `PASSTHROUGH` | Require device/window and kernel configuration for DAX. Passthrough is a separate backing-file path; this pin does not enable it alongside writeback cache. Model all bypasses or keep them disabled. |
| `INIT_EXT`, `HAS_RESEND` | Extended negotiation makes high flag bits meaningful. Resending uses a request identity indication; it is not a durable operation ID or a proof of exactly-once effect. |

All eight `FOPEN_` flags are per open reply: `DIRECT_IO` bypasses ordinary cached read/write; `KEEP_CACHE` permits retention across open; `NONSEEKABLE` and `STREAM` alter offset behavior; `CACHE_DIR` permits directory caching; `NOFLUSH` can suppress a flush when not in writeback-cache mode; `PARALLEL_DIRECT_WRITES` changes the allowed overlap; `PASSTHROUGH` selects a separately admitted backing-file path. Do not treat mount negotiation as sufficient evidence for any particular open.

## Reverse traffic

In `enum fuse_notify_code`, `POLL` wakes eligible pollers; `INVAL_INODE` and `INVAL_ENTRY` invalidate different cache state; `DELETE` concerns a parent/name/child relation; `STORE` and `RETRIEVE` interact with page-cache bytes; `RESEND` requests redispatch. `CODE_MAX` is a sentinel, not a message. All seven names have prefix `FUSE_NOTIFY_`. A delivered invalidation is neither proof of cross-host coherence nor evidence a client synced data. Do not infer guest support from a `/dev/fuse` device-channel handler.

## Three histories that change the design

1. **Successful sync without a durability acknowledgment.** In `fuse_fsync` a kernel-side error can fail the call before a server request. If a `FSYNC` request instead gets `ENOSYS`, Linux records `no_fsync` and converts that reply to success. Later calls can skip the request. `fuse_dir_fsync` separately does this for `FSYNCDIR`. A backend promising durability must never return that fallback for these operations; report real failures, or decline the mount if the required guarantee cannot be enforced. A conformance trace must inspect recovered data/name state, not just a zero return.
2. **Filesystem sync differs by carrier.** `fuse_sync_fs` skips the wire request for `wait == 0`, absent root or disabled `fc->sync_fs`; an `ENOSYS` reply disables the path. Guest mount initialization in `virtio_fs.c` sets `fc->sync_fs = true`. The existence of opcode 50 is not a promise that an arbitrary host mount will dispatch it. To admit any stronger filesystem-wide barrier, show how the chosen mount covers prior namespace and data mutations even when the signal is invisible, or withhold the stronger guarantee.
3. **Transport cancellation differs even with the same syscall.** The pinned virtiofs driver routes forget traffic to its high-priority queue; `virtio_fs_send_interrupt` has an empty body. Do not design a guest blocking lock whose only way to relinquish service state is receipt of a host-style FUSE `INTERRUPT`. A queue descriptor returned to the guest is buffer-lifetime information, not a successful filesystem mutation or proof of media persistence.

This completes the vocabulary inventory for the pinned FUSE request enum, INIT flags, open replies and notification enum. It does **not** close the syscall model, native operation tables, per-op argument flags, version fallbacks or guest device feature inventory.
