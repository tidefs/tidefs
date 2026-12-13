# Linux 7.3.8 extraction spends much of its time waiting in file close

GNU tar extracted all 102,395 paths on a fresh TideFS FUSE mount in 446 s.
It reported no extraction errors. A separate ext4 extraction of the same
archive took 15 s on the same guest and scratch disk. These are diagnostic
runs, not a paired OpenZFS comparison or equivalent durability tests.

Two verification passes on the live TideFS mount matched every path,
mode and symlink target, and all 1,643,068,915 bytes in 96,006 files. The
operator's `ENOENT` errors under `arch/mips/include` did not reproduce on
this build and fresh Pool. Export after verification refused because the
FUSE carrier was still draining after detach. The fixture cleaned up its
own mount and owner. No cold recovery or clean-export pass is claimed.

## What the archive waits for

A separate run on the identical binary completed extraction in 477 s.
The interposer counted matching kernel requests and replies, timed backing
member calls on that same callback thread, and sampled their user stacks.
It reported complete windows of 4,096 replies and omitted a partial tail.
Its added work perturbs timings. It does not account for all workers,
kernel time, or time between callbacks.

| FUSE callback | Count captured | Callback elapsed (s) | Callback thread CPU (s) | Member sync calls | Elapsed inside member sync (s) |
| --- | ---: | ---: | ---: | ---: | ---: |
| `FLUSH` | 96,014 | 208.7 | 65.7 | 96,379 | 152.3 |
| `WRITE` | 381,715 | 91.9 | 90.7 | 373 | 0.9 |
| `SETATTR` | 306,584 | 16.5 | 16.5 | 0 | 0 |
| `CREATE` | 96,014 | 8.4 | 8.4 | 0 | 0 |
| `MKDIR` | 6,275 | 0.4 | 0.4 | 0 | 0 |

Member sync time is inside callback elapsed, not additional time. The
largest measured wait is close-time synchronization. Most sampled
`FLUSH` barriers ran through `flush_open_handle`, then
`materialize_write_buffer`, `publish_sparse_patch_batch`, and
`sync_prepublication_batch`. The ordinary close path builds the file's
content and its manifest, appends the batch and receipts, and waits for
the member and exact readback before replying. This storage barrier is
part of ordinary `close`, even though the archive program does not call
`fsync` after each file.

All captured callback CPU ran on one FUSE dispatcher thread. `WRITE`
spent almost all its callback time on that thread's CPU. Its mean CPU
time was 200, 193, and 344 µs per request across the three equal window
groups. The groups contain different file sizes and archive entries, so
those differences do not by themselves establish scaling with tree size.

## Some writes also pay for earlier mutations

The same CLI extracted a fixed prefix ending at file 32,768 in 119 s.
A second probe recorded every `WRITE` callback taking at least 10 ms.
Fifteen callbacks crossed that threshold, ranging from 433 to 883 ms.
Together they accounted for 8.94 of the 14.07 s measured in `WRITE`.
Their dispatcher used 8.59 s of CPU. The 15 writes carried between 397
and 8,192 bytes each.

The probe joined request intervals to userspace CPU stacks from the
same dispatcher using monotonic timestamps. The intervals contained
1,086 dispatcher samples. In 435, the stack reached
`commit_deferred_group_for_write_admission`. In 304, it reached
`Pool::prepare_prepublication_batch`. The counts are inclusive and
can overlap. Some call chains ended early, including in checksum code.
This sample attributes work to publication; it does not divide all time
between reclaim, manifest construction, or Pool staging.

On admission pressure, `commit_deferred_group_for_write_admission`
settles earlier accepted mutations before admitting the incoming write.
The ordinary checkpoint authenticates and indexes the prior manifest,
visits the filesystem's inode and extent-map tables, and authenticates
the successor. Paging lets it reuse stored bytes, but does not remove
those full traversals. The long callbacks are not evidence that copying
or checksumming the few incoming kilobytes takes hundreds of milliseconds.
The full-archive run did not capture CPU call stacks, so this prefix
cannot apportion the full run's 92 s of `WRITE` time.

## A raw member shortens the wait but still flushes

Three paired runs used the same CLI and the first 4,096 regular files
of the Linux 7.3.8 archive. One arm used a fresh preallocated 3 GiB file
on guest ext4. The other used a freshly discarded 3 GiB virtual disk
without guest ext4. Both used the same Proxmox guest and host storage
pool with QEMU `cache=none`. The run order was file/raw, raw/file,
file/raw. Both arms used the same FUSE probe.

| Pair | Extraction, file/raw (s, whole seconds) | Time inside `FLUSH` member syncs, file/raw (s) | Guest block flush completions during tar, file/raw |
| --- | ---: | ---: | ---: |
| 1 | 14 / 10 | 5.659 / 2.672 | 4,129 / 4,127 |
| 2 | 13 / 9 | 5.139 / 2.524 | 4,127 / 4,127 |
| 3 | 13 / 10 | 5.401 / 2.698 | 4,130 / 4,127 |

Each probe captured 3,958 `FLUSH` callbacks with 3,966 member syncs.
The counter omits an incomplete final window. Guest block counts cover
all requests to the measured disk during tar, not just TideFS calls.
Raw block reduced the time inside those calls without reducing their
count. That makes the backing layer a cost on this guest, not the cause
of the one-wait-per-close pattern. The two arms use different virtual
disks and alignment and I/O paths differ by carrier. Do not assign the
entire difference to ext4 or extrapolate it to physical media.

Every run synced 4,096 files and 226 directories, including the mount
root, then killed the verified writer using a pidfd. The read-only
reopens matched all 4,322 paths, attributes and exact data on two passes
per arm. This tests owner loss after explicit sync. It does not show
power-loss durability, a clean writable export, or OpenZFS parity.

## What to change and how to measure it

Treat close and write admission as separate costs. Reducing the work
needed to publish a checkpoint does not remove the ordinary close
barrier. Moving the same sync to a worker, or waiting to batch another
close, cannot hide the wait from a serial client. The
[retained-close trial](../../docs/design/transaction-writeback.md#preserve-the-close-failure-boundary-before-moving-the-seal)
removed barriers, but moved a failed barrier from `close` to a later
operation. Keep the current default. Any alternative must demonstrate
where immediate write and space errors surface and who observes a
later error. Do not elide the barrier in the existing receipt path.

Use the existing bounded manifest-update work to address the slow
writes. Test the same changes to a file and its parent after building
both a small and a large tree. Count touched metadata and dispatcher CPU
independently of archive filename mix. Verify the exact selected names,
bytes and metadata after a cut following file and directory sync, and
exercise refusal both before and after the selection boundary. Keep
whole-tree reference verification in the test oracle. A lower median
without a smaller long-write tail does not qualify this change.

Run the full archive only after a candidate makes progress on the pinned
prefix. Compare to same-host OpenZFS through the same file and directory
sync boundary. Report the ordinary extraction times separately because
close can report different failures. The runs here are diagnostics,
with no candidate speedup or OpenZFS result.

| Item | Pin |
| --- | --- |
| TideFS source | `e189e0ef949e333fc49b10e5978918cdbaeb3dbb` |
| Optimized CLI SHA-256 | `0776e94a4b38d6324f4fbaf5b93a0d1f59066b96290411745e938dc24c870bc1` |
| Archive SHA-256 | `92e118f37ec9971bb20f91144cc5907fac4af7899f60109681ce2462e0e22eec` |
| Guest software | Linux `7.0.0-44-generic`, GNU tar 1.35 |
| TideFS geometry | One preallocated 6 GiB regular member on ext4, root FUSE mount, `noatime` |
| Uninstrumented run SHA-256 | `9c60793522f0bdf087f51ada9915bde4d97e437f764e4d632acb2ff898ce097b` |
| Profile run SHA-256 | `d8396b7532b431f0d2ec30e48ddcf630f947d207e737171f5d055e2bce03a187` |
| Interposer source SHA-256 | `caea52bb1999192a3da701b834d6df670a129fb24cf7623d5a883fc4c6a21cb0` |
| 32,768-file prefix SHA-256 | `476a9f45e25872e0efb4a0981a17a49750a42e056bccf68854ae0381d6046ff2` |
| Joined callback/CPU trace SHA-256 | `92dda163f55cc72e5fb848076ccae79e6100d5db44442d9e4ccfd9ccc2519454` |
| 4,096-file prefix SHA-256 | `f3aec61f211c41f67336c5a312ab241041e3acb3c8d906f8047e73df6c5573c6` |
| Six file/raw arms log SHA-256 | `cb889e076cf4e71f78c3b4cf056fee74a32f3cecb5a5147614dd0635430ef8d4` |
