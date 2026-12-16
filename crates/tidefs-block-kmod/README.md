# tidefs-block-kmod

Crate-local orientation for the TideFS kernel block-volume module.

This README is not product, release, successor/comparator, or kernel-residency
authority. Use `docs/KERNEL_RESIDENCY_AUTHORITY.md`,
`docs/KERNEL_RESIDENT_POOL_ENGINE_ARCHITECTURE.md`, `validation/claims.toml`,
and the generated claim registry for those boundaries.

## Source Map

- `tidefs_block_main.rs` is the Linux Kbuild entrypoint. It registers the
  block device and wires Linux request callbacks to the Rust dispatch path.
- `src/device.rs` models the block-device lifecycle and the cargo-side
  request path used by tests.
- `src/dispatch.rs` classifies block operations and sends read, write, flush,
  discard, write-zeroes, and zero-range requests to a `BlockBackend`.
- `src/pool_core_backend.rs` adapts block-kmod dispatch to pool-core logical
  volume operations and contains the self-stacking rejection hook.
- `src/raw_block_file.rs` provides the current file-backed bring-up adapter for
  `/dev/tidefs_pool_member`.
- `src/backend_mode.rs`, `src/ioctl.rs`, `src/lifecycle.rs`,
  `src/open_release.rs`, `src/request_completion.rs`, and `src/timeout.rs`
  hold local policy and lifecycle helpers.

## Kernel Request Path

The Linux module dispatches I/O through the blk-mq `queue_rq` callback used by
the Linux 7.0 Rust-for-Linux block bindings. The supported baseline does not
provide a Rust `submit_bio` operation for `kernel::block::mq::Operations`.

Bio fields, bio segment walking, and page mapping still cross unsafe C binding
boundaries in the Kbuild entrypoint because the supported Rust-for-Linux
baseline does not expose safe Rust wrappers for all of those kernel APIs. Keep
changes to that code close to the local safety comments and scoped unsafe-code
lint allowances.

## Backend Selection

The normal Kbuild path tries to open `/dev/tidefs_pool_member` and register a
pool-backed block device. Registration fails closed when that backend is not
available.

The in-memory `BlockExport` backend is an explicit bring-up and smoke-test
mode, enabled only with `--cfg=tidefs_block_kmod_bringup_backend`. It is useful
for exercising request dispatch, but it is not pool-backed storage evidence.

`PoolCoreBackend` is the source-local adapter for pool-core logical-volume I/O.
Follow the kernel authority docs before changing claim wording around shared
pool-core integration, production readiness, daemon independence, or exported
block-volume behavior.

## Developer Notes

- Keep queue-limit facts in source comments and tests unless a kernel-facing
  operator procedure needs to live in an authority doc.
- Keep runtime inspection recipes in workflow or validation docs, not here.
- Do not add product-claim evidence to this README; update the claim registry
  inputs and authority docs instead.

The narrow read-only pack backend and its module parameters are described in
[the tiered-storage design](../../openspec/changes/design-verified-tidefs/tiered-storage.md#native-read-only-export-of-a-dense-volume-pack).
`tests/pack_image_fixture.rs` builds its input with the userspace volume packer;
`tests/pack_image_guest.sh` consumes that input in a disposable Linux VM.

## Read an exported ordinary singleton volume

Flush and detach the writer before loading the module. Use a whole,
nonremovable block device without partitions. This path requires Linux to
enforce write-open exclusion (`bdev_allow_write_mounted=0`). Do not change
the backing device through another host or a privileged control plane.

```sh
exec 9<"$member_device"
insmod /path/to/tidefs_block_kmod.ko ordinary_member_fd=9 \
    "ordinary_target=$pool/$volume_path"
exec 9<&-
```

A successful attach exposes `/dev/tidefs` read-only with 4 KiB logical
sectors. To release the member, close users of `/dev/tidefs` and unload
`tidefs_block_kmod`. The module admits only supported clean, exported,
uncompressed singleton layouts. Before the Store selects an inventory,
native serial replay is limited to 16 MiB from the start of the Store
record area, including descriptor gaps. This is a replay limit, not a
volume size limit. If the selected serial history exceeds it, attach fails
with `EOPNOTSUPP`; the kernel log names the replay limit. A clean ublk
detach alone does not shorten the selected history.

Native also limits replay of the append suffix after a selected inventory
to 16 MiB. If subsequent ublk writes exceed that limit, prepare the Pool
again. First recover through ordinary `block attach` if necessary, flush,
and detach. With the Pool exported and no live owner, run this command
before loading the module:

```sh
tidefsctl block prepare-native-readonly "$pool/$volume_path" --devices "$member_device"
```

The command retains the selected data and requires free staging space for
an inventory. It does not change volume bytes or make a native device.
The module still enforces its normal layout and data-verification limits.
If the command reports that the Pool was not cleanly exported, recover it
through ordinary ublk before trying native attach. If the inventory cannot
fit, keep using ordinary ublk. The native read-only path does not repair
the member.

## Reopen a closed canonical volume read-only

After the userspace writer flushes and detaches, obtain the expected root
from trusted pool status, and pass an open member FD when loading the module:

```sh
exec 9<"$member_file"
insmod /path/to/tidefs_block_kmod.ko canonical_member_fd=9 \
    "canonical_spec=$pool_id/$member_id/$volume_id/$expected_root_digest"
exec 9<&-
```

Run this in a privileged shell. The IDs are 32 lowercase hex digits each;
the root digest is 64. Use the original local regular member, not a loop
alias. A valid attachment exposes `/dev/tidefs` with 4 KiB logical sectors.
The module denies writes and keeps the lower inode fenced against normal
Linux writers until unload. It pins the admitted pages; this bounded path
supports snapshot-free append-only members and clean, snapshot-free replayable
members. It does not support clustered membership or fall back to raw export.

For a replayable member, the native reader requires matching seal headers for
the newest root and its retained predecessor, complete primary arena data,
and no pending volume intent. It does not repair the member. If attachment
returns `EUCLEAN`, recover the member through the userspace writer, detach
it, then obtain a fresh expected root before retrying. See
`validation/pack-power/run.py --replayable-native` for the cold handoff test.

## Write and flush a clean canonical volume

Stop the old exporter and wait for it to detach. Refresh the expected root
from trusted pool status, then use the read-only member FD as above, with
`canonical_writable=1` added to `insmod`. A successful load takes a new
exclusive lease on the same inode and publishes an ownership generation.
Unload the module before attaching the volume through ublk. Closing FD 9
after load does not release the module's lease.

This path requires a private root-owned ext4 regular file with no group or
other access (for example mode `0600`). It takes the same exclusive `flock`
as the userspace member writer, including through hard links. It assumes the
operator excludes anyone who writes around the lease, including privileged
raw or shared-host I/O; it does not prevent such writes. Live read-only
native views exclude writable open through their Linux inode pin.

The writable profile is append-only and snapshot-free, with a member of at
most 64 MiB and a selected volume whose entire map fits in a single leaf
(up to 55 canonical 4032-byte chunks, with volume capacity aligned to 4 KiB).
It requires both retained descriptor pairs to be healthy and the free suffix
to be clean. Recover an interrupted publication or abandoned suffix with
userspace before retrying—it is not repaired or reused by this path. All
successful 4 KiB writes are stable, and the block device also accepts flush
and FUA. Discard, write-zeroes, indexed writes, and clustered writes are not
supported by this attachment. An uncertain I/O fences the current exporter.
