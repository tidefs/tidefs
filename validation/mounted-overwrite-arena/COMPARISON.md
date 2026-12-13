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
