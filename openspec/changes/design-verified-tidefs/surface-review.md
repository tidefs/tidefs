# Milestone one: what Linux and guest applications can observe

This defines the milestone and its review criteria. It is not the finished surface model. Model from both ends: enumerate the observations an application can make without knowing TideFS exists, then enumerate what the selected kernel can request or complete without an application syscall in progress. Map both to one service history. If a carrier cannot implement the stated contract, restrict the feature or profile; do not silently weaken the shared meaning.

## Reference profiles

Use a reproducible reference version, not a floating kernel or a claim to support every version. Proposed modeling fixtures: POSIX.1-2024 Issue 8; Linux `v6.12` on 64-bit little-endian Linux, with host and guest kernels identified separately; VIRTIO 1.2 CS01; QEMU `v9.2.0` vhost-user control protocol. These are comparison points, not minimum versions, performance targets or recommendations for a production deployment. Record release tags, resolved revisions and enabled options before asserting coverage.

| View | Unit of observation | What the model must not assume |
|---|---|---|
| Linux caller | Call/return, errno and positive byte count, names, data/metadata, lifetime, faults and visibility to another actor | That a syscall caused one callback, or that a successful write implies durable storage |
| Host FUSE | Kernel client, negotiated protocol and mount settings, daemon request/reply, notifications, connection end | That the daemon saw cache hits; that `FORGET` deletes a name; that `FLUSH`, `RELEASE` and `FSYNC` mean the same thing |
| Native filesystem module | VFS, dentries, inodes, open file descriptions, page cache/folios, writeback, mount teardown; callbacks in documented calling contexts | That blocking, memory allocation or reentry is legal in every hook; that successful writeback proves a directory entry is durable |
| virtiofs | Guest Linux VFS and FUSE client, virtqueue transfer to a userspace backend, guest memory ownership, VM lifecycle | That a guest FD is a host FD; that host and guest caches share authority; that ring completion discharges persistence; that DAX or migration is implicit |
| vhost-user-blk | Guest block driver and virtio-blk device status, vhost-user memory/queue control, TideFS volume completion | That a sector request carries a pathname; that completing a flush on one queue covers all later submissions; that reconnect permits blindly repeating outstanding writes |

The source audit is in the [FUSE inventory](linux-fuse-inventory.md) and [native Linux callback inventory](linux-native-inventory.md). Both describe platform behavior; neither approves a TideFS capability.

The [application model](observable-filesystem.md) and [worked histories and oracle](surface-histories.md) specify candidate shared observations. The [guest interface contracts](guest-interfaces.md) cover virtiofs, vhost-user-blk and reset/flush histories. The [reference mount profiles](mounted-profiles.md) select features and refusal paths. The [operation cross-check and gap review](surface-audit.md) states what this package covers and which carrier refinements still need work.

## What the first inventory must cover

| Family | Distinguishing history for review |
|---|---|
| Mount, negotiation, teardown | Fail or downgrade a requested capability explicitly; compare clean unmount, lazy detach with live references, daemon death, guest reset, kernel loss and failed reimport. |
| Resolution, namespace and identity | Negative entry cached while another client creates; `openat` relative to a retained directory; follow/no-follow, `..`, mount crossings, loops and permission checks. Separate dentry, object generation, name and handle. |
| Create, link, rename, remove | Concurrent exclusive create; hard link then unlink while open; rename over a held destination; same-inode rename, cross-parent cycle and refusals, rename flags and directory stream observations. |
| Open descriptions, handles, sessions | `dup`/`fork` share offset; separate opens do not. Include `O_PATH`, append, truncate, `O_TMPFILE`, release ordering, lookup reference loss and resource reuse after abort. |
| Data, space, limits | Short reads/writes; partial error; EOF, sparse extents, truncate regrowth and zeroing; `fallocate` modes, seek data/hole, append races, copy ranges, ENOSPC vs quota and delayed errors. |
| Cached, direct and mapped I/O | Read cache with concurrent writes; writeback flush under pressure; pinned mapping racing truncate, `msync`, page faults, direct/buffered aliases and stale cache invalidation. Classify unsupported modes before a mapping or dirty write escapes. |
| Metadata, security and clocks | `statx`, timestamp granularity, killpriv, mode and ownership changes, xattr namespaces, ACL/umask, sticky directories, credentials, capabilities, namespaces and idmapped mounts. State who checks and at what point. |
| Locks, wait and notifications | POSIX vs open-description locks vs flock, blocking cancellation and release, polling and notifications; distinguish change notification from permission to return cached data. |
| Synchronization and recovery | File sync vs dir sync, `fdatasync`, `syncfs`, writeback error reporting across descriptions, flush scope; crash before/after each return, and during recovery. |
| Directory iteration and capacity | Cookie resumption across mutation, `readdirplus` lookup references, statfs reported availability, quotas and read-only transitions. Distinguish unspecified enumeration order from forbidden identity corruption. |
| Administrative and uncommon requests | Classify ioctls, passthrough, DAX, advisory operations, BMAP, export handles, file types and io_uring-facing paths. For an unsupported feature distinguish missing negotiation, kernel fallback and returned errno. |
| Overload and asynchronous lifecycle | Interrupted request, duplicate reply, forced unmount, full queues, foreground work competing with release/forget, late completion after reset. Check both safety and conditional progress. |

## Exit criteria

1. Account for each entry in the pinned FUSE opcode enumeration, init/capability flags, relevant VFS operation tables and guest device feature groups. For each, include source locator, owning layer, state it can observe/change, disposition by carrier and any fallback. An unmapped entry is a gap; an unsupported entry with an explicit observation is not.
2. For every admitted operation specify precondition, permitted results and errors, partial effects, visibility point, races, persistence, retry and reference lifetime. Include calls handled wholly by the kernel and background operations with no caller. Do not prescribe an error priority that the selected profile leaves open.
3. For each common guarantee give at least one history with distinct valid adapter traces and the same client observation. For each carrier-only promise give a counterexample to treating all carriers alike. Separate process kill, guest reboot, host power loss and lost storage.
4. Design an independent trace oracle over *allowed sets* of observations. Kernel-only observations need instrumentation or a stated trusted kernel rule. An observed sequence is a witness, not a proof of all executions. Reserve runtime execution and formalization for later authorized implementation.
5. Keep block as a sibling model: capture sector and flush histories, guest memory/queue ownership and reset boundaries now; never derive a filesystem guarantee from a block request alone. The FPGA role consumes the same defined service contracts, not Linux-specific callbacks.

## Primary reading and local counterexamples

- [The Open Group: rename, Issue 8](https://pubs.opengroup.org/onlinepubs/9799919799/functions/rename.html) and the operation-specific functions in the same edition.
- Linux 6.12 [VFS](https://docs.kernel.org/6.12/filesystems/vfs.html), [FUSE I/O modes](https://docs.kernel.org/6.12/filesystems/fuse-io.html), and [virtiofs](https://docs.kernel.org/6.12/filesystems/virtiofs.html). Enumerate from the tagged kernel source (`include/uapi/linux/fuse.h`, `include/linux/fs.h`, `fs/fuse/`); do not infer exhaustive coverage from the overview pages.
- [VIRTIO 1.2 CS01](https://docs.oasis-open.org/virtio/virtio/v1.2/cs01/virtio-v1.2-cs01.html), especially device types block and filesystem; [QEMU 9.2 vhost-user protocol](https://raw.githubusercontent.com/qemu/qemu/v9.2.0/docs/interop/vhost-user.rst) for the control plane. Distinguish *virtio-blk* (guest device) from *vhost-user-blk* (userspace backend) and from *virtiofs* (guest filesystem).
- Old [FUSE guardrails](../../../docs/FUSE_ADAPTER_CONTRACT_ASSUMPTIONS.md), [native bridge](../../../crates/tidefs-kmod-posix-vfs/src), and [rename/crash scenarios](../../../apps/tidefs-posix-filesystem-adapter-daemon/tests/orphan_tmpfile_rename_crash_recovery.rs) are case generators. For example, `rename_then_crash_target_survives` syncs the renamed file; the [mount harness](../../../crates/tidefs-validation/src/mount_harness.rs) kills a userspace process. That is neither a directory-sync definition nor a host-power-loss test.
