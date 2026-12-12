# Sustained durable writes on local mirrors

Compare the ordinary TideFS named ublk device with an OpenZFS zvol. Both
use fresh, two-member mirrors with 256 MiB partitions in preallocated
images. The same KVM guest kernel, CPU and memory limits, virtio devices,
and QEMU `cache=none` apply to both carriers. The OpenZFS arm uses checksums,
4 KiB volume blocks, no compression or deduplication, and `sync=standard`.

Use a quiet disposable Linux host with KVM and at least 774 MiB free in
private scratch on a filesystem that supports direct I/O. Run with
Python 3.11 or later, QEMU, `sfdisk`, `cpio`, `gzip`, `readelf`, and a C
compiler with static libc. Pass the installed TideFS CLI, its full source
revision and SHA-256, BusyBox, matching uncompressed Linux modules, and
the installed OpenZFS tools with their libraries. The runner does not
need access to host block devices or a host ZFS pool.

```sh
python3 -IBu validation/sustained-mirror-zvol/run.py \
  "$SOURCE_REVISION" "$CLI_SHA256" "$CLI" "$KERNEL" "$BUSYBOX" \
  "$UBLK_KO" "$ZFS_KO" "$SPL_KO" "$ZFS" "$ZPOOL" "$NEW_ARTIFACTS"
```

The runner alternates three trials per carrier. Each trial seeds and checks
the full 64 MiB image, then starts a fresh guest and issues 12,288 direct
4 KiB writes at queue depth one. It times each write through its own
`fdatasync`, including the first overwrites and any online checkpoint work.
The host kills QEMU after the last reply while the consumer still holds
the device open. Another guest verifies all 16,384 pages, including the
untouched holes and the guard at the end of the volume. TideFS must also
show agreeing inventory selector generations on both members after the cut.

`--profile smoke` runs only one 64-write cut per carrier. It tests the
fixture, not performance. The sustained run reports each trial, median
throughput and p95, and deviation from the median. Exit status 1 with a
complete timing summary means the run did not meet the
[performance gate](../../docs/TEST_SIGNAL_POLICY.md#performance-acceptance).
A missing completion marker, I/O error, or byte mismatch is a failed
trial, not a timing sample. The runner retains failed trial media and
consoles; keep the disposable authentication key and images private.

[`SustainedMirrorOracle.v`](../../proofs/local-root/SustainedMirrorOracle.v)
checks the expected final contents for any sequence of complete rounds on
the 32 hot pages. It checks that untouched pages retain the seed. The
proof does not establish that either implementation persisted the bytes;
the post-cut checks test that. The workload covers a small circular working
set and virtual machine loss, not physical power loss or clustered I/O.

## Diagnose write and sync time

Pass `--phase-breakdown` to time the application's `pwrite` and
`fdatasync` separately. Use the same CLI and guest inputs, and a fresh
artifact directory. The diagnostic sends the same one-write, one-sync
sequence, cuts after the final acknowledgment, and checks all pages after
reopen. It reports total time and p95 for each syscall, plus elapsed time
outside the measured intervals. The two syscall p95s do not add up to the
p95 of the complete operation.

The extra clock reads can perturb timing. Run the default fixture on the
same setup for the performance verdict. A successful diagnostic reports
`MIRRORED-WRITE-PHASES-EXACT`; it does not report a performance pass.
[`MirroredWritePhaseObservation.v`](../../proofs/local-root/MirroredWritePhaseObservation.v)
checks the order of effects and the partition of an acknowledged
interval, assuming an ordered clock and exact observations. Neither the
model nor the syscall split identifies an internal barrier or proves
persistence. The whole-VM cut and cold read supply separate evidence.

## December 12, 2026 result

All six trials recovered the full 64 MiB image exactly, and both TideFS
members had inventory selector generation 17 in every sustained trial.
**Durable-write performance failed.** TideFS reached 48.47% of OpenZFS
median throughput and 2.02× its p95 latency. The OpenZFS reference stayed
within the 5% noise limit in both metrics; TideFS exceeded it for p95.

| Carrier | Trial 1 writes/s / p95 ms | Trial 2 | Trial 3 | Median | Max. deviation from median: writes/s / p95 |
| --- | ---: | ---: | ---: | ---: | ---: |
| TideFS ublk | 189.836 / 5.754 | 192.026 / 5.718 | 182.278 / 6.487 | 189.836 / 5.754 | 3.98% / 12.73% |
| OpenZFS zvol | 390.592 / 2.910 | 391.627 / 2.855 | 391.869 / 2.848 | 391.627 / 2.855 | 0.26% / 1.93% |

- TideFS source: `119d340e15dbdf3bc8c868007b76292db8f76e63`.
  CLI SHA-256: `37c78e2a185496a6a72020adefaeec16e1aee8e2648758b06baa1e3e9ab1b9cd`.
  The byte-identical CLI was verified against the offline receiver's store.
- Kernel: `7.0.0-44-generic` in a networkless guest. The log records the
  hashes of the kernel, OpenZFS binaries and modules, ublk module,
  libraries, and compiled consumer. Sustained log SHA-256:
  `e994b4641715118eddc5770d434b7debc71b20899f24c1a45fd88f0a7e6d4be5`.
- The shared launcher also passed the ordinary volume resize, rollback and
  zeroout cuts and the default M2 torn-selector and corruption refusal
  controls on the same CLI. Control log SHA-256:
  `919b28a88f50e49f28b4b968e0b6fd1cffe4b35c26de1d09990b362903e4cc93`.

<a id="offline-verified-d18cfa27-repeat"></a>

## Offline-verified `d18cfa27` repeat

The same 12,288-write trial recovered every page in all six cuts on
`tidefs/tidefs@d18cfa27c2cb8b38ea6ed711a96c3900fc4adf26`. Both TideFS members
again selected inventory generation 17. **Performance still failed** with
both arms inside the 5% noise limit: TideFS delivered 48.08% of OpenZFS
median throughput at 2.11× its p95 latency.

| Carrier | Trial 1 writes/s / p95 ms | Trial 2 | Trial 3 | Median | Max. deviation from median: writes/s / p95 |
| --- | ---: | ---: | ---: | ---: | ---: |
| TideFS ublk | 179.530 / 6.575 | 185.022 / 6.261 | 177.258 / 6.495 | 179.530 / 6.495 | 3.06% / 3.61% |
| OpenZFS zvol | 368.269 / 3.089 | 373.364 / 3.073 | 374.253 / 3.072 | 373.364 / 3.073 | 1.36% / 0.51% |

The CLI matched the empty offline receiver (SHA-256
`3952a5797e93e1693bc0ec6efe03ac0f7f029964542ad769ca4b68d7f8b02402`).
The sustained log SHA-256 is
`9279f7b95d4a9ef169f291bffa8491da729e2d08bf27cdbbefed15007b781463`.
This repeat is not a measurement of the standalone FLUSH optimizations:
this workload uses a mirror and never queues a second request.
