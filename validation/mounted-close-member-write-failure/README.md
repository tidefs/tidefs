# Mounted close errors from a raw member write, barrier, or readback

Run as root on a disposable Linux QA guest with FUSE, a C compiler and a
fresh scratch parent. Use an installed, dynamically linked `tidefsctl`:

```sh
bash validation/mounted-close-member-write-failure/run.sh /path/to/tidefsctl /path/to/scratch write
bash validation/mounted-close-member-write-failure/run.sh /path/to/tidefsctl /path/to/scratch barrier
bash validation/mounted-close-member-write-failure/run.sh /path/to/tidefsctl /path/to/scratch tail
bash validation/mounted-close-member-write-failure/run.sh /path/to/tidefsctl /path/to/scratch complete-cut
bash validation/mounted-close-member-write-failure/run.sh /path/to/tidefsctl /path/to/scratch torn-cut
```

Each trial mounts the ordinary defaults on a fresh sparse raw file. The
preload targets only the backing member and the append containing the test
file's distinctive bytes. The buffered write must succeed in all cases:

- `write` (the default) refuses one `pwrite64`. Close returns `EIO`. The dirty bytes must still
  be readable, and the next independent file must close successfully.
  An independent process must conflict with the original POSIX record lock
  before that close and acquire it after the close while a duplicate
  descriptor stays open. The client then syncs both files and their
  directory and kills the mount owner. A fresh mount checks all three
  names, sizes, and contents twice.
- `barrier` lets the entire target append succeed, then refuses the next
  `fsync` or `fdatasync` of that member. Close returns `EIO`. The affected file read, file and
  directory sync, and independent create must refuse before reopen. The
  client kills the owner. A fresh mount checks the earlier acknowledged
  guard twice and confirms the refused create is absent. It does not
  require the unsynchronized target entry to survive or disappear.
- `tail` lets the write and member barrier succeed, then changes one byte
  of the raw append terminator before the batch readback. The fixture
  confirms that the readback saw the changed byte. Close reports `EIO` and
  the same operations fail before reopen. Both fresh writable passes
  recover the acknowledged guard.

  For both `barrier` and `tail`, the client waits for the maintenance loop
  to stop work. It checks `pool status --json` for `ReopenRequired`, the
  original mount and owner, and the same connected provider before the
  next file operation. An unmount or a connection abort fails the check.

- `complete-cut` and `torn-cut` first sync an empty target and its parent
  directory. The interposer persists either the entire append including
  its tail, or exactly its first 4,096 bytes. It then kills the owner
  before the write returns to TideFS. The client must not see a successful
  close. A read-only reopen checks the empty file and its guard twice.
  A fresh writable owner replaces the file, syncs file and directory,
  and dies without export. A final read-only mount checks the exact new
  data and unchanged guard twice.

The fixture checks exactly one injection per trial. The cut cases force
specific byte images and lose the owner; they do not model physical
power loss or establish recovery at every split point. The scratch
directory keeps logs; a successful trial removes its member image.

Two repetitions of the `write`, `barrier`, `complete-cut`, and `torn-cut`
cases passed on Linux `7.0.0-44-generic` with ext4 on the guest's dedicated
SSD-backed disk. The complete write
was 5,762 bytes. Both cut modes returned `ECONNABORTED` to the caller.

| Item | Pin |
| --- | --- |
| Stock TideFS revision | `tidefs/tidefs@1fdea4732` |
| Stock CLI SHA-256 | `f79d9b8cfa93e6e482c26264e0f32a036006777c006165559952dbceb074a1e5` |
| Mounted SSD log SHA-256 | `6565d8775c88c42091aa91f2a2e615893102ced9159eb6c9d416fa7228099b5b` |


## An ordinary close blocks the mount dispatcher

A test on the stock Linux build held `fdatasync` at the ordinary dirty
file's `FLUSH`. The probe required a successful append containing the
exact target marker on the expected member descriptor. It did not
replace a successful sync with a synthetic one. A preopened direct read
and a preopened buffered write targeted two different files on the same
mount. During the hold, both callers waited in `__fuse_simple_request`.
The owner did not receive their `READ` and `WRITE` messages from
`/dev/fuse` until release. A second Pool on another member completed its
write, close, file sync and directory sync during the hold.

| Ending | Observed twice |
| --- | --- |
| Release the barrier | Close and both same-mount requests completed. After explicit sync and owner kill, read-only reopens matched both new files, the guard, and the peer Pool's acknowledged file. |
| Kill the owner before entering libc's `fdatasync` | Target close did not acknowledge. The guard stayed exact, the target and other file stayed empty, and the peer Pool recovered its acknowledged bytes. |

Both Pools used ordinary FUSE with fresh preallocated 512 MiB file
members on disposable ext4. Each read-only recovery check verified the
exact names and bytes twice. This is a process-cut control. The two
stock owners had separate dispatchers, not host-wide pools. The control
establishes where the same-mount wait starts; it does not qualify a
worker route, measure a speedup, or establish power-loss durability.
The [private buffered-close trial](../source-tree-slice/README.md)
used a different allocation path and cannot replace this stock control.

| Input | Revision or SHA-256 |
| --- | --- |
| Stock source | `c65ae90da07d5e7b2bf4b72d3afb20d439870025` |
| CLI | `41822eee300057f7cba16e151816550de5fcc058a588c537d3afa9398e8255fd` |
| Guest kernel | `7.0.0-44-generic` |
| Linux probe | `f1aa44361854562e5e81706770629ec720d3ffa0d131ca2eb48eaf069040b14b` |
| First release/cut pair | `37d44e523080a6e04c94587314f1146db96336de683b6e9f6ac541e52045758e` |
| Second release/cut pair | `9f302f51a96a84313274ede4aae252a929e546bf00f733fdaec47c8a67d523cf` |

## Park the close while a shared WRITE worker crosses its barrier

A private build moved the member transfer and its `fdatasync` out of the
ordinary FUSE `FLUSH` callback for a funded, plain small file on a
file-backed singleton. The worker wrote the leaf, manifest, and their
receipts in one reserved prefix. The Pool owner kept the close reply and
verified the prefix before installing it in the live index. The test did
not move the barrier past `close` or introduce a new on-disk format.

| Input | Value |
| --- | --- |
| Candidate | `experiment/ordinary-fuse-host-close` at `01d16b3d97ad5c54e2c186fc4ab81ec5444cc13e` |
| CLI SHA-256 | `d3dc73b54e8303136db3d898c53166d55cd3853bb8c61f3f592d317954708a86` |
| WRITE service SHA-256 | `b4ff2c593677daacca2bf6df4e4ff1ec2ff28823ad84b9f0d42e86e256869323` |
| Guest | Linux `7.0.0-44-generic`, Rust `1.88.0`, private mount namespace |
| Pool | Fresh authenticated 512 MiB file-backed singleton per row on disposable ext4 |
| Gate | `fdatasync` in the worker, after transfer, on the exact member inode |

Three fresh repetitions each tested release, an injected member `EIO`,
and owner loss before the worker entered the real barrier. An unrelated
4 KiB direct read returned exact bytes on the same mount during every
hold. The unrelated write reached the dispatcher but returned `EIO`
without accepting its bytes. The append reservation still excludes that
write from the Pool; this is not successor write progress.

| Boundary | Mounted result and fresh read-only recovery |
| --- | --- |
| Release the barrier | Close returned success. The test synced the file and directory, then cut the owner. It recovered the exact 4 KiB target and 4 KiB guard. |
| Return `EIO` at the barrier | Close returned `EIO`. A later sync was fenced. Reopen recovered the empty target and the exact guard. |
| Cut the owner while close was pending | Close did not succeed. The harness killed the worker before reopen. Reopen recovered the empty target and the exact guard. |

All rows verified the complete name set, the empty unrelated file, and
exact bytes in two passes after reopen. These are process cuts with a
known test gate, not physical power-loss tests. No matched OpenZFS or
archive speedup follows. Keep the candidate off `master`: it still does
close preparation and post-barrier verification on the owner, and it
rejects a disjoint write during the hold. Test successor admission and
handoff without a second publisher before widening the route.

## Queue one disjoint write behind the parked close

The next private build keeps one ordinary 4 KiB positioned `WRITE` and
its FUSE reply in the mount session while the close waits. The owner
runs the normal write admission path after the close succeeds and the
session revalidates the open handle. The queued bytes do not affect the
inode, its size, or the Pool append stream while the barrier is held.
A second qualifying request gets `EAGAIN`.

| Input | Value |
| --- | --- |
| Candidate | `experiment/ordinary-fuse-host-close` at `e7de0f789692da7c55aee7e91f5614876e1f38c7` |
| CLI SHA-256 | `6330771bfc424b397a8ca60be2af3693bed387e91b06a8498ffaad1cc9d59211` |
| WRITE service SHA-256 | `c9162fac81ac5c9ba0376ef0d2f75410c3419bd20ae4284f8177af539cabea5f` |
| Guest and media | Same Linux guest and disposable file-backed singleton as above |
| Gate | First `fdatasync` on the exact member in the WRITE service |

Three fresh repetitions of each row kept the queued file at size zero
and read the exact guard bytes while both calls waited. None admitted
another request to the occupied slot. After reopen, the harness checked
all four names and exact bytes twice.

| Boundary | Application result and recovery |
| --- | --- |
| Release the barrier | Close and queued write succeeded. After syncing both files and the directory, an owner cut recovered both 4 KiB payloads and the guard. |
| Member `EIO` | Close and queued write returned `EIO`. The mount fenced later sync. Reopen recovered the guard and empty target and successor files. |
| Owner cut | Both pending calls failed. Reopen after stopping the worker recovered the guard and empty target and successor files. |
| Five-second deadline | Both calls returned `EIO` with the worker still held. After releasing the gate, later sync failed and reopen recovered the guard and both empty files. |
| Interrupt the queued `pwrite` | A non-restarting signal interrupted the call. The close succeeded after the gate opened. After sync and an owner cut, reopen recovered the target and guard; the queued file stayed empty. |

The queue bounds request custody. It does not prepare the new data on a
shared worker, acknowledge it before the barrier, or increase append
parallelism. These trials do not qualify general buffered writes,
large or same-inode writes, process takeover during provider custody,
clean export, physical power loss, or matched performance. Keep the
runtime on the experiment branch.

## Prepare the successor on the shared WRITE service

A worker computed the sparse classification and extent checksum from the
queued write's immutable bytes. The preparation request carried no member
or import descriptor. The owner still ran ordinary write admission after
the earlier close settled. At the successor's own close, the owner reused
the checksum only for an exact match to the live buffered image.

| Input | Value |
| --- | --- |
| Candidate | `experiment/ordinary-fuse-host-close` at `675e27682cade271f0c402bb253b1fcf01c4ab6e` |
| CLI SHA-256 | `b8a563017b4b8d1e6db1cdd3913feb8517c03f9f82306671fbf30bde7f57dff1` |
| WRITE service SHA-256 | `b1c5acc600ce951a935d6a389b3a711c895e9326cd866fb7b0ebed1cbfacfc9b` |
| Guest and media | Same Linux guest and disposable file-backed singletons as above |

| Test | Result in three fresh repetitions |
| --- | --- |
| Two WRITE workers, one mount | Preparation finished during the barrier hold. The successor stayed invisible. Its later close used the prepared checksum. |
| Overwrite before the successor's close | The owner rejected the old preparation and recovered the replacement bytes. |
| Inject `EIO` or cut the owner after preparation | Neither pending call succeeded. Reopen recovered the old image. |
| One WRITE worker, one mount | Preparation did not finish during the barrier hold. The write and subsequent sync still succeeded after release. |
| Two independent Pool owners, one service | With one worker, the second Pool's close waited for the first Pool's barrier. With two workers, the second Pool closed and synced before releasing that barrier. Both Pools recovered exact bytes after file and directory sync and owner cuts. |
| Scrub after read-only reopen | `pool scrub --json` checked six clean blocks, with no findings, after both the reused-checksum and replaced-image cases. |

The trial covers one ordinary plain 4 KiB successor. It still copies data
through a Unix socket and compares the bytes on the owner. It trusts the
root-local compute provider to report the correct checksum. The read-only
scrub result covers mounted file content and does not prove that the owner
would reject an incorrect provider-supplied extent checksum. This trial
has no measured archive or OpenZFS speedup. Keep it off `master`.

### Serial archive and incorrect checksum controls

Moving the barrier to the WRITE service did not remove the wait from
serial extraction. Three alternating pairs used the same `675e27682`
CLI, fresh 2 GiB file members on the same disposable ext4 mount, and the
2,483-file [SSD archive](../source-tree-slice/ssd-archive-comparison.md).
Both modes kept the close error boundary and synced files and directories
before an owner cut. Every reopen verified 2,994 paths and all 63,987,953
file bytes twice. The service recorded 2,411 response write syscalls per
hosted extraction, confirming the hosted arm did not just fall back.

| Pair order | Native extract + sync | Hosted extract + sync | Native / hosted guest flushes |
| --- | ---: | ---: | ---: |
| Native first | 12.033 s | 11.788 s | 2,507 / 2,507 |
| Hosted first | 10.697 s | 11.479 s | 2,507 / 2,508 |
| Native first | 10.367 s | 11.245 s | 2,508 / 2,508 |

The hosted median was 7.3% slower. The first pair went the other way and
had 1.98% steal in the native arm. The flush count did not improve. This
is a same-revision TideFS control, not an OpenZFS comparison or a measure
of preparation cost in isolation.

A separate fault test replaced only the returned extent checksum. The
owner bound the result to the correct bytes, but accepted the wrong
checksum. In each of three fresh Pools, read-only reopen recovered exact
file data, and mounted content scrub reported six clean blocks. A
read-only extent-map inspection recovered the substituted checksum. The
content checks and the persisted extent checksum are separate in this
path. Passing content scrub does not validate the latter.

| Evidence | SHA-256 |
| --- | --- |
| Archive and sync log | `5a4900332a3d55ea0380e84e5a9b008e4da51bcb72d1846425a0efad11013047` |
| Wrong-checksum run 1 | `946af7c0adcad2c519de3a9c587516af0e9f6159bbb8f8e0a9b2752e7981346b` |
| Wrong-checksum run 2 | `f8f623e8316180f218b5d809d0110f4bd21c362b3fd23f9828d5b04954652bcb` |
| Wrong-checksum run 3 | `69754e47e52af8b25ea2b7771f800f456ad0d3198fcf0dbae0f340ad674da7e4` |

Keep this runtime off `master`. Retain the mounted carrier and capacity
evidence. Do not extend unchecked checksum reuse or expect an executor
handoff to make serial close faster.

### Hosted member and checkpoint acceptance

The fixture runs the production provider in a private mount namespace
with a test-local runtime directory. The injection library is loaded in
that provider, not the owner. Never enable fault injection in a running
service. Use a disposable Linux QA VM with an empty scratch parent and
an executable filesystem. The launcher requires root and private mounts.

```
for stage in write barrier tail complete-cut torn-cut hold-close hold-error hold-sync hold-preseal sync-cut; do
    bash validation/mounted-close-member-write-failure/run.sh "$ctl" "$scratch" "$stage" || exit 1
done
```

The `hold-*` and `sync-cut` modes sync three files, export and reimport.
The first worker reaches the real close barrier or the preparation barrier
of the following checkpoint. While it is still there a younger overwrite
must return, a separate handle must see its bytes and an unrelated cold
read must complete. Live terminal counts must advance on both the read
and input lanes of the same provider. A held selector, a queued write or
cached data alone cannot pass. Read the logged hold latency as a liveness
measurement, not an archive throughput result.

`hold-preseal` adds a direct `fsync` on the second file before releasing
that first checkpoint. Its physical WRITE must return the execution slot
without selecting, publishing, or completing the second syscall. After
release, require both calls to succeed and no second WRITE on that lane.
Check the two images again from a fresh import.

`hold-error` injects a barrier failure after the younger write. The older
close and younger sync must fail; neither image should survive. `sync-cut`
kills the owner immediately after the older sync, while the younger file
remains open and unsynced. Cold recovery must find only the older update.
The other successful holds explicitly sync both and demand both images.

### A create or timestamp update forces a checkpoint

On the ordinary single raw member use `hold-create` or `hold-stamp`.
First dirty an older file. Without syncing it, issue `O_CREAT | O_EXCL`
on a missing sibling or set explicit times on the original descriptor.
The provider lets the older file prefix finish, then stops the metadata
checkpoint at prepare. One new witness must accompany the two matching
old selectors. Neither the new handle nor a timestamp reply may arrive.
An unrelated write, its observation on a second handle and an unrelated
cold read must finish. Release the barrier and check that all three
selectors match the witness before syncing the younger write.

Add `-cut` to kill the owner just after the metadata reply and before
syncing the younger write. Only the older write and metadata edit must
survive. Check the created inode number, mode, size and link count or
both nanosecond timestamps. Add `-error` instead to fail the held member
barrier. The original operation and the younger sync must fail with
`EIO`; reopen must show the old files without the proposed edit.

### Sync in reverse write order

`hold-order-first`, `hold-order-second` and `hold-order-all` keep three
existing file handles open. Overwrite `younger`, `cold`, then `older`
(the marked payload). Start with `fsync(older)` and hold the provider at
the preparation barrier. The witness must advance once while both normal
selectors still point to the old root. After release sync zero, one or
both remaining files in reverse admission order. Each must select once.
All three live reads must return the new bytes. Kill the owner without
closing the handles. Search the raw member for the new uncompressed pages
and reopen read-only. Only synced files should have new bodies on the
member and in the recovered filesystem. This tests that two consecutive
selections can leave the earliest edit buffered without losing it.

`hold-order-error` fails the first preparation barrier. Both that sync
and a sync of the oldest edit must fail. The marked body is present but
unselected. Neither other body may have reached the device. All three
files must reopen with the old bytes.

`hold-order-group` and `hold-order-data` first write and sync distinct
predecessors through the **same** mounted owner. Repeat the three edits.
Before releasing the first `fsync` or `fdatasync`, require all three new
payloads on the raw member and just one completed data barrier. Both
later syncs must leave the selector unchanged. All new bytes must survive
owner loss. `hold-order-seal-error` instead fails the first barrier after
checking all three appends; `hold-order-group-error` fails the following
prepare. Require `EIO` for both the original and a different writer's sync
and recover exactly the three predecessors, not the initial import.

### A new name and its times share a paid root

`hold-batch-file` keeps two new regular files open in one paid group.
Write and timestamp each, reject a duplicate create, and read the live
bytes before closing either file. Both writes must have entered the
shared input lane without a member install or barrier. Replace the first
body, check its new bytes and restore its times. Each close must wait for
one member barrier. Add an empty file. Verify the selectors stayed put,
that the member contains both final bodies and that it never received the
superseded one. Hold the next barrier after the marked body. Syncing the
empty file must wait for the whole group. Kill the owner without closing
the empty file and check all three inode numbers, exact timestamps and
bytes after cold import.

Use `hold-batch-directory` for a directory sync, `hold-batch-sync` for
an `O_SYNC` create, and `hold-batch-pressure` for a stream of empty creates
with no explicit sync. Each must reach the same provider hold. In
`hold-batch-cut`, kill before asking for the selecting barrier. In
`hold-batch-error`, fail the first sync and require `EIO` also on retry.
Neither loss case may expose either new name. An older dirty file in the
original `hold-create` and `hold-stamp` cases still forces publication.

`hold-batch-bitmap` starts with 62 files and the root on a fresh member.
Create inode 64, write it, set its times and close it. Add two empty files
in the next bitmap word and sync while both descriptors are still open.
After killing the owner, check the exact namespace, IDs, new timestamps
and every file, including the original three with extent maps. This checks
what the next importer sees, not which encoder prepared the transaction.

### Mixed reads and two-member close cases

These are source-only additions; no results are recorded yet. The same
launcher and private provider accept these additional modes:

```bash
bash validation/mounted-close-member-write-failure/run.sh "$ctl" "$scratch" hold-mixed
for leg in first second; do
    for boundary in hold write before-sync after-sync tail; do
        bash validation/mounted-close-member-write-failure/run.sh "$ctl" "$scratch" "mirror-$boundary-$leg" || exit 1
    done
done
bash validation/mounted-close-member-write-failure/run.sh "$ctl" "$scratch" mirror-half-cut
```

`hold-mixed` seeds a fully allocated 64 KiB younger file. While the older
close is parked, it overwrites 8 KiB at offset 4 KiB without extending the
file. Three aligned reads bypass the kernel page cache. They must return
exact bytes and independently advance the provider's expected READ counter:

| Request during the hold | Required counter |
| --- | --- |
| Unrelated cold file | `read.member_terminal` |
| A page wholly within the dirty extent | `read.window_terminal` |
| A window spanning selected base bytes and a dirty page | `read.member_terminal` |

Each request must leave the other READ counter unchanged. The older close
must still be blocked after each result. The test then syncs the files and
checks the exact images and names after a read-only reopen.

The mirror modes default to two fresh regular-file members. In a disposable
Linux guest, set `TIDEFS_TEST_MIRROR_LOOP=1` for the same cases, including
strict FSYNC below, on two new loop devices. This requires `losetup`,
`lsblk`, `udevadm` and `blockdev`. The runner creates both mappings on private images;
it never accepts a device argument. Each interposer checks the member type,
device, inode and device number. It requires the first member's
real `fdatasync` and full-range readback before the second member's first
targeted write. Each run checks the exact sequence again after the old
provider has drained.

- `mirror-hold-*`: hold the selected member before its real `fdatasync`.
  Close must still be pending and an unrelated file must remain readable.
  After release, read the exact new bytes through a separate handle, then
  sync and verify the exact names and data twice after reopen.
- `mirror-write-*`, `mirror-before-sync-*`, `mirror-after-sync-*`, and
  `mirror-tail-*`: refuse the marked write, refuse before the real sync,
  return an error after the real sync, or make the subsequent readback
  observe a damaged stop, respectively. Close and subsequent mutation
  must return `EIO`. The read-only reopen must recover the original file
  and guard, not the failed update.
- `mirror-half-cut`: lose the owner after the first real sync and readback
  but before the second member writes any byte. Require `ECONNABORTED` or
  `ENOTCONN` from the pending close **before** releasing the provider.
  Do not accept success or an injected `EIO` as evidence of owner loss.
  Read-only recovery must return the original file and guard exactly.

These cases check live ordering and process-cut recovery on the mounted
carrier. They do not model hardware power loss or every torn-write pattern.

### Strict mirrored filesystem FSYNC

These source cases drive `fsync()` on a dirty regular file through the
mounted filesystem. The seed and recovery imports are uninstrumented.
Only these cases preload the fault import as well as the private provider:
the provider owns prepare, selector and final full handoff I/O. The owner
probe rejects an owner-side final handoff instead of injecting there.

```bash
for stage in mirror-fsync-{handoff,create}{,-error,-cut}; do
    bash validation/mounted-close-member-write-failure/run.sh "$ctl" "$scratch" "$stage" || exit 1
done
```

The provider trace must show both ordered prepares with an exact pending
obsolete-lifetime row, followed by both selector syncs and readbacks. The
provider probe matches those same row keys, lifetimes, and selected receipt
generation in the attached records on disk. It allows the first member's
real full `fsync` and exact readback, then parks before the second full `fsync`.
The mounted syscall must still be pending at that point. A guarded
fallback or an inventory-owned checkpoint cannot satisfy this witness.

Repeat the handoff cases with `create` in place of `handoff` to create the
target on the fault mount. A root that includes a still-volatile create
must finish both handoffs. Expect exactly the new name and bytes even
when the last attachment sync fails or the caller loses its owner.

- `mirror-fsync-handoff` releases the real final sync and checks the new
  data through a separate opened handle.
- `mirror-fsync-handoff-error` returns `EIO` at the second final sync.
  The application must see `EIO` from FSYNC and from a subsequent guard
  sync and create. It must not be able to retry through a new publisher.
- `mirror-fsync-handoff-cut` kills the mounted owner while that full sync
  is parked. The blocked FSYNC must report `ECONNABORTED` or `ENOTCONN`
  **before** the controller releases the gate.

All three modes reopen read-only and require the exact newer file and
unchanged guard twice. Both selectors were already durable at the hold;
an unacknowledged FSYNC is not a rollback. These cases prove neither the
durability of the second reclaim attachment on the negative arms nor
physical power-loss behavior.

No runs are recorded. The fixture requires a native hosted mount, a live
shared provider, a settled eligible raw mirror, bounded checkpoint and
receipt credit, and a quiet window with a current exact predecessor. It
also requires the dynamic build to expose the provider's `pwrite64`,
`pread64`, `fdatasync` and `fsync` to the interposer. Run the owner and
provider from the same binary; a provider without the full-handoff mode
rejects it instead of performing a data-only sync.
Closing or succeeding without the complete trace fails the case; keep
logs to distinguish a route refusal from a missing syscall probe.

### Replace an open target across parents

`hold-rename` and `hold-rename-cut` keep the source and victim open on a
fresh mount. Replace `right/victim` with `left/older` after marking a new
page in the source. Stop inside the first metadata barrier after its seal.
Require the owner to report a selecting checkpoint and a held barrier.
A separate overwrite, its readback and a cold read must complete before
release. The old descriptor must still name the unlinked victim and return
its original bytes; the destination must name the former source.

The first case closes both descriptors and syncs before killing the owner.
The cut case instead kills it immediately after checking the successful
rename, with the victim still open and the younger write unselected.
Reopen read-only, enumerate both parents and compare every named byte twice.
A source name, an old destination payload or the younger update on the cut
is a failure. The cut is not a last-close cleanup test.

#### Replace an open target, then fail before the orphan receipt

Use the same TIO5 `tidefsctl` binary for the owner and private provider.
The fixture requires `b3sum` and the dynamic Linux member I/O symbols
used by the interposer.

```bash
for stage in hold-rename-marker-error hold-rename-receipt-cut; do
    bash validation/mounted-close-member-write-failure/run.sh "$ctl" "$scratch" "$stage" || exit 1
done
```

Both cases run an actual cross-parent FUSE rename with an open victim.
The provider first holds the canonical prepare, identified by its raw
root, prepared receipt and zero stop. During the hold, a sibling write
must be admitted, a dirty-only direct read must complete on the window
lane, and an independent committed direct read must complete on the
member lane. Exact bytes and the separate terminal counters are required.
This does not test physical placement of a younger file close.

After releasing prepare, the provider must sync and reread the two normal
selectors and their witness. The controller reads the disposable member
independently. It binds that same successor choice to the predecessor
receipt birth and checks the exact new root against its receipt digest.
While the provider is stopped again at the exact marker or receipt,
a second previously unread file must return the correct bytes with a new
member-read completion. No fault shim is loaded in the owner.

- `hold-rename-marker-error` injects `EIO` before the provider's marker
  append. The rename and a later sibling sync must fail; the selected
  rename must still recover.
- `hold-rename-receipt-cut` lets the provider sync the single-victim marker,
  then kills the owner before the matching placement receipt. The pending
  rename must disconnect before the provider is released. The provider
  discharges the stopped request with an error without writing any bytes.

Read-only recovery must select the same root and expose the source's
identity and bytes at the destination, not the victim or the unselected
younger write. A subsequent writable cold import must reconcile one
orphan. The controller checks that the reclaim index and page selected
by the new root contain exactly the displaced inode's tombstone and no
other inode tombstone. A final read-only import checks the namespace
again. This is process-cut evidence, not proof of physical erasure or
hardware power-loss tolerance. These source cases have not been run.


Sample the first cleanup selection after all three synchronized copies
agree, before idle reclaim can consume the exact tombstone. The observer
only holds the barrier after the underlying sync succeeded. The writable
owner then creates, opens, unlinks and syncs a new probe, reads it back
through the open handle and closes it. This rejects an interrupted marker
that would poison the next orphan even though initial recovery succeeded.
The final read-only import must have the original expected namespace.
