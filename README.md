# TideFS

TideFS is a pre-alpha Rust filesystem and storage stack pursuing
OpenZFS/Ceph-class reliability and scale. It does not currently fulfill that
target and is not production-ready.

The public `tidefs/tidefs` repository is not a product release. Outsider
interaction remains restricted by `docs/GITHUB_CI.md`; infrastructure and
secrets remain outside it, and `tidefs/tidefs-infra-configuration` remains
private.

## Product Contract

This is TideFS's sole authority for product modes and public surfaces. It
defines the final target, not present support. No mode below is currently
supported. Source plus focused tests through the relevant product surface
establish current behavior. The [product backlog](docs/PRODUCT_BACKLOG.md)
orders work and records what remains. Claims, evidence packets, generated registers, and release verdicts
belong only to publication decisions; they neither establish capability nor
complete ordinary development.

No other document, issue, prototype, crate, daemon, command, test, or automation
may imply a user-facing mode or surface. Changes to the final shape must update
this section in the same review.

### On-disk changes before the first release

TideFS has not shipped a release and is not close to release-ready. Until the
first release, **change TideFS-owned on-disk layouts in place. Do not increment
format or schema version numbers**, including versions embedded in magic strings,
for changes to pools, filesystems, volumes, packs, logs, or other stored records.
Update writers, readers (including recovery and kernel paths), tests, and
fixtures together. Do not add a reader or migration for a superseded development
layout. Transaction generations, object revisions, and fencing epochs still
advance: they identify changes to data or ownership, not changes to its encoding.
See `docs/UNRELEASED_AUTHORITY_POLICY.md` for external boundaries.

### Performance before richer functionality

Before implementing richer functionality, demonstrate that the existing TideFS
path it builds on is competitive. **The minimum target is OpenZFS performance
on representative workloads with equivalent durability.** Passing xfstests is
necessary for the filesystem behavior it covers, but a pass that takes several
times as long as ext4, XFS, or OpenZFS on the same host is not acceptance.

Apply the [performance acceptance gate](docs/TEST_SIGNAL_POLICY.md#performance-acceptance)
before starting the feature and again before accepting it. If the baseline is
missing or the path is too slow, measure and fix that path first. Correctness,
recovery, measurement, and performance fixes may proceed while the gate is
closed. This is a development requirement, not a claim that TideFS meets it.

### Canonical Shape

TideFS is installable host storage software. The finished product manages
operator-selected local storage devices as TideFS pools, then exposes storage
from those pools as mounted filesystems or block volumes. It is local-first:
single-node local operation is a final product mode, not a temporary bring-up
shortcut. Clustered operation is an additional final product mode, not a
replacement for local operation.

The final product object model is limited to:

- Device: a local storage device admitted to, removed from, or rejected by a
  TideFS pool.
- Pool: an imported or importable ownership boundary over one or more devices.
- Filesystem: a mountable namespace allocated from one pool.
- Volume: a block-volume object allocated from one pool.
- Snapshot: a read-only point-in-time state of a filesystem or volume.
- Clone: a writable object derived from a snapshot, if and only if the relevant
  mode admits clone support.

Objects outside that list are not product objects unless this contract is
updated.

The finished product has exactly these user-facing storage modes:

- Local mounted filesystem: one node owns local devices, imports a local pool,
  and exposes a mounted filesystem path.
- Local block-volume export: one node owns local devices, imports a local pool,
  and exposes block volumes.
- Clustered mounted filesystem: two or more nodes use explicit membership,
  ownership, fencing, and recovery rules to expose mounted filesystem access.
- Clustered block-volume export: two or more nodes use explicit membership,
  ownership, fencing, and recovery rules to expose block volumes.

For this contract, local means no peer is required for correct operation.
Clustered means peer membership, ownership transfer, loss handling, and fencing
are part of the product behavior. Mounted filesystem means a path mounted on a
host. Block-volume export means a block device or export endpoint with
documented read, write, flush, barrier, resize, discard, and fencing behavior.

### Product Surfaces

The finished product exposes storage behavior only through these public
surfaces:

- `tidefsctl` for operator inspection and control.
- Mounted filesystem paths for advertised filesystem modes.
- Block device or block export paths for advertised block-volume modes.
- Runtime state for the current owner, peer membership, devices, pools,
  filesystems, volumes, snapshots, clones, and recovery state.

These surfaces are product carriers only when they exercise the real
implementation path. Internal crates, helpers, fixtures, harnesses, protocols,
on-disk details, daemons, kernel modules, background workers, and automation
endpoints are not public interfaces merely because they exist.

### Required Final Behavior

Every finished mode above must define its supported, refused, and failure
behavior before that mode can be treated as part of the product. Silent
best-effort behavior is not a product contract. Each mode must have explicit
answers for:

- Device admission, rejection, identity, ownership, loss, replacement, rebuild,
  removal, and offline handling.
- Pool create, import, export, destroy, device membership, degraded import, and
  refused import behavior.
- Filesystem create, mount, unmount, destroy, capacity limit, reserve, snapshot,
  restore, and reclaim behavior for mounted filesystem modes.
- Volume create, open/export, close/unexport, destroy, capacity limit, resize,
  snapshot, restore, and reclaim behavior for block-volume modes.
- Clone behavior, either supported and tested or explicitly refused in each
  mode.
- Crash recovery to the last committed root, or an explicit integrity or media
  failure when recovery cannot be completed.
- Integrity verification using checksums or equivalent end-to-end protection,
  plus operator-visible scrub and repair outcomes.
- Mounted filesystem durability boundaries for writeback, page cache, `fsync`,
  `fdatasync`, `mmap`, rename, link, unlink, truncate, and directory updates.
- Block-volume durability boundaries for flush, FUA or equivalent barriers,
  resize, discard, fencing, and ownership transfer.
- Local and clustered accounting from live state, not stale declarations.
- Operator-visible truth for current ownership, peer health, offline devices,
  rebuild progress, scrub findings, blocked operations, refused operations, and
  recovery state.
- Kernel-resident data paths where the product claims kernel-resident behavior;
  user-space shims do not satisfy those claims.
- Repeatable tests through the relevant product surface for each supported,
  refused, and high-risk failure behavior.

### Exclusions

The product contract also excludes interpretations that would make the target
ambiguous:

- TideFS is not defined as a cloud service, hosted control plane, or appliance.
- TideFS is not cluster-only; local operation remains a first-class product
  mode.
- TideFS is not a generic object store, key-value store, database, backup
  product, orchestration platform, or Kubernetes storage product.
- TideFS does not include a browser UI, REST API, multi-tenant control plane,
  remote management service, package repository, installer appliance, or hosted
  telemetry service as final product surface.
- TideFS is not production-ready.
- TideFS does not claim matching OpenZFS or Ceph behavior.
- TideFS is not POSIX-complete.
- TideFS does not claim a final distributed operator UAPI.
- Unreleased data formats and control surfaces do not carry compatibility
  promises except for a named, tested external ABI, protocol, or operator-owned
  data set.
- Separate requirements, roadmap, status, or vision Markdown roots must not be
  created for this same product story.

## Current Development Direction

The first pilot targets one local, single-node mounted-filesystem carrier:
`tidefsctl` creates or imports a pool and creates one filesystem; the actual
POSIX/FUSE path mounts it; real file and directory I/O exercises storage;
`fsync`/`fdatasync` and rename durability are observed; the process stops or
crashes; the pool reopens; data and metadata are read back through the mount
with integrity verification; truthful status is inspected; the filesystem
unmounts; and the pool exports and reimports.

This sequence is an acceptance target, not present support. The mounted path
remains a development harness until the full lifecycle passes focused boundary
tests. Block-volume, kernel-resident, and clustered modes follow unless a
demonstrated safety prerequisite requires earlier work.

For this pilot, `tidefsctl pool import` starts the userspace owner and its
root FUSE carrier. Mounted
validation creates regular-file device pools through `tidefsctl pool create`
and exercises that same carrier; the daemon binary has no separate local mount
or smoke carrier. Ordinary development is selected by this contract, current
source, and the [product backlog](docs/PRODUCT_BACKLOG.md); publication claims
do not select or block that work.

On Linux, ordinary local `tidefsctl pool create <pool> --devices <dev>...`
starts the FUSE owner and mounts the root filesystem before reporting
success. Use `<pool>` for its root filesystem and `<pool>/<path>` for a named
dataset, for example `tidefsctl fs list-props tank` or
`tidefsctl fs list-props tank/projects/app`. A snapshot of the root is
`<pool>@<snapshot>`. Dataset paths preserve every supplied component:
`<pool>/projects/app` and `<pool>/app` are distinct names. With no explicit
limit, a device-backed mount uses the pool's live
usable capacity rather than a fixed filesystem size. It prints the mountpoint. Set `TIDEFS_ROOT_AUTHENTICATION_KEY_HEX` first and keep
that same key for later mounts. To choose the mountpoint, pass `--mountpoint`
with a new directory path whose parent already exists. Use `--no-mount` to
create an exported pool for offline work or a separate block-volume workflow. Pool creation checks TideFS metadata but does not scan or clear
unused space. Use `--zero` to explicitly overwrite every byte of the fresh
members with zeroes before initialization. Both modes refuse conflicting
TideFS metadata; `--zero` also refuses any existing TideFS pool labels. Zeroing
is not a secure-erase guarantee.

With the development-only canonical regular-file create path, `--zero`
initializes the whole new append-only member and syncs it before writing
labels. It never writes an existing path and is not accepted with other
canonical member formats. It is optional: without it, unused space remains
sparse. The full write costs time and backing space at creation; a failed
initialization can leave an unlabeled file, not a usable pool.

On a live local FUSE pool, `tidefsctl filesystem create <pool>/<path>`
mounts the new filesystem at its path under the mounted parent filesystem.
For example, `<pool>/projects/app` mounts at `<pool-mount>/projects/app`
when `projects` is mounted at its default location. A mount refuses to hide
existing files. `tidefsctl dataset list` shows the mountpoint and capacity of
each mounted filesystem. Use `--no-mount` to leave the filesystem
unmounted. Use `filesystem mount <pool>/<path> <empty-dir>` to attach it
through the imported userspace owner, and `filesystem umount <pool>/<path>`
to detach it without exporting the pool. A busy mount refuses unmount.
For a pool started by `pool import` or `pool create`, use the bare pool
name with `filesystem mount` or `filesystem umount` to operate on its root.
Unmount its child mounts first. Default import restores filesystems created
with automatic mounting enabled; an explicit mount attaches only its target. Creation against exported devices only edits the catalog.

`tidefsctl pool export <pool>` unmounts its filesystems and stops the FUSE owner.
If that owner is serving a named ublk volume, export refuses before unmounting.
Close the block users, run `tidefsctl vol detach <pool>/<volume>` for each
attached volume, and then retry export.
If no owner is running and you export with `--devices`, supply every current
Pool member. `--force` does not bypass this check.
Use `pool export --json` to read the result in a script. Only the live
userspace owner reports `shutdown_completed`; an offline export reports the
result of the label operation, not a shutdown.
To reopen an exported pool, set the same authentication key and run
`tidefsctl pool import <pool> --devices <device>...`. This starts the
userspace owner and mounts the root filesystem. Use `--mountpoint <path>`
to choose the destination; otherwise the command reports the private
runtime mountpoint. Use `--no-mount` to start the owner without mounting a
filesystem. The pool stays imported, answers `pool status`, and can be
exported without a mount. Repeating an import does not change existing mounts
or the owner's access mode. If the pool already has a writable owner,
`pool import --read-only` refuses. Export it before importing read-only.
For a local raw `erasure=2+1` filesystem pool, a clean export from its
mounted userspace owner can also support `pool import --read-only` with the
two surviving devices explicitly listed. The survivors must still prove the
same exported root. Scrub reports incomplete protection until all members are
back. An offline label-only export does not create this evidence. This does
not allow a degraded writable import, rebuild, or import after an arbitrary
interrupted write. If the read-only import refuses, restore the complete
roster rather than trying to force it.
If the pool has a mounted filesystem, `pool import --no-mount` refuses
without unmounting it. Use `filesystem umount` to detach the mounts first.
A failed automatic startup leaves an explicit `--mountpoint` directory in place.
After an ordinary userspace owner dies, you can retry import with explicit
devices. If it reports delegated member I/O in flight, retry after that I/O
drains. Import does not override a live owner's claim.
If read-only import reports a missing automatic mount directory, retry with
`--read-only --no-mount` and omit `--mountpoint`. For background import, check
the log named in the error. Then use `tidefsctl filesystem mount <pool>/<path>
<empty-dir>` with an existing empty host directory. The explicit mount inherits
read-only access.
`--owner userspace` is the explicit form of the default.

For native VFS validation, `--owner kernel` (also `native`) selects a
separate kernel owner. This is not the FUSE pilot. On a test host, boot the
matching packaged Linux kernel and load its TideFS VFS module. Use a clean
exported test Pool on one plain block device and the same root authentication
key used to create the filesystem. The kernel refuses Pools using named packs.
TideFS does not fall back to FUSE if the kernel refuses the request.

For example, to mount the `home` filesystem of the exported Pool `tank`
read-only, run the commands as root. Replace `/dev/DEVICE` with its exact
member device and use an existing empty `/mnt/native`:

```sh
tidefsctl pool import tank --owner kernel --read-only --no-mount --devices /dev/DEVICE
tidefsctl filesystem mount tank/home /mnt/native --owner kernel --read-only
```

Unmounting does not release the Pool. Unmount all its filesystems before
exporting it:

```sh
umount /mnt/native
tidefsctl pool export tank --owner kernel
```

Kernel export refuses while a native mount is active and does not accept
`--devices` or `--force`. Import requires `--no-mount` and one of
`--read-only` or `--range-writes`. For the bounded write path, see the
[native VFS validation](validation/ordinary-native-vfs/README.md) for its
tested operations and recovery limits.

To serve a block volume through the imported pool owner, run
`tidefsctl vol attach <pool>/<volume>` in the foreground. In a separate
terminal, `tidefsctl vol detach <pool>/<volume>` requests a normal stop
and waits for the selected device to drain and close. Both local attach
modes require a Linux ublk driver that advertises `TRY_STOP_DEV`: without it,
attach refuses instead of exposing a disk that cannot stop safely. Close
block users before detach; a busy disk stays attached. Neither operation
changes the mount state or exports the pool.

Use `pool import --no-mount` and `vol attach` for a userspace pool with no
mounted filesystems. In the separate standalone block-owner mode, start
`tidefsctl block attach <pool>/<volume> --devices <device>...` in the foreground.
While it serves the Pool, use `tidefsctl vol attach <pool>/<other-volume>` for
additional volumes. If the original volume is read-only, the standalone owner
opens the Pool read-only: it does not repair the members, and additional
attachments are also read-only. For writable sibling volumes, start with a
writable original volume or use a writable imported Pool.
`tidefsctl pool status <pool>` shows the Linux device path for each attached
volume. Before exporting the Pool, close block users and detach the additional
volumes. The original disk can recover in place
after owner loss in the same boot; attach the original volume first with its
members, then attach the other volumes by name and reopen their new devices.
An already-open descriptor on an old sibling disk does not follow the volume.

If a snapshot capture on a canonical ublk writer times out, check the
snapshot on the same attachment before retrying. Use the snapshot ID,
job socket, and attachment instance from the capture command:

```sh
tidefsctl block snapshot-status "$snapshot" --socket "$socket" --instance "$instance" --json
```

The report says whether the snapshot is present at the observed root and
gives its captured generation when present. It does not rerun the capture
or identify which request created the snapshot. If the owner is still busy,
retry the status check, not the capture. If the original attachment is gone
or fenced, use offline snapshot inspection once the member is detached.

On a writable single raw member, the original standalone ublk attachment
can select a directory and move raw allocations to a sealed local pack
without closing the block device. Use an existing, absolute directory that
only the Pool owner can write, on a filesystem that supports fs-verity.
Use a dedicated directory and let only TideFS change its contents. Keep the
directory mounted at that path for future imports. The Pool refuses a
backing filesystem whose block graph contains ublk, a Linux Network Block
Device (NBD), or a disk from a Linux iSCSI session. This includes another ublk
attachment of the same Pool.

```sh
tidefsctl block local-packs tank/data --json status
tidefsctl block local-packs tank/data configure /srv/tidefs/tank-packs --instance "$instance"
tidefsctl block local-packs tank/data move 2 --instance "$instance"
tidefsctl block local-packs tank/data coalesce 2 --instance "$instance"
```

Set `instance` to the value from `status`. The move considers one logical
1 MiB chunk (zero-based). It refuses if the volume has unflushed writes.
On a busy reply, retry explicitly. If a reply is lost, check status first.
If `publication_requires_reopen` is true, the owner has fenced publication;
recover the Pool before issuing another mutation. `moved: false` means no
eligible raw allocation remained in that chunk.

`coalesce` gathers the surviving packed ranges of one chunk into a new pack.
One turn reads at most four source packs and writes at most 256 KiB. If
all sources don't fit either limit, the owner starts with the packs that
have the fewest distinct retained bytes and only takes those that fit. It
requires space for the new pack and leaves omitted packs, raw ranges,
and holes unchanged. The returned `retirement_candidates` are the former pack
keys, not a guarantee that you can retire them. An empty list means no
coalescing took place. If coalescing reports an unknown result, run
`status` on the same attachment before retrying. Match the attachment
instance and coalescing turn from the error to the turn in `status`.
A match reports the former keys without another coalesce. Status keeps
the most recent turn that returned retirement candidates. A no-op doesn't
replace it, and a new attachment starts without one.

To free backing space, pass the pack's 64-digit hexadecimal custody filename
to `tidefsctl block local-packs tank/data retire "$key" --instance "$instance"`.
The Pool refuses while any volume, snapshot, or open reader can name the pack,
or if the graph is too large to check in one turn. Retry the same key after
releasing references. If a failed move left a sealed staging file, pass its
64-digit filename to the same command. The Pool requires that the key match
its exact contents and that this be the inode's only name. `retired: false`
means neither name remained. Do not remove files by hand. The Pool cannot yet change the selected directory,
coalesce across chunks, or schedule cleaning automatically.
These commands do not apply to FUSE, native, mirror, S3, or cluster owners.

Run `tidefsctl pool list`, `tidefsctl pool status`, or `tidefsctl dataset list`
without a name to inspect live userspace pools on this host.
`filesystem list` and `volume list` provide the corresponding typed views.
Aggregate inventory allows five seconds for each connected owner to reply.
If an owner times out, the command keeps the other rows, reports the error,
and exits nonzero. The three dataset listings also use that deadline for a
single live Pool selected with `--pool`. If its reply times out, the command
reports the error without listing any datasets.
A busy FUSE writer does not block dataset listing. The list still shows
committed datasets and their mountpoints; it shows `-` (JSON `null`) when
current space usage and availability cannot be sampled. Use `pool scan
--devices` for offline device discovery rather than expecting exported pools in
live inventory.

Live userspace `pool status` reports identity and topology even when a capacity
measurement fails. Text marks the failed measurement unavailable; JSON gives
it a `null` value and reports the reason under `carrier_statfs_error` or
`physical_capacity_error`. A successful status query does not certify data
integrity; use scrub to check it.

On a live FUSE owner, `tidefsctl pool status tank` also reports payload
read-cache activity since import (`mounted_read_cache.activity` with `--json`).
The `mounted_read_cache.retired_activity` field shows the part of that
total contributed by closed mounts. It is also available with
`--cache-only --json`.
`hits` and `misses` count daemon probes, not application reads: Linux page
hits and reads that bypass this cache count as neither. `hit_bytes` counts
bytes served, even for short reads. `miss_requested_bytes` sums the lengths
of probes that miss, before the read result is known. A miss can return fewer
bytes at EOF or fail, so this counter is not bytes served or member I/O.
Older owners omit it. `fills` and `fill_bytes` count accepted
whole files and partial read windows. `fill_bytes` counts logical bytes
accepted, including compact zero files. `refused_fills` counts rejected
attempts. A first partial read makes no fill attempt. `evictions` and
`evicted_bytes` measure capacity removals. `sibling_evictions` counts the subset displaced by
another dataset in the same Pool. `invalidations` counts entries discarded by
explicit invalidation or a cache clear. Payload byte counters exclude
table overhead.

For frequent polls, use `tidefsctl pool status POOL --cache-activity-only --json`.
It also reports `mounted_getattr_cache.activity` for daemon GETATTR
reply-cache probes. Engine inode ARC lookups have separate counters.
Each cache reports its own `sampling` coverage. If one cache lacks a live
or retired sample, its `activity` is `null`; the other cache can still
report a complete sample. Older owners can omit `mounted_getattr_cache`.
Use `pool_uuid` and `mounted_read_cache.import_id` to identify both
counter series before taking deltas.

To sample one live FUSE import from a single CLI process, run:

```sh
tidefsctl pool status POOL --cache-activity-only --json --watch-ms 1000
```

Replace `POOL` with the imported Pool name. The watch emits one JSON
object per line and accepts intervals from 20 to 60,000 milliseconds.
It preserves coverage and `null` activity for incomplete samples.
After selecting the Pool, the watch skips retryable busy polls and, on
Linux, polls that cannot connect because the owner's queue is full.
Skipped polls emit no JSON. The next record reports cumulative counts
since the watch began in `cache_watch.skipped_owner_busy` and
`cache_watch.skipped_queue_full`. An incomplete sample is still a
sample, not a skipped poll. Other refusals, connection failures, and
import ID changes stop the watch with a diagnostic on stderr. On Linux,
closing the output pipe between samples stops the watch without waiting
for the next scheduled poll. Restart
the watch after reimport; do not extend the old counter series.

Each watch record includes `cache_watch.elapsed_ns`, the monotonic time
since polling began, and `cache_watch.poll_ns`, the time spent fetching
and validating that record. To estimate a rate, divide a counter delta
by the difference in `elapsed_ns` (converted to seconds) between
complete samples from the same watch. Elapsed time includes skipped
polls. These are CLI timings, not owner timestamps. A slow poll makes
the rate less precise. One-shot status omits `cache_watch`.

To diagnose a rise in `refused_fills`, compare these counters over the
same interval. `scan_bypasses` counts whole-file fills the owner skipped
to protect hot files. If the Pool governor denies the extra space for
an ordinary refill, the requesting mount records one of three outcomes:

- `pressure_deferrals`: the owner waits for another read of the same
  file or range before asking a sibling to give up space.
- `pressure_retry_failures`: the read repeated, but the owner couldn't
  get space. The sibling mounts may be busy or have no suitable victim.
- `sibling_grants`: a sibling gave up an entry. `sibling_grant_bytes`
  counts the increase in the recipient's charge, including table growth
  and subtracting the space it reclaimed locally.

Deferrals and failed retries count toward `refused_fills`. Other failures,
such as a refused window extension, can also raise that total. The donor
records `sibling_evictions`. It can give up more bytes than the recipient
needs.

To see how much work partial copies serve, check `window_hits` and
`window_hit_bytes`. For admission, check `window_fills`, `window_fill_bytes`
and `window_refused_fills`. These counts are part of the corresponding
Pool totals. A short read from a whole file counts as a whole-file hit.
A cached header counts as a window even though it starts at offset zero.

To see which datasets benefit, check
`mounted_read_cache.datasets[].mount_activity` or the `active mounts`
line in text status. Each dataset with a payload charge shows the same
counters for its current mounts. A remount starts fresh. The Pool total
keeps the previous mount's activity, so the rows need not add up to the
Pool total. A `null` value means the owner couldn't match a complete
sample to that charge.

To see which datasets hold the bytes, check
`mounted_read_cache.datasets[].mount_residency` or the `mounted payload`
line under each dataset. The fields match `mounted_read_cache.residency`.
For example, `zero_chance_bytes` shows how much payload the owner can
evict on its next visit to those entries. On a quiet Pool, add
`whole_file_bytes`, `window_bytes` and `table_bytes` to check a dataset's
`retained_bytes`. During I/O the charges can change between samples.
A missing mount sample gives `null` in JSON or `unavailable` in text.

To measure how long the owner takes to reach a cache decision, sample
`mounted_read_cache.activity` twice during the same import. Divide the
increase in `hit_probe_ns` by the increase in `hits` to get mean
nanoseconds per hit. For misses, use `miss_probe_ns` and `misses`. Skip
intervals with no matching probes or saturated counters.

Timing starts at read dispatch and includes handle checks, lock waits
and the generation check. It ends after copying a hit or recording demand
on a miss. It excludes any subsequent engine read, access time update
and FUSE transport. Concurrent probes can overlap.

On a local Linux Pool with a managed FUSE owner, check `host_io` in
`tidefsctl pool status POOL --json`. The `tidefsd POOL` process owns
publication. `provider_pid` identifies the `tidefs-io` service shared by
participating owners on this host. A missing `host_io` section means
this owner does not report that service. `lost` means the import has lost
its connection or custody. Do not retry a write on the assumption that
an interrupted operation had no effect.

Each lane reports slots for this import, how many are held, and the count
of terminal replies. Slots aren't threads. A `write_input` reply covers
preparation, a `write` reply can cover an independent member transfer,
and a `barrier` reply can cover one step of publication. No count proves
that a particular application write succeeded or reached durable media.
For reads, distinguish `member_terminal` from `window_terminal`: the
latter includes projections without a new member read. `primitive_pressure`
reports ordinary worker charges, outstanding foreground work and whether
eligible transforms deferred, started a batch or reused workers.

In `mounted_read_cache.activity`, a busy observation can now mean a
queued retry. Avoid deriving worker counts or a fallback rate from the
older `fixed_reads_inline_*` counters. For the routing and durability
limits, see [foreground storage](docs/design/foreground-storage-redesign.md#succession-design-and-acceptance).

To check whether direct-read workers reuse metadata, look for `pinned
manifest cache` in `tidefsctl pool status POOL`. JSON reports the Pool
sample in `mounted_direct_manifest_cache.pool` and active filesystem
rows in `datasets`. `hits`, `misses`, and `fills` count manifest reuse,
fetch attempts, and admitted entries, not payload-cache hits. The Pool
counts since import; each dataset counts since attachment. Unmounting
a child removes its row without clearing the Pool's activity.
`retained_entries` and `retained_bytes` show charged manifest buffers,
including buffers kept alive by a pending worker. Those bytes are already
included in `mounted_inode_cache.retained_bytes`; don't add them again.

To see how many files share read history, check
`mounted_read_cache.history` or the `read history` line in text status.
`detailed_files` counts files with detailed histories. `summary_files`
counts the other files the owner remembers. Compare `summary_slots`
with `summary_capacity` to see how many of the eight slots per mount
are in use. For example, 28 files can share two slots.

To see which reads could ask a sibling for space on a retry, check
`refused_files` and `refused_windows`. These gauges count requests the
owner still remembers after a budget refusal. Repeating the same request
doesn't add another entry. In contrast, `activity.refused_fills` counts
failed attempts since import, including scan bypasses.

Compare `refusal_groups` with `refusal_capacity` to see how many of the
four groups per mount are in use. For example, eight matching windows
on neighboring files can count as eight `refused_windows` but just one
`refusal_groups` entry. The owner doesn't reserve space or schedule
retries for these requests.

To see whether a full table loses requests, check the change in
`mounted_read_cache.activity.refusal_history_losses`. Replacing a group
with eight live requests adds eight. Grants, invalidations and resets
don't count. If losses and `pressure_deferrals` rise together, the owner
may be forgetting requests before readers return. Check `evictions`
separately for loss of cached data.

To identify the dataset, look for `dataset_id`, `mount_history` and
`mount_activity` under `datasets[]` for mounts with a payload charge or
`uncharged_history[]` for mounts with live hints but no charge. In text
status, look for `uncharged history` and `uncharged activity`. An empty
`uncharged_history` list means no such datasets. A `null` value means
the owner couldn't sample all mounts. Charges and history can change
between samples. To check for cached file data, use `residency`.

For other uncharged datasets that still have read counters, use
`mounted_read_cache.uncharged_activity[]`. Each row shows
`dataset_id` and `mount_activity` for the live mount. These rows report
no residency or charge. `[]` means no such datasets; `null` means
the Pool could not collect a complete sample.

To check whether the owner remembers enough files, compare these
counters under `mounted_read_cache.activity` or a dataset's
`mount_activity`:

- `window_summary_repeats` counts misses where a saved summary helped
  the owner recognize a repeated read. The owner still needs the file
  bytes. A match doesn't guarantee a fill.
- `window_summary_replacements` counts times the owner replaced a
  summary because all eight slots were full. A replacement can lose
  history for several files without evicting cached bytes. Check `evictions` and
  `window_displacements` for loss of resident data.

To check whether readers return to displaced ranges, compare these
`mounted_read_cache.activity` counters over the same interval:

- `window_displacements` counts fills that replaced a distinct range
  in an entry with at least three windows. These fills reuse storage
  and don't count as whole-entry evictions.
- `window_history_misses` counts misses at offsets the owner remembers
  displacing. The owner still needs to read the bytes. A retry can add
  another miss without a fill, so don't treat the ratio as a hit rate.
- `window_trims` counts packed entries reduced to their two preferred
  pages under byte pressure. `window_trim_bytes` counts the charge freed
  before the new fill, including the eight-byte bitmap. A trim leaves
  the pair in the cache and doesn't count as an eviction.

To see what the Pool holds now, check `mounted_read_cache.residency`.
`whole_files` counts complete files and `whole_file_bytes` counts their
charged payload. `zero_files` counts compact all-zero files within
`whole_files`. `zero_file_logical_bytes` sums their file lengths and adds
nothing to the charged payload. Each compact file still uses a table slot.
The owner can use this form for a complete read of 4–128 KiB after checking
every byte, when a slot and any additional table space are available. The
first fill still uses the normal read and integrity checks. `windows` and
`window_bytes` cover partial copies, including headers. `table_bytes`
counts the retained index, including page bitmaps, and the eviction
queue. Unmounting a child drops its entries from these totals but
preserves its activity counters.

Use `one_window_entries`, `two_window_entries` and `three_window_entries`
to count entries with up to three windows. `cluster_entries` counts
entries with four to 128 windows. `cluster_windows` counts the windows
in those entries. For example, `cluster_entries=1` and `cluster_windows=8`
means eight windows share one eviction decision.

Under `mounted_read_cache.residency`, check `large_windows` and
`large_window_bytes` for windows larger than 4 KiB. These are subsets
of `windows` and `window_bytes`. Don't add them to the totals. Eight
64 KiB windows contribute eight windows and 524,288 bytes. Whole files
and bitmap storage contribute nothing to these two fields.

At the local byte limit, the daemon can trim a referenced entry at the
front of the eviction queue. It keeps two windows and spends one chance.
A trim must cover the incoming payload and table growth without freeing
more than twice the payload size. A later request for one of the dropped
pages must fetch it again.

On an explicit read-only local import, Linux can keep clean pages across
buffered reopens. With `noatime`, writeback off and FUSE 7.35 or later,
Linux can also skip the per-close flush for those readers. Direct I/O
still sends flushes. The owner releases each handle on final close.
Strict mode and writable imports keep the existing close policy.

On ordinary local Linux FUSE mounts, the kernel manages advisory locks.
BSD `flock` and POSIX record locks on the same inode do not conflict with
each other. This does not provide advisory locking across clients.

Linux supplies the default readiness mask for regular files on ordinary
local mounts. `poll()` and `select()` report normal read and write readiness
independently of the descriptor's access mode; the read and write calls still
enforce that mode. Guest and clustered frontends retain daemon replies.

On a writable local Linux FUSE mount with `dev`, character-device metadata
is usable by the kernel. A mounted 1:3 node behaves as `/dev/null`, including
after clean reopen. Mounting the same filesystem with `nodev` preserves its
type and device number but refuses to open it. Guest and clustered special
nodes are not qualified by this check.

A read-only local Linux FUSE filesystem with `dev` can still open existing
character devices read-write. `/dev/null` accepts positioned, truncating, and
append writes, and `/dev/zero` returns zeros. The same mount refuses ordinary
file creation. This does not make filesystem metadata writable.

On a child filesystem attached to a local Pool, the daemon can serve a
short final page from a complete file. It checks the whole inode for
changes, including writes beyond the requested range. Closing a buffered
read-only handle can leave the copy in the child's cache. The charge
stays with that dataset. The child doesn't ask Linux to keep pages on
reopen, even when you attach it read-only.

On a local buffered `noatime` mount with writeback caching off, the daemon
can retain a window instead of a whole file. A read-only handle must
repeat a miss at the same offset, length and generation. The daemon
keeps detailed miss histories for four files per mount. Eight smaller
summaries remember the header and up to three interior ranges of the
same length for other files. A 4 KiB header can accompany larger reads.
Each summary costs 32 bytes and holds no file data.

For files with at most one interior range, the daemon can use one
summary for up to 32 neighboring inode numbers. The header, range and
generation must match. Each file has its own bit. Changing a file
clears its bit without affecting the others. Files with several interior
ranges still need separate summaries.

For files with one interior read and no header, the daemon can also
store different offsets for up to eleven neighboring inodes in one
slot. The read lengths and generations must match. This layout covers
starts at 4 KiB intervals from 4 KiB through 1,020 KiB.

For aligned power-of-two reads from 4 KiB through 128 KiB, each detailed
history can track 128 positions. Each position covers one request of
that size. The first pass records the offsets. On the second
pass the daemon can retain the bytes. The span moves to include new
misses and drops offsets that no longer fit. These misses count as
`window_history_misses` only if the owner remembers displacing the page.

Two disjoint ranges can share one entry if they have equal lengths or
if the first is a 4 KiB header and the second has a power-of-two length
from 8 KiB through 128 KiB. Only the second range of a mixed pair counts
toward `large_windows`. A new body of the same length can replace it
without evicting the header.

The owner can keep the header with several larger ranges when each
range starts at a multiple of its length. The ranges must have the same
length and fit in 128 positions. The 1 MiB payload limit includes the
header. If the owner trims the group under pressure, it keeps the header
and the preferred body range.

For two interior ranges, the start offsets must be at most 65,535 pages
apart (4 KiB per page). This distance limit doesn't apply if one range
starts at zero. The second range needs room in the dataset and Pool budgets.
If it doesn't fit, the first range stays. The two ranges count as two
windows in `pool status`. A read can span both windows if they touch
in the file and together cover the request. Reading across a gap still
misses.

If a reader cycles through three disjoint interior ranges, the daemon
can retain all three in one entry. They must have the same length and
generation. For power-of-two reads from 4 KiB through 128 KiB, one
of the three ranges can start at zero.
Consecutive starts in file order must be at most 255 pages apart.
The third range needs fresh credit. Otherwise the daemon can
replace one half of a compatible pair in place. It keeps the half that
served the last nonempty hit. This replacement needs no extra credit.

When one of three ranges moves, the daemon can reuse the same storage.
It keeps the two distinct windows where the last nonempty hits started.
The new range must still fit the length, generation and distance limits.
A fill alone doesn't give it priority over the two retained windows.

Each file hint can remember up to eight offsets displaced from an entry
with at least three windows. Reading one again still counts as a miss, but the
daemon can keep the freshly verified bytes on that first return. It
forgets these offsets when the entry leaves the cache or the hint,
generation or request length changes. A one-pass scan adds no offsets
to this history.

For repeated or displaced reads the daemon can pack up to 128 windows
or 1 MiB of payload per entry, whichever comes first. The windows must
have the same power-of-two length from 4 KiB through 128 KiB. Each must
start at a multiple of that length. For example, an entry can hold
128 pages of 4 KiB or eight ranges of 128 KiB.

Each new window needs room in both budgets. Packing four windows of
equal length or two larger ranges with a 4 KiB header needs a bitmap. It costs eight bytes for up to 64 positions, or 16 bytes
if the windows span more than 64 positions. If the owner can't pay for
a wider bitmap, it keeps the existing windows. It can still replace a
window within the current bitmap. A read across a gap misses even if
both sides are in the buffer.

The start must be 4 KiB aligned and below 16 TiB. A cached header
starts at zero but cannot establish the file size. Requests outside
the cached ranges go back to the filesystem. Windows and whole
files share the payload budget.

A managed mount starts with room for up to 256 entries. A one-time
scan cannot raise that limit. After 256 cold whole-file replacements
without spending eviction chances, the owner can add a slot for each
returning file, up to 1,024 entries. It needs a cold entry at the
front of the queue and spare Pool and dataset credit
for the copy and tables. If the owner can't pay, it tries normal
replacement. An invalidation above 256 also removes the extra slot.

Check `mounted_read_cache.activity` for the Pool totals since import.
For an active dataset, check `datasets[].mount_activity`:

- `slot_expansions` counts extra slots the owner funded and filled.
  These fills also count toward `fills`.
- `slot_fallbacks` counts attempts that went back to normal replacement
  because the owner couldn't allocate the tables or pay for the slot.
  Replacement can succeed, so a fallback need not increase `refused_fills`.
- `file_history_losses` counts evicted inode numbers the owner forgot.
  The owner keeps two groups of inode numbers in each history pair.
  A third group can displace several numbers at once. A forgotten
  file might return without qualifying for an extra slot. This counter
  doesn't tell you whether it returned.

For current occupancy, compare `whole_files`, `whole_file_bytes` and
`table_bytes` in `datasets[].mount_residency`.

Under pressure, a nonempty payload hit lets that entry skip one turn
in the eviction queue. An entry can earn up to two turns. A file that
serves frequent reads can survive a scan that touches the other entries
once. Without more hits, the file loses that protection.

In `mounted_read_cache.residency`, `zero_chance_bytes` counts payload
that the queue can evict on its next visit. `one_chance_bytes` and
`two_chance_bytes` count payload that can skip one or two visits.
Both halves of a paired entry share the same count. These three values
add up to `whole_file_bytes` plus `window_bytes`. They exclude tables.

If a whole-file fill would exceed a managed mount's entry or byte
limit and each entry has two chances, the owner can skip the fill.
The owner skips at most as many fills as it has resident entries.
For example, a mount with 127 hot files can skip 127 fills before
normal replacement resumes. These reads count as misses and
`refused_fills`. A repeat of the last skipped file at the same
generation and length can compete for space. A skipped fill cannot
take credit from another mount.

At the entry limit, the owner also checks for a run of two-chance
entries at the front of the queue followed by entries with no chances.
If the first run is longer, the owner can skip the difference in fills.
For example, 224 hot entries followed by 32 cold ones allow 192 skips.
The remaining 64 fills in a 256-file scan can replace the cold entries
twice. With free entry slots, the owner still requires two chances on
all entries before skipping a fill at the byte limit.

When a new whole file replaces one entry at the entry limit, the
owner keeps recent fills behind older files that just spent a chance.
This keeps older files from displacing the first new fills during a
change of working set.

To see how many fills the owner skipped to protect the hot set, check
`mounted_read_cache.activity.scan_bypasses`. For an active dataset,
check `datasets[].mount_activity.scan_bypasses`. These counts are part
of `refused_fills`. A rise in both by the same amount means the owner
skipped those fills for scan protection. Other refusals can have several
causes, including a lack of credit. In the same activity reports,
`scan_bypassed_fill_bytes` sums the candidate whole-file payload sizes
for those bypasses. It measures the payload offered to the cache, not
bytes read from storage or I/O saved. Unmounting a dataset keeps its
contribution in the Pool total and reports it under `retired_activity`.

When a managed mount cannot fund a copy, the first refusal leaves all
datasets untouched. A repeat for the same inode, generation and range
can take one unreferenced entry from a larger sibling. The entry must
cover all extra bytes and leave the donor at least as large as the
recipient. For a window, the entry must also fit within twice the
additional charge. Busy mounts and unsuitable entries are skipped.
Each mount keeps four groups of refusals. Whole files from the same
cache generation can share a group. One group can track up to 32
neighboring inode numbers at a common length, or up to 15 at different
lengths. The second layout requires exact multiples of 512 bytes from
512 to 130,560 bytes.

Windows share a separate group when their length and cache generation
match. At the same starting page, one group can track an aligned block
of 32 inode numbers. At different starting pages, one group can track
11 neighboring inode numbers if each start falls on pages 1 through
255. The owner keeps headers and larger starting pages in the first
layout. A window at offset zero cannot qualify a whole file for a grant.

Each file must repeat its own refused read. A new range replaces that
file's old hint, and invalidation removes it. When a sibling funds a
copy, the owner removes only that file's hint. Two windows from
different files can both get space on the same pass. The owner checks
each donor and charges each copy separately. A fill from local credit
clears all four groups.
The read still returns the verified data even when no copy fits.

`mounted_inode_cache.activity` reports inode lookups across the Pool's
filesystems. `t1_hits` (recent) and `t2_hits` (frequent) count resident
records served. A `b1_hits` or `b2_hits` signal means only a record of a
previous eviction remained. These lookups count as `misses`, **not**
`hits`. `budget_refusals` counts rejected inode ARC budget requests,
not failed filesystem operations. `pressure_replacements` counts the
subset that still admitted the incoming record by evicting a clean
record in the same dataset. Each such replacement also counts as one
insertion and one eviction. The memory totals also cover other
inode-related caches; the lookup counters cover only the inode ARC.

On an explicit read-only local import with `noatime`, the owner can
reuse a `GETATTR` reply for the profile's attribute lifetime. The table
shares the inode budget. A hit here doesn't reach the inode ARC or add
to its counters. On this fixed Linux host mount, the kernel can also
reuse the reply for the profile's attribute lifetime. Neither copy
advances access time. A kernel hit adds nothing to the owner's counters.
Strict mode skips both caches. Writable imports and guest mounts keep
their existing attribute policies.

Check `mounted_inode_cache.getattr` for the Pool's attribute reply cache.
In text output, look for `GETATTR replies:`. The `activity` counters run
from import through mount changes. Compare two samples from the same
import to see what happened between them:

- `hits` counts replies served from the table. `misses` includes
  `expired_misses`, where the daemon found a reply past its lifetime.
- `fills` counts stores and refreshes, including those from lookup and
  open. `refused_fills` counts failed attempts to grow the table.
  A disabled table or zero lifetime skips these counters.

`entries` counts occupied slots, including expired replies awaiting
removal. `table_bytes` counts storage already in the inode budget.
Unmounting a dataset drops its slots and bytes. If the owner can't
sample a table, `getattr` is `null` and the text shows `unavailable`.
The owner can still report payload activity.

Use `mounted_inode_cache.residency` to see what the ARC holds now.
`t1_entries` and `t2_entries` count recent and frequent records.
`b1_entries` and `b2_entries` count eviction records, which contain no
inode data. Add `record_bytes` (estimated record weight), `table_bytes`
(resident storage and index) and `history_bytes` (eviction buffers) to
get the ARC charge. Other caches share the inode allowance. Unmounting
a child removes its records from this snapshot but keeps its activity.

`t1_bytes` (recent) and `t2_bytes` (frequent) add up to `record_bytes`.
For the same split by dataset, look at `mounted_inode_cache.datasets[].balance`.
If `t1_bytes` exceeds `t1_target_bytes`, the ARC tries recent records
first when it needs space. Otherwise it tries frequent records first.
The target guides replacement; it reserves no memory. A `null` balance
means the owner had no matching engine when it sampled the ARC.

Compare two samples from the same owner to see activity over an interval.
Counters saturate at the unsigned 64-bit maximum, include detached mounts,
and reset on a new owner. The inode counters are sampled under the
Pool owner lock. Payload counters are sampled separately per mount;
if any are unavailable, both `activity` and `residency` under
`mounted_read_cache` are `null`. The owner samples memory charges
separately, so totals can differ during I/O.

Human-readable byte sizes use binary units by default (`KiB`, `MiB`, `GiB`).
Use `--units decimal` for powers of 1000 (`kB`, `MB`, `GB`), or `--units raw`
for exact byte counts. You can put `--units` before or after a subcommand;
for example, `alias tidefsctl='tidefsctl --units decimal'`. A later `--units`
overrides the alias. JSON output always uses exact bytes.
For byte-size inputs such as `--size`, plain integers are bytes. Short
suffixes (`K` through `E`) use the selected units. Explicit suffixes (`KiB`,
`GiB`, `kB`, `GB`) keep their meaning in every mode; raw mode requires a
plain byte count or an explicit suffix. Sizes must resolve to whole bytes
and still satisfy the command's alignment rules.

`tidefsctl dataset create filesystem <pool>/<name>` and `tidefsctl dataset
create volume <pool>/<name> --size <bytes>` use the same options as `filesystem
create` and `volume create`. For interactive use, `fs`, `vol`, `ds`, and `snap`
are short command names. `ls` and `mk` are aliases for `list` and `create`;
`rm` is an alias for the existing `destroy`, `delete`, or `remove` command.
For example, `tidefsctl ds ls` lists datasets and `tidefsctl ds mk fs tank/home`
creates a filesystem.

Use `tidefsctl pool get tank all`, `tidefsctl fs get tank/home all`, or
`tidefsctl vol get tank/data all` to see effective properties and available
read-only measurements. Replace `all` with a property name (for example,
`space.used`) to inspect just that value. JSON keeps exact counts and uses
`null` for unavailable measurements. An unmounted filesystem does not
borrow usage from the mounted pool root.
For `volume get` or `volume list-props` on an exported local Pool, supply
the complete member roster with `--devices`. The commands read the selected
volume catalog without mounting or initializing a filesystem.
For mounted filesystems, the `USED` column and `space.used` include accepted
changes before they are durable. They report the dataset's logical charge,
including reservations and unlinked files still held open, not Pool media usage.
`space.logical_used` and `space.accounted_physical` report the filesystem's
existing accounting ledger. The latter is not a measurement of current
compressed bytes on media.

The packaged Linux kernel lets the local FUSE owner opt in to forwarding
`syncfs(2)` when the opener of `/dev/fuse` has `CAP_SYS_ADMIN` in the initial
user namespace. Without negotiated `FUSE_HAS_SYNCFS`, Linux can return
success from `syncfs(2)` or `sync -f` without asking the owner to commit.
If forwarding is not negotiated, use `fsync(2)` or `fdatasync(2)` for file
data and `fsync(2)` on the affected directories for namespace updates.
See the [installed forwarding and failure checks](docs/PRODUCT_BACKLOG.md#mounted-syncfs-carrier-boundary).

Use `tidefsctl snap get tank/home@backup all` for a committed snapshot's
source identity and generations. A volume snapshot also reports its captured
capacity and block size, not the current volume geometry. If the Pool is
exported, pass `--devices MEMBER...` to inspect it without activating it.
For a filesystem snapshot, provide the same root authentication key used to
mount the filesystem.

On an exported local Pool, `tidefsctl snapshot rollback POOL/VOLUME@SNAPSHOT
--devices MEMBER...` restores the volume's captured geometry and data. It
verifies the entire retained volume before opening a writer, and checks the
same snapshot again before publishing. Unreadable or damaged retained data
causes refusal, not repair. Verification reads the stored allocations, so
large snapshots take longer to restore. Reattach the named volume to use the
restored image.

On Linux, mount a retained filesystem snapshot from an exported Pool with
`tidefsctl snapshot export tank/projects/app@backup /mnt/backup --devices MEMBER...`.
Use `tank@backup` for a snapshot of the root filesystem. Supply the complete
member roster and the Pool's root authentication key. Choose an empty,
unmounted directory or a path that does not yet exist.
Use `umount /mnt/backup` to end the read-only session and release the import
claim. The Pool cannot be imported by another process during the session.
To save that file tree outside the Pool and recover it into a new one, see
[back up and restore a local snapshot](validation/snapshot-archive-restore/README.md).

To recover one file without mounting the exported Pool, run
`tidefsctl snapshot extract tank/projects/app@backup /path/in/snapshot --devices MEMBER... --output recovered-file`.
The command refuses an existing output path. With `--output`, it writes the
stored chunks and preserves holes when the destination filesystem supports
sparse files. Omit `--output` to write the file's bytes to standard output.
For stdout, the command stages the file in the system temporary directory
(`TMPDIR` on Linux) and releases the Pool claim before writing any bytes.

For a live Pool, omit `--devices`. `POOL@SNAP` selects the root filesystem;
`POOL/FILESYSTEM@SNAP` selects the named filesystem. The selected filesystem
must have a visible mount. If it does not, extraction refuses rather than
reading from another filesystem.
On Linux, live extraction to stdout stages the file in a private directory
under `TMPDIR`. Use a host directory, not a FUSE mount. The owner releases its
Pool borrow before the CLI copies the staged file to stdout.
With `--output`, live extraction on Linux also preserves holes. A destination
on a FUSE mount needs temporary space on a non-FUSE filesystem used by the
owner. The owner releases the Pool borrow before copying to that destination.

Use the same qualified target with `snapshot hold`, `snapshot holds`, or
`snapshot release` to manage a live filesystem's snapshot holds. A read-only
mount permits inspection, but cannot place or release a hold. If two live
Pools share a name, pass `--devices MEMBER...` to select the intended Pool.
When a Pool is live, the named filesystem must be mounted and writable to
place or release a hold.
The two-argument form (`POOL SNAPSHOT`) selects the root filesystem, even if
the Pool was imported with a named filesystem as its first mount.

For an exported Pool, `snapshot holds POOL --devices MEMBER...` lists holds
from both the root and named filesystems without mounting them. Use
`snapshot holds POOL/FILESYSTEM@SNAPSHOT --devices MEMBER...` to read one
snapshot's count, including zero. Use the same qualified target and complete
member roster with `snapshot hold` or `snapshot release` to change the count
without mounting. The selected filesystem must allow writes.

`tidefsctl device get tank <member-guid> all` reads the existing observations
for that member through the live owner. Use `device status` to find the GUID
or exact runtime path. `compression.bytes_in` and `compression.bytes_out`
count bytes written through existing compression wrappers since the owner
opened. They do not measure current space usage and are unavailable without
an instrumented wrapper.

Run `tidefsctl dataset defrag <dataset>` on a mounted writable filesystem
using the name printed by `dataset list` (`tank` for its root filesystem or
`tank/home` for a named filesystem). This merges compatible extent-map entries;
it does not move physical blocks. Use `tidefsctl defrag <path>` to target a
local path instead.

The default `tidefsctl` build is this local pool, mount, device, filesystem,
volume, snapshot, defrag, live-owner, and status carrier. Block-volume commands,
cluster authority, remote snapshot transport, kernel/validation diagnostics,
receive-merge inspection, optional data policy, and storage-intent policy
inspection remain in the same CLI source behind the explicit `block-volume`,
`cluster`, `remote-snapshot`, `diagnostics`, `receive-merge`, `data-policy`, and
`storage-intent` features. Packaging that needs every retained development
surface selects the `full` feature explicitly; the default does not carry
unavailable commands in its parser, help, or command-classification registry.

The default `tidefs-local-filesystem` package is the standalone Pool-backed
mounted core. Replication I/O, quorum writes, distributed repair and erasure,
policy observation, and optional data policy are source-owned Cargo features;
`full` restores the retained development subsystems without changing the
default mount authority.

To roll back an ordinary local filesystem snapshot, first export the Pool
with `tidefsctl pool export POOL`. Then run
`tidefsctl snapshot rollback POOL/FILESYSTEM@SNAPSHOT --devices MEMBER...`
with the Pool members and the same root authentication key used to mount it.
Use `root` for the Pool's root filesystem. Rollback discards filesystem
changes after the snapshot. The offline procedure also works for filesystems
mounted with `--writeback-cache`, which refuse live rollback. Reopen the Pool
with `tidefsctl pool import` to use the restored filesystem. `snapshot receive`
does not restore streams into a Pool. Rollback uses a snapshot already retained
on the selected Pool; it is not a way to import a stream.

On an exported Pool, `tidefsctl snapshot destroy POOL/FILESYSTEM@SNAPSHOT
--devices MEMBER...` deletes the selected filesystem snapshot without
mounting the filesystem. Held snapshots and snapshots on read-only
filesystems are refused. This command does not delete clones or bookmarks.

To repair a damaged copy of a root filesystem block on a local two-member
mirror, use the mounted Pool owner:

1. Run `tidefsctl pool scrub POOL` to inspect the damage without repairing it.
   A clean result covers only the mounted root's current content. It does
   not check other filesystems, volumes, or snapshots. `pool status` can
   report both members online even when scrub finds damage.
2. If scrub reports one finding, stop writes, sync pending changes, and close
   other filesystem mounts and block attachments. Keep the root mounted
   writable, then run `tidefsctl pool repair POOL`. The owner checks the
   finding again and requires one damaged copy and a verified clean source.
   It refuses a clean scan (`no-repair-needed`), multiple findings, or a
   read-only owner.
3. After repair completes, export and reimport the Pool. Read the affected
   file, compare it with a known good copy if available, and repeat
   `tidefsctl pool scrub POOL`. For an affected root snapshot, also run
   `tidefsctl snapshot scrub POOL@SNAPSHOT` to verify its retained data.

If the owner stops during repair, do not edit the members or assume the
repair completed. An unfinished repair can make read-only import refuse.
Reopen with the same members and root authentication key on the normal
writable import path. If recovery succeeds, verify the reopened file and
scrub results as above. See the [installed mirror repair and recovery
checks](validation/mounted-repair-workers/README.md#installed-repair-ce796359).

The current source also implements one bounded pilot lifecycle operation:
`tidefsctl device remove` can route to the reachable mounted local owner of a
Pool with one mounted filesystem, its data-retaining snapshot-table snapshots
and clones, and active unmounted independent filesystem datasets with their own
data-retaining snapshot-table roots; evacuate receipt-backed objects; reconcile
embedded content receipt generations through copy-on-write manifests; refresh
every affected authenticated filesystem and snapshot root; and publish a
redundant survivor-only topology before reporting success. Before evacuation
the owner authenticates every current filesystem root plus each retained
snapshot record, matching catalog entry, typed Pool snapshot root, exact
captured filesystem root, and complete captured content graph through the
shared Pool runtime. Mounted records also require their live lifecycle pins;
opening an independent successor reconstructs its pins from the authenticated
records. The owner durably queues predecessor manifests and publishes each
filesystem state plus all of its changed typed snapshot roots before topology
publication.
Before mutation, redundant member labels record a versioned, checksummed
removal intent bound to the Pool GUID, target member index and GUID, and
successor topology generation; paths are descriptive runtime locators only.
Reopen selects exact lifecycle agreement from the highest complete label
topology before receipt recovery and resumes without a host-side marker file or
runtime directory. Co-owned Pool-runtime volumes, volume snapshots, and volume
clones survive because their immutable typed roots carry keys and digests while
Pool lifecycle relocates their complete receipt-backed object graphs. Removal
still refuses before evacuation for independently mountable filesystem dataset
clones or non-active filesystem datasets. With supervised import, keep the
writable root mounted and close other filesystem mounts and block attachments
before removing a member. This is current implementation behavior, not a production-readiness,
failed-device, replacement, rebuild, secure-erase, media-remanence,
sanitization, or decommissioning claim.

Use `tidefsctl device remove <pool> <device> --json` for the live owner's
removal result. Check the exit code: an incomplete evacuation returns an error,
not a committed survivor topology. A successful removal is not a secure erase.

The same carrier implements one bounded present-member replacement row:
`tidefsctl device replace` routes only to the reachable mounted local owner of
an exact writable two-member `Replicated { copies: 2 }` Pool. With supervised
import, keep its writable root mounted and close other filesystem mounts
and block attachments before replacing a member. Redundant labels persist
checksummed old/new GUID identity, member index, successor topology
generation, rebuild progress, and terminal state before mutation; no host-side
evidence file is recovery authority. The owner keeps the readable old member
attached and allocation-fenced, rewrites current receipt-backed objects onto
the survivor plus replacement, copy-on-writes mounted content manifests,
refreshes the authenticated root ring, and only then publishes redundant
same-cardinality labels. Replacement requires a distinct blank same-backing
candidate with sufficient capacity. It preserves co-owned Pool-runtime
volumes, volume snapshots, volume clones, and active unmounted independent
filesystem roots through the same preflight, copy-on-write reconciliation, and
typed-root publication order. Data-retaining snapshot-table snapshots and
clones of the mounted filesystem and every admitted active independent
filesystem also survive through exact captured-root authentication,
captured-manifest copy-on-write, and one canonical publication of each owning
filesystem state plus its changed typed snapshot roots. It still refuses
independently mountable filesystem dataset clones and non-active filesystem
datasets. This row does not claim failed-member rebuild, writable degraded
operation, simultaneous multi-mounted filesystem atomicity, secure erase,
media remanence, sanitization, decommissioning, or production readiness.

The same live owner implements one bounded administrative availability row for
an exact writable two-member `Replicated { copies: 2 }` Pool. `tidefsctl device
offline <pool> <device-guid>` names one present member by its full durable GUID,
syncs mounted state, advances the topology generation, and writes and rereads a
complete backup label family before the primary family. The labels preserve
the member's underlying health, record administrative offline separately, and
set a Pool-wide incompatibility bit so a reader that does not understand the
exclusion refuses the topology. The offline member is excluded from allocation,
placement capacity, and intent-log routing; Pool and per-member status report
`Degraded` and `Offline`; and an exact two-copy write that cannot retain its
width refuses before payload or receipt mutation. Existing authenticated data
remains readable. Offline state survives export and reimport.

`tidefsctl device online <pool> <device-guid>` clears that exclusion only after
the live owner verifies the exact durable GUID/index and selected topology,
every current placement-receipt copy, every receipt-bound payload or shard, and
stable receipt authority. It then publishes and rereads a higher complete
label generation before ordinary two-copy writes resume. This row is
administrative availability control for one present member; it does not detach
media, recover device loss, admit general degraded writes, replace or rebuild a
member, activate a spare, cover erasure or clustered placement, establish
secure erase or media-remanence behavior, make a mode support-admitted, or make
TideFS production-ready.

The same live-owner boundary also implements one bounded missing-member
rebuild row for an exact two-member `Replicated { copies: 2 }` Pool.
`tidefsctl pool import <pool> --foreground --mountpoint <mountpoint>
--devices <survivor> --read-only --rebuild-only` imports exactly one authenticated survivor and keeps the FUSE
namespace and ordinary recovery mutation read-only. `tidefsctl device rebuild
<pool> <missing-member-guid> <replacement-device> --json` is the only scoped
mutation: it requires the full durable missing GUID, a distinct blank
same-backing candidate with sufficient capacity, and local live-owner
authority. Versioned checksummed labels bind the Pool GUID, missing member
index and GUID, new GUID and path, predecessor/successor topology generations,
subject progress, and terminal state before candidate initialization. The
owner rebuilds current receipts from the authenticated survivor, reconciles
mounted and active independent filesystem roots plus their retained
snapshot-table roots, preserves co-owned Pool-runtime volume graphs, rotates
the mounted authenticated root ring, and only then publishes redundant
survivor-plus-replacement topology labels. Reopen resumes from label authority
before candidate publication, during receipt/root reconciliation, and after
successor topology publication without a host marker file. Success permits a
normal writable reimport from survivor plus replacement; it does not admit
general writable degraded operation, recover absent or corrupt survivor data,
support erasure-coded or clustered rebuild, activate hot spares, establish
simultaneous multi-mounted atomicity, or make a support or production-readiness
claim.

<a id="verify-local-data"></a>

Use `tidefsctl snapshot scrub <pool>/<dataset>@<snapshot> --json` to verify
one retained local snapshot. Use `<pool>@<snapshot>` for the root filesystem.
The live command uses the mounted filesystem's owner or, for a named volume,
the local FUSE or standalone ublk owner. To check a snapshot on an exported
Pool without mounting it, add `--devices <member>...` and list its members.
Live JSON scan reports include `pool_name` and `pool_uuid`, even if the scan
fails. Before printing, the CLI checks the Pool identity, snapshot selector,
and whether the verdict agrees with the exit status.
Filesystem snapshot scrub checks the selected snapshot descriptor, the
captured filesystem root, the retained transaction, and its receipted content.
It does not fall back to the current filesystem root. Missing snapshots,
wrong sources, and integrity failures return nonzero.

Use `tidefsctl volume scrub <pool>/<volume>` (optionally `--json`) to verify
one live local volume through its current Pool owner. It checks the committed
generation selected when the scan starts, not unsynced writes or later commits.
For live and retained volumes, scrub checks the current receipt and expected
digest of each ordinary object. On replicated and erasure-coded layouts, it
requires every copy or shard named by that receipt. A readable replica or a
reconstructed stripe alone does not pass. For packed allocations, scrub
checks the referenced bytes. At scan completion, it also verifies that the
configured path still names the directory held open by the owner. Neither
command detaches volumes or attempts repairs.
The named-volume reports label the scope `committed-volume` or
`retained-volume-snapshot` in JSON. If the owner cannot establish a snapshot's
source kind, the failed report uses `scope: null` in JSON and omits the scope
line in text. `pool scrub` reports `mounted-filesystem-content`: it checks
current content of the Pool's mounted root filesystem, not other datasets.
On a local Linux FUSE owner, a headless Pool, a child-only mount, or a root
mount hidden by another mount does not satisfy this check. Mount or uncover
the root filesystem before running `pool scrub`. None of these commands scans
the whole Pool.

### Destroy or resume destroying an exported local Pool

1. Before destroying the exported Pool, run `tidefsctl pool scan --devices <member>...`
   with all its members. Save the exact Pool name, UUID, and complete list of
   members outside the Pool. Keep this record: `pool scan` reads discovery
   labels, so it may no longer identify every member once zeroing starts.
2. Run `tidefsctl pool destroy <pool> --devices <member>... --confirm-uuid <pool-uuid>`.
   Add `--zero-superblock` if you also want to zero the redundant label areas.
   `--force` does not bypass confirmation or ownership.
3. If interrupted, repeat the command using the saved name and UUID and every
   original member, including members that no longer have readable labels.
   Keep `--zero-superblock` on the retry if you supplied it originally. Do not
   substitute another device or omit an unlabeled member.

Destroy writes and verifies the trailing `Destroyed` labels before the primary
labels. Import refuses matching tombstones even before both families are
complete. With `--zero-superblock`, TideFS syncs a roster witness outside the
label areas, then zeroes and verifies the trailing areas before the primary
areas. A retry checks the witness and the original members' retained Store
identities. See the [interrupted destroy checks](validation/pool-destroy-recovery/README.md).

Zeroing removes the discovery labels, not the Pool data. The only write
outside the labels is the retirement witness in reserved metadata. This is
not secure erase, sanitization, or decommissioning, and does not apply to a
live imported Pool or a clustered Pool.

## Current Policy

- License: `GPL-2.0-only WITH Linux-syscall-note`.
- Durable review debt belongs in `docs/REVIEW_TODO_REGISTER.md`; inline notes
  are only short pointers to register entries.
- Test changes must follow `docs/TEST_SIGNAL_POLICY.md`: prefer product and
  invariant signal over test-count growth, marker checks, and stale fixtures.
- Unreleased internal surfaces must follow
  `docs/UNRELEASED_AUTHORITY_POLICY.md`: choose current authority instead of
  preserving pre-release paths as legacy compatibility or migration debt.
- Control formats and JSON usage must follow
  `docs/CONTROL_FORMAT_AND_JSON_POLICY.md`: JSON is acceptable for explicit
  evidence, diagnostics, support, trace, and expert export surfaces, not as the
  default operator UX, hot-path protocol, or durable product format.
- Mounted device-level compression and encryption are blocked behind
  `docs/MOUNTED_TRANSFORM_AUTHORITY_RAW_STORE_INVENTORY.md`; lower object-store
  wrappers are not an end-to-end mounted filesystem claim.
- Commits should be clean, scoped, and bisectable in the same spirit as Linux
  kernel development.

## Layout

```text
apps/        runnable daemons, demos, and operator tools
crates/      storage core, adapters, kernel-facing crates, and shared types
docs/        design docs, review policy, and debt register
kmod/        Rust-for-Linux bridge substrate
xtask/       repo checks and developer commands
```

## Install the pilot package

Use an x86-64 Linux test host with Nix. The mounted examples above also
require `/dev/fuse`, `fusermount3`, and permission to manage the disposable
Pool members. Use only test media; this is a pre-release package.

From a clean checkout of the exact revision you intend to run, build the
locked default package and install it into a new private profile:

```sh
export TIDEFS_REVISION=$(git rev-parse HEAD)
output=$(nix --extra-experimental-features 'nix-command flakes' build \
  --no-write-lock-file --no-link --print-out-paths \
  "git+file://$PWD?shallow=1&rev=$TIDEFS_REVISION#default")
profile_dir=$(mktemp -d "$HOME/tidefs-profile.XXXXXXXX")
nix-env --profile "$profile_dir/profile" --install "$output"
"$profile_dir/profile/bin/tidefsctl" --version
```

Keep the revision with your run records: `--version` alone does not identify
it. Use that profile's `bin/tidefsctl` for the create, status, export, and
reimport commands above. To test a different revision, use a separate profile.
For disconnected testing, see how to
[prepare](validation/offline-transfer/README.md#prepare-a-pilot-bundle-on-the-connected-host)
and [install](validation/offline-transfer/README.md#install-a-transferred-pilot-bundle)
a signed pilot bundle.


The Linux development and QEMU validation baseline is pinned in
[`nix/kernel-pin.json`](nix/kernel-pin.json). Build it with
`nix build .#linuxKernelStable`; the packaged native modules use that same
kernel. Run `nix run .#kernel-stable-validation` for the guest baseline.

## Build

Keep Cargo output outside the repository:

```sh
export CARGO_TARGET_DIR=/root/ai/tmp/tidefs-target
cargo check --workspace --locked
```

## Start Here

The complete baseline for ordinary work is:

1. `README.md` — product contract and current development direction;
2. `AGENTS.md` — repository development rules; and
3. `CONTRIBUTING.md` — contribution path and ordinary definition of done.

Load specialized references only when the touched surface needs them.
`CONTRIBUTING.md` routes to testing, CI and secrets, licensing, review debt,
unreleased compatibility, and control-format policy. `docs/INDEX.md` is
optional navigation for those references and for claims/publication,
architecture, and operator documents; it is not baseline authority.
