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

## What to change and how to measure it

Target the ordinary new-file path. Look for an existing safely funded
staging or publication boundary that can carry the file data and its
manifest without a separate per-file barrier. Simply moving the same wait
to another thread will not shorten a serial tar run. Batching only calls
that arrive while another close waits also cannot help a single serial
client. Do not remove the close barrier on the current path: close must
still report its own materialization failure, and explicit file and
directory sync must still recover the exact acknowledged effects. If an
alternative changes when close can succeed, specify that contract and
measure it separately from the unchanged default.

First count barriers at ordinary `FLUSH` and CPU/reads on `WRITE` using
pinned, equal Linux source prefixes. Carry the candidate through an owner
loss after explicit file and directory sync and through close failures.
Require exact tree contents and a real decrease in barriers or CPU before
rerunning the full archive. Compare against same-host OpenZFS with the
same application sync boundary and report extraction separately.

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
