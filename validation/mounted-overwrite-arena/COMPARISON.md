# Complete overwrite loop comparison

This measures the mounted path at `544d12701`, before changing its handoff or
publication costs. Do not select among run lengths, latency boundaries,
filesystem properties, or client counts after seeing timed results.

- Use the existing disposable Linux VM and its exact `TIDEFSEVAL` ext4 scratch
  device, mounted `noatime`. Each arm starts from a fresh file member of
  69.25 MiB (`65 MiB + 32 × 128 KiB + 256 KiB`), with host allocation reserved
  by `posix_fallocate`. No loop device, direct backing mount or raw block device
  participates. Abort an arm that cannot provision on this geometry; do not
  enlarge just that arm.
- Initialize two 128 KiB files, `alpha` and `beta`, with the same exact A/B
  data. Retain the initial view. Arena uses its seeded retained view; the
  controls use filesystem snapshots. After export and fresh import, verify
  live files and retained bytes. Arena's retained verification checks both
  protected seed grains and the canonical cold import validates the graph.
- Test one and two simultaneous clients, one open file per client. Warm up
  each with eight checked writes. Time 192 aligned, unique 128 KiB overwrites
  per client; each `pwrite` is followed immediately by file `fsync`. No client
  retries or dropped failures. Time from dispatch of the first batch through
  the last `fsync`, including backpressure and foreground reclamation. Collect
  p95 of each `pwrite+fsync`, component timings, guest sectors written and
  flushes for diagnosis. Export, import and verification are reported outside
  this window. Repeat three times per client count with rotated order. Report
  individual results and medians. Accept only if throughput and p95 both meet
  the [repository policy](../../docs/TEST_SIGNAL_POLICY.md#performance-acceptance).
- Arena uses the optimized build and its separate three-worker READ and WRITE
  services (two slots per Pool and no affinity). The stock control is the
  archived optimized `tidefsctl` on the same VM, with 128 KiB content chunks.
  OpenZFS uses 128 KiB records, `ashift=12`, BLAKE3, and no compression, dedup,
  or atime. All arms use singleton media. Record the actual versions and
  settings, with no global cache or kernel tuning.

OpenZFS with `sync=standard` is the primary application-level comparator:
all rows require durability when `fsync` returns. It need not make an
ordinary `pwrite` durable on its own. Arena selects before `pwrite` returns.
Run `sync=always` as a separate OpenZFS control for a stronger write-return
contract; it does not replace the primary comparator. Logical contents,
client load, member length and backing media match. Allocator occupancy does
not: Arena's allocatable data window is 32 grains; OpenZFS and stock use
substantially different geometry and have more usable space. Do not claim
high-occupancy parity or a matched usable-capacity gate from this comparison.
A stock capacity failure is a result, not a basis to time only successful
calls. Neither a passing nor a failing narrow loop qualifies arbitrary POSIX
or clustered performance.

## Result: below target

The Arena completed the one-client loop at 24.98 MiB/s, about 54% of
OpenZFS `sync=standard`. Its p95 was 1.83× OpenZFS. It also trailed the
`sync=always` control on both metrics. In all three two-client Arena
runs, a client received `EAGAIN` at timed overwrite 7 (zero-based),
after the warmup. There is no two-client Arena throughput or latency row.
No runtime advances on this result.

| Clients | Arm | Median MiB/s | Median p95 (ms) | All runs completed |
| ---: | --- | ---: | ---: | --- |
| 1 | arena | 24.98 | 5.48 | Yes |
| 1 | stock | 6.05 | 50.24 | Yes |
| 1 | zfs | 46.38 | 2.99 | Yes |
| 1 | zfs-sync | 45.22 | 3.22 | Yes |
| 2 | arena | — | — | No: 0/3 |
| 2 | stock | 10.48 | 58.40 | Yes |
| 2 | zfs | 66.70 | 4.18 | Yes |
| 2 | zfs-sync | 63.81 | 6.36 | Yes |

Arena issued 740 guest-device flushes in each one-client window. Both
OpenZFS controls issued 200. This is a whole-device counter, not a count
of filesystem calls. Arena spent most measured p95 in `pwrite` (5.37 ms);
its separate `fsync` p95 was 0.15 ms. The current path selects one
retirement when space runs out, then selects the overwrite in another
transaction. The flush count is consistent with two barriers per selected
transaction. Trace the selected cuts before attributing the entire latency
gap to those barriers. Keep the existing crash tests as the durability
oracles when changing publication.

At zero free grains, the FUSE path can return `EAGAIN` while a separate
publication or the single retirement waiter is active. The repeated
failure near the 30-grain temporary write window is consistent with that
path. Prove the exact rejection branch, then make the bounded admission
state wait for verified credit. Do not retry in the benchmark client or
increase the member size to bypass reuse.

### Run record

| Item | Pin |
| --- | --- |
| Arena runtime | `544d12701d877af897ab23b7f8ce8a91697afa5d` |
| Final harness | `503e71afb192608fdcf8e18a27069732e2845ee9` |
| Guest | `snajpaqa148`, Linux `7.0.0-44-generic`, 9 visible CPUs |
| OpenZFS | Userspace `2.2.2-0ubuntu9.5`, module `2.4.1-1ubuntu5.1` |
| Stock `tidefsctl` | `0.421.0`, SHA-256 `d2234eed638c613d06c8822719aa4e33dcd1ab10cd3eccda2d684f382c09b0b9` |
| Final transcript SHA-256 | `434586530e28655b177219e746c73095da3baa499e47a9b6fe2cc97c89545edd` |

All completed rows passed fresh import and both live and retained byte
checks. OpenZFS verified its snapshot via an explicit read-only clone
after timing; the private namespace cannot automount `.zfs/snapshot`.
Early harness attempts with inaccessible backing paths or snapshot
mounts do not contribute timing samples. The final run verified that no
FUSE connections, loop mappings, or zpools remained.

| Clients | Arm | Round | MiB/s | p95 (ms) | Written sectors | Flushes |
| ---: | --- | ---: | ---: | ---: | ---: | ---: |
| 1 | arena | 1 | 25.49 | 5.45 | 73160 | 740 |
| 1 | stock | 1 | 6.16 | 49.84 | 93072 | 1257 |
| 1 | zfs | 1 | 46.73 | 2.99 | 59200 | 200 |
| 1 | zfs-sync | 1 | 45.22 | 3.22 | 59200 | 200 |
| 1 | stock | 2 | 6.05 | 50.36 | 93000 | 1257 |
| 1 | zfs | 2 | 44.45 | 3.57 | 59200 | 200 |
| 1 | zfs-sync | 2 | 45.37 | 3.01 | 59200 | 200 |
| 1 | arena | 2 | 24.78 | 5.48 | 73160 | 740 |
| 1 | zfs | 3 | 46.38 | 2.96 | 59200 | 200 |
| 1 | zfs-sync | 3 | 44.50 | 3.28 | 59200 | 200 |
| 1 | arena | 3 | 24.98 | 5.49 | 73160 | 740 |
| 1 | stock | 3 | 6.05 | 50.24 | 93008 | 1259 |
| 2 | arena | 1 | `EAGAIN` | — | — | — |
| 2 | stock | 1 | 10.18 | 59.16 | 148960 | 1415 |
| 2 | zfs | 1 | 58.38 | 5.96 | 110920 | 208 |
| 2 | zfs-sync | 1 | 63.81 | 6.30 | 111160 | 219 |
| 2 | stock | 2 | 10.48 | 58.40 | 147816 | 1367 |
| 2 | zfs | 2 | 68.47 | 3.89 | 110408 | 200 |
| 2 | zfs-sync | 2 | 60.37 | 6.69 | 111880 | 237 |
| 2 | arena | 2 | `EAGAIN` | — | — | — |
| 2 | zfs | 3 | 66.70 | 4.18 | 110648 | 206 |
| 2 | zfs-sync | 3 | 65.19 | 6.36 | 111320 | 223 |
| 2 | arena | 3 | `EAGAIN` | — | — | — |
| 2 | stock | 3 | 11.03 | 57.42 | 146912 | 1330 |
