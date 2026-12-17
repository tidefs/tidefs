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
the installed OpenZFS tools with their libraries. Pass `builtin` instead
of `UBLK_KO` when the guest kernel has `CONFIG_BLK_DEV_UBLK=y`. Use ZFS and
SPL modules built against that same kernel and matching OpenZFS user tools.
Install the tools' runtime libraries outside `/dev`, `/proc` and `/sys`,
which the guest mounts over the initrd at boot.
The runner does not need access to host block devices or a host ZFS pool.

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
show agreeing advanced span generations on both members after the cut.
The host reports [inventory bytes](../power-cut/README.md#check-what-the-raw-selectors-name)
separately. A 256 MiB partition can finish with only ordinary span seals.
That trial measures durable writes and recovery, not checkpoint reuse.
Older generation numbers alone do not establish that a checkpoint ran.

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

## File and volume on one mirror

Run the [clean two-writer workload](../power-cut/README.md#time-two-writers-through-clean-export)
on the matched 256 MiB partitions above. Supply the `zvol_id` executable
from the same OpenZFS installation as `zfs` and `zpool`. The guest has no
udev, and the original and clone can appear in either order.

```sh
python3 -IBu validation/sustained-mirror-zvol/run.py \
  "$SOURCE_REVISION" "$CLI_SHA256" "$CLI" "$KERNEL" "$BUSYBOX" \
  "$UBLK_KO" "$ZFS_KO" "$SPL_KO" "$ZFS" "$ZPOOL" "$NEW_ARTIFACTS" \
  --profile mixed --zvol-id "$ZVOL_ID"
```

Each trial creates a filesystem, a sparse 1 MiB volume, two snapshots
and a volume clone. Both writers use the same mounted Pool on TideFS or
the same zpool on OpenZFS. The same consumer runs 1,536 buffered file
writes and 12,289 direct volume writes. Each 4 KiB write has its own
`fsync`. The guest exports cleanly. A second boot must recover the live
data and saved views, then roll back and verify the volume. This checks
clean shutdown, not the standalone `fdatasync` cut or physical power loss.

The runner alternates three trials per arm. It compares each writer's
throughput and p95 separately, joint throughput through export, drain
time and time from import through the first verified file read. The last
two include guest orchestration. Each metric must meet the measured noise
bound, capped at 5%. A faster writer cannot compensate for a slower one.
The report also counts volume sync replies after the last file sync and
splits that interval into time in `pwrite`, time through `fsync`, and the
remaining time. It counts only the part after the boundary when a call
spans it. These [timings](../../proofs/local-root/MixedMirrorTail.v) do not
identify the publisher's internal work or change the acceptance metrics.
Keep the 16 MiB space-reuse control separate. This larger geometry does
not by itself establish that either implementation reached reuse.

### Measure latency from scheduled file offers

Add `--mixed-file-period-us 10000` to the mixed command to schedule one
file write every 10 ms while the volume writer runs without pacing. Each
writer still has at most one operation in flight, and every write keeps
its own `fsync`. A late writer processes the next scheduled write without
skipping it or resetting its deadline. The workload still verifies clean
reopen, both saved views, and volume rollback.

The runner reports file p95 from the scheduled offer to syscall entry
and from the scheduled offer to `fsync` return. A reply is late if it
returns after the next scheduled offer (one period after its own offer).
The existing syscall-only p95 remains in the output. These percentiles
cannot be added or subtracted to attribute time inside TideFS. In
particular, the pre-syscall time includes earlier requests and client
scheduling, not just Pool admission. The paced run is diagnostic and
does not replace the unpaced acceptance run.

#### Same-guest loop-device check

One run per arm used a pair of disposable 256 MiB tmpfs-backed Linux loop
devices, Linux `7.0.0-44-generic`, block-enabled `tidefs/tidefs@9dced56f8`,
and OpenZFS userspace `2.2.2-0ubuntu9.5` with module `2.4.1-1ubuntu5.1`.
The host ran the same consumer on the live mounts and block devices. Both
arms completed all writes and verified the file, volume, clone, saved
file, untouched ranges, and rollback after export and reimport.

| Metric | TideFS | OpenZFS |
| --- | ---: | ---: |
| File p95, syscall entry to reply | 138.560 ms | 0.649 ms |
| File p95, offer to syscall entry | 125.010 s | 0.173 ms |
| File p95, offer to reply | 125.110 s | 0.816 ms |
| File replies past the 10 ms deadline | 1,536 of 1,536 | 0 of 1,536 |
| Volume replies after the last file sync | 10,791 | 0 |
| Joint writes/s through export | 32.293 | 896.491 |

TideFS accumulated client backlog, then still had a long volume tail.
Pacing alone cannot fix either service deficit. This check did not run
the nested guest harness, estimate run-to-run noise, or qualify disk
durability. For attribution, correlate syscall entry and reply with the
owner's eligibility, issue and durable selection timestamps before
changing admission policy. Logs (SHA-256): TideFS
`e37de1218566dcb1badb83cfda4f0c7ed14893e9760d2e90fbfd9631a9d1e806`;
OpenZFS `e0597ec70c547cdd840ba0500444d6042674f15c3fa18cb6a70373ddf3182e17`.

#### Repeat on a newer block-enabled build

On the same loop-backed geometry and 10 ms offer schedule, a single
TideFS run at `tidefs/tidefs@e041b4e02` spent most of the post-file tail in
`fsync`, not `pwrite`. All 1,536 file and 12,289 volume syncs completed.
Clean export and reimport verified the live data, saved views, clone,
untouched ranges, and volume rollback.

| Metric | Earlier TideFS run | Newer TideFS run |
| --- | ---: | ---: |
| File p95, offer to reply | 125.110 s | 91.419 s |
| File replies past the 10 ms deadline | 1,536 | 1,535 |
| Volume replies after the last file sync | 10,791 | 11,291 |
| Post-file volume tail | 278.259 s | 47.355 s |
| Tail in `pwrite` | 249.405 s | 11.937 s |
| Tail in `fsync` | 28.720 s | 35.291 s |
| Joint writes/s through export | 32.293 | 86.903 |

Do not optimize write admission based on the earlier tail alone. On this
build, trace volume FLUSH through owner wait, durable selection, and reply
before choosing where to change the path. This single repeat did not rerun
OpenZFS or isolate any change between revisions. It does not establish a
speedup, comparable durability under power loss, or performance parity.
CLI SHA-256: `280c0334431f24d89ecb06b9d1ab23f305e578f5f6e112e0bea56103d445f39c`.
Log SHA-256: `e811b34f5017001422abb17687f86950173a9313e34a353f1ab791ed1b48ee49`.

#### Trace volume sync after the file writer finishes

A traced repeat on the same `tidefs/tidefs@e041b4e02` ELF paired all
12,289 client volume `fsync` windows with their mounted callbacks.
Tracefs retained all 205,522 records. After the last file reply, 11,359
volume replies remained. The 29.468 s tail included 20.590 s in `fsync`
and 8.759 s in `pwrite`. Clean export, exact reimport, saved views, clone,
and rollback passed. The file writer missed all 1,536 deadlines.

| Exclusive time inside post-file volume `fsync` | Seconds |
| --- | ---: |
| Before mounted callback entry | 0.611 |
| After mounted callback return | 0.636 |
| Inside callback, outside runtime flush | 1.199 |
| Inside runtime flush, outside shared publication | 0.291 |
| Shared publication, outside prepare and selection | 6.619 |
| Shared prepare | 6.090 |
| Shared selection, outside verification and receipt selection | 0.500 |
| Selection roster verification | 0.560 |
| Receipt selection | 4.083 |

Shared publication accounted for 17.852 s of the 20.590 s in `fsync`.
No call reached the probed full-Pool sync helper within shared selection;
this does not mean the path skipped member barriers. The callback probe
does not separate owner-lock wait from preparation or other callback
work. The largest unseparated interval is inside shared publication.
Measure predecessor verification and dependency planning there before
adding workers or changing the scheduler. Do not remove receipt checks
or barriers based on these timings.

The probe run and untraced repeat varied substantially even on the same
ELF. This is a diagnosis, not a speedup or a power-loss qualification.
Trace SHA-256: `da5a0ed1d576cb9223c3f9eebfed169ab5ee06aaf891d6e3817df54251c7b4e0`.
Transcript SHA-256: `1d5282d9ad21188bb43d5dbc038613f1ee071575346ef26c726a01231be0fae2`.

#### Separate the work around shared prepare and selection

A repeat on the same `tidefs/tidefs@e041b4e02` ELF added probes for root
reservation, mirror predecessor verification, and the dependency batch.
It matched all 12,289 volume syncs and retained all 302,800 trace records.
The post-file tail contained 20.586 s of `fsync` across 11,353 replies.
Of those calls, 11,339 took the probed prepare and selection path. Clean
reimport again verified live data, saved views, clone, and volume rollback.

| Work inside shared publication, outside prepare and selection | Seconds |
| --- | ---: |
| Root reservation | 0.559 |
| Mirror predecessor verification | 0.396 |
| Dependency batch, excluding nested prepare and selection | 5.143 |
| Shared publication outside those probes | 0.577 |

The dependency batch accounted for 77% of this interval. That measurement
includes more than planning: it does not separate existence checks,
appends, and readback. Split those phases before proposing a change. These
timings do not support removing predecessor verification or adding a worker
for it. The run did not change acknowledgment behavior or qualify speed
or power-loss durability.

Trace SHA-256: `f1b42516c74945e7c7f66375f11af62a46f3b28bff1578718787b2141f51ec31`.
Transcript SHA-256: `c736aad24a9041b8ff2ab1a15c8960e303234d370759b6e0e7fb3510595a441d`.

#### Attribute the dependency append cost

On the same `tidefs/tidefs@e041b4e02` ELF, the trace matched all 12,289
volume syncs and retained all 640,196 records. After the last file reply,
11,349 volume replies spent 21.357 s in `fsync`. Of those, 11,335 took the
probed shared prepare and selection path. Each made four dependency
placement calls and four preflighted append calls.

| Work inside the dependency batch, outside prepare and selection | Seconds |
| --- | ---: |
| Preflighted append helper | 4.302 |
| Placement planner | 0.305 |
| Work not separated by these probes | 1.173 |

The append helper accounted for 74% of the batch interval. Its time
includes allocating the receipt generation, hashing the payload, and
staging the replicas and their receipts. It is not a measurement of
device writes alone. Receipt lookup and post-prepare readback did not
have uniquely resolved probes in this trace; their cost is not zero.

Price whether appending a whole prepared batch can avoid repeated member
setup while retaining exact per-object receipts and both durability
stages. Extra per-object workers would compete for the same two members
and do not remove that work. This trace gives no reason to remove
verification or change the acknowledgment floor. All writes completed;
clean reimport verified the live data, saved views, clone, untouched
ranges, and rollback. This was not a throughput or power-loss test.

Trace SHA-256: `f85ed351ff31066f349ee0dbaf784ce5d74a67ab511d4d00d4ed4b9533e5116b`.
Transcript SHA-256: `36c9ecf17e27976d3456ec2f216b01d039eb912935120ba2ea2d6e9a67ce1208`.

### Three matched mixed trials on 0c2830283

**Clean recovery passed. Performance failed.** All six fresh mirrors
reopened with exact live data, saved views and rollback. TideFS passed
the original readiness checks on both mounts. The `--profile mixed`
command above exited 1 after the last export: every median missed the
target, and five TideFS metrics exceeded 5% variation.

The default offline Nix install and runner came from
`0c2830283efd52e0237658fe47d61e8f50f6d1a7`. Both arms used QEMU 8.2.2
with KVM, two vCPUs, 1 GiB RAM, Linux `7.0.0-44-generic`, `cache=none`
and the same guest image. OpenZFS tools reported `2.4.1-1` and the
module `2.4.1-1ubuntu5.1`. The outer VM reported 0.101% aggregate CPU
steal over the run. That does not rule out short stalls.

Rows follow execution order. Each writer's rate runs from the common
start to its last sync. Joint rate includes export. Drain starts at the
last sync of either writer. Import ends at the first verified file read.

| Trial | System | File writes/s | File p95 ms | Volume writes/s | Volume p95 ms | Joint writes/s | Drain ms | Import ms |
| ---: | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | OpenZFS | 318.112 | 3.458 | 351.656 | 3.243 | 394.411 | 106.218 | 323.476 |
| 1 | TideFS | 8.844 | 147.279 | 28.549 | 122.421 | 32.062 | 733.416 | 17084.146 |
| 2 | TideFS | 8.016 | 171.883 | 27.421 | 132.570 | 30.795 | 778.310 | 11113.366 |
| 2 | OpenZFS | 320.101 | 3.415 | 348.487 | 3.224 | 390.834 | 109.184 | 315.604 |
| 3 | OpenZFS | 323.817 | 3.356 | 351.992 | 3.204 | 394.781 | 106.661 | 313.414 |
| 3 | TideFS | 8.787 | 153.191 | 29.354 | 123.457 | 32.956 | 843.256 | 25198.879 |

Ratios use unrounded medians. Variation is the largest absolute deviation
from that system's median, divided by the median.

| Metric | TideFS | OpenZFS | TideFS / OpenZFS | TideFS variation | OpenZFS variation |
| --- | ---: | ---: | ---: | ---: | ---: |
| File writes/s | 8.787 | 320.101 | 0.02745 | 8.77% | 1.16% |
| File p95 ms | 153.191 | 3.415 | 44.853 | 12.20% | 1.73% |
| Volume writes/s | 28.549 | 351.656 | 0.08118 | 3.95% | 0.90% |
| Volume p95 ms | 123.457 | 3.224 | 38.298 | 7.38% | 0.61% |
| Joint writes/s through export | 32.062 | 394.411 | 0.08129 | 3.95% | 0.91% |
| Drain ms | 778.310 | 106.661 | 7.297 | 8.34% | 2.37% |
| Import ms | 17084.146 | 315.604 | 54.132 | 47.50% | 2.49% |

**Work after the file writer finishes matters.** The file counter advanced
during 1,076, 1,146 and 1,086 TideFS volume overwrites. Yet the last volume
sync returned **256.781, 256.556 and 243.852 seconds** after the last file
sync. The slowest entire OpenZFS run through export took 35.373 seconds.
Even 95% of that run's throughput would require finishing in 37.235 seconds.
Eliminating all time before the last file sync cannot suffice if the
remaining interval stays unchanged. These timestamps do not say how many
writes remained or distinguish deferred work from per-write cost.

| Evidence | SHA-256 |
| --- | --- |
| Installed CLI | `129974bb2b16dbd9bd5aca571f0c064accffae063e15467f67f0be7030c23f28` |
| Shared consumer | `02c9ab63308afd4765cde675482b62067dd2099fc5efec3171aebf1eba6b456f` |
| Runner output | `8d44c9b065f33a96950cd12779381156d020bb1ff0975239e7403a5b4d8298df` |

### Cold readiness on the installed 47f11c544 build

All four boots of **one clean export** passed. The installed default Nix
CLI ran the mixed workload above on two fresh 256 MiB partitions. The
1 GiB writer guest completed 12,289 volume syncs and 1,536 file syncs.
It detached both disks and exported. Each cold guest used hash-checked
copies of both original images and the same test key.

| Boot order | Guest RAM | Guest script | Import to first verified file read | After rollback |
| ---: | ---: | --- | ---: | --- |
| 1 | 1 GiB | Original | 14.683 s | Pass |
| 2 | 2 GiB | Original | 9.411 s | Pass |
| 3 | 2 GiB | With timeout report | 9.732 s | Pass |
| 4 | 1 GiB | With timeout report | 22.549 s | Pass |

The runner used Linux `7.0.0-44-generic`, QEMU 8.2.2, KVM, two vCPUs and
`cache=none`. Each boot required two `EXPORTED` labels, checked the live
file, volume, clone and saved file, then exported. After volume rollback
it mounted again, verified the rolled-back device and exported a second
time. Both mounts kept the 500-poll limit. The table does not time the
second mount. First read includes attachment, not just the owner's wait.

On timeout the [guest script](../power-cut/mixed-mirror) now reports
`M2:mixed-timeout` in `ublk-reopen.console`. Check `phase` for
`after-export` or `after-rollback`, `volume` for the requested disk and
`wait` for the last failed check: `fuse` (mount), `status` (Pool status)
or `ublk` (serving message and disk). The guest still exits with failure.
Isolated BusyBox checks forced all three waits in both phases. Each failed
on poll 500 after 499 sleeps. None of the four real boots timed out.

This did not reproduce the [earlier failure](#cold-readiness-failure-on-1fcd0f3c5).
The inputs and build changed. These boots do not show what changed the
result or replace the three independent paired trials against OpenZFS.

| Input or console | SHA-256 |
| --- | --- |
| Installed CLI | `eb7d8e2ab38fa27f0477146233f3b51b99da7bf739e560b463ba72f73f1d9a66` |
| Exported image A | `479fd1194f8a8bab908139128f8a265a0116ba2832e8741dc235b92623ba758e` |
| Exported image B | `d5fb4d51cbb28bc227f8fff3e51298f50af62d4749cea66de9153649bc0cfd6b` |
| Guest script with timeout report | `bae8c2db2d4457f0c85610eef14cb6c8e36075800a5f8535562f546d569a84ce` |
| Write | `bafdb0ac0429b2c2e7cdee09dc597b01d08e4beef14619f4e1b162b8afe761e4` |
| Cold 1 | `6cd8c1afed0e3e517af3959c88d05932c66bdacc8a0f94152271b3db5730fefd` |
| Cold 2 | `73d0ff79e90c557fb4c506037569ed146934ccc4598142b75137df54e4b44735` |
| Cold 3 | `234c1f6831b5bdca68f5bf27531fc19770660fe8481a22e3c54602ae2b1e1c8c` |
| Cold 4 | `976720b13e614308f237e87f9d548ac2be9ae6079d8980ca30ad7ee6686d18fe` |

### Cold readiness failure on 1fcd0f3c5

**Failed first pair.** OpenZFS 2.4.1 completed the clean trial and cold
checks. TideFS completed both write streams, detached and exported. On
the next boot both labels were valid and `EXPORTED`. The CLI reported
an import time of 5 ms, but the guest did not reach the first verified
read. It exited after the owner's readiness wait (500 polls, 50 ms sleep
between attempts). The runner stopped. There is no paired timing result.

The failed boot had changed both labels to `ACTIVE`. On a private copy
of those images, a diagnostic guest required that state and allowed up to
3,500 polls. FUSE was still absent at poll 500. The first file read passed
35.370 s after starting import. Live data, saved views and rollback then
checked out. The mount after rollback also exceeded 500 polls. This retry
tests an interrupted import, **not** a fresh clean export. Do not extend
the acceptance wait or treat the CLI's import time as time to usable data.

| Input or evidence | Version or SHA-256 |
| --- | --- |
| Installed TideFS CLI from `1fcd0f3c5` | `191e883f17b2087786e1e5d0e55e4dcebbad111b67c674b057e9abce1760fdad` |
| Kernel and ZFS modules | `7.0.0-44-generic`, `2.4.1-1ubuntu5.1` |
| OpenZFS tools | `2.4.1-1` |
| TideFS write console | `3d564787b01acd4307d79f71c778fdba8fa17ac8a894aad67a9c79fafca8056e` |
| TideFS cold console | `b67428cbde4f0d1b51c922ce1a04760d3d46fef53e150b98727bb1a56841be8f` |

#### Where the interrupted import spent its time

Two further boots used separate copies of the failed pair, both starting
`ACTIVE`. Neither changes the failed clean result. Both used the diagnostic
wait above and the same installed CLI.

1. **Guest counters.** Sample `/sys/block/vd{a,b}/stat` before launching
   the owner and when `/mnt` has a FUSE mount and `pool status` succeeds.
   This took 29.982 s. During that interval the two disks completed 60,566
   and 560 reads, respectively, transferring 1,080.438 and 678.742 MiB
   (third field, in 512-byte sectors). Neither read count increased through
   the two block attachments. The first file check passed 30.363 s after
   starting import. Live data, saved views and rollback passed. The owner
   after rollback took another 29.127 s to reach readiness.
2. **Repeated ranges.** Trace QEMU `blk_co_preadv` and `blk_co_pwritev`
   from boot through the first export, without rollback. Clip reads to each
   partition and count every covered sector, splitting the trace at the
   first pair of 4 KiB writes to partition offset zero. On **each** member
   the distinct ranges on both sides were identical: `[0, 224)` and
   `[255.75, 256)` MiB. Every sector in those ranges appeared at least
   once before the writes and at least twice afterwards.

| Member | Read before first write pair (MiB) | Read afterwards (MiB) | Distinct across both (MiB) |
| --- | ---: | ---: | ---: |
| A | 378.504 | 773.211 | 224.250 |
| B | 231.152 | 451.473 | 224.250 |

The second interval includes verification and shutdown. QEMU counts
requests, including guest readahead, not distinct Rust calls or physical
device reads. Equal offsets do not imply equal contents or permission to
reuse a prior validation. These measurements locate the main delay before
attachment and establish repeated I/O, not its cost per function.

#### Three receipt scans dominate owner open

Two diagnostic boots used `1fcd0f3c5` with elapsed time, process CPU and
receipt counts added to the owner log. One used another copy of the
interrupted pair. The other used a copy exported by the range-trace boot
above, before rollback. Both verified live and saved data and exported.
Neither is the original clean trial. Both kept the longer diagnostic wait.

| Interval (wall seconds) | `ACTIVE` retry | Re-exported copy |
| --- | ---: | ---: |
| Access probe: open member stores | 2.050 | 2.094 |
| Access probe: check receipt ceiling and inventory | 6.040 | 4.715 |
| Writable preflight: open member stores | 1.651 | 1.592 |
| Writable preflight: check receipt ceiling and inventory | 4.530 | 4.238 |
| Writable open: open member stores | 1.541 | 1.573 |
| Writable open: check receipt ceiling and inventory | 4.312 | 4.153 |
| **Entire owner open**, from access probe start through `open_owner` return | **20.615** | **18.814** |

Each of the three passes through `Pool::open_with_mode`'s receipt check
collected **73,822 candidates per member**. Across the three passes,
`Device::placement_receipt_candidates` on the first member took 11.964
and 10.088 s, respectively, versus 1.300 and 1.355 s on the second.
This includes finding keys and fetching frames, not just device service.
The three receipt checks together took 14.883 and 13.106 wall seconds
(7.08 and 6.68 process CPU seconds from `/proc/self/stat`). Both calls
to `PoolRuntime::open` combined took 2.949 and 1.885 **milliseconds**.
The table omits small stages from its breakdown, not from its total.

The measurements point to the Pool receipt reader, not the dataset root
decoder. They do not explain the asymmetry or establish a speedup. CLI
SHA-256 `f07474f0bdc0f5719d2756f476e133eb228ee8a2bbf132e408abb05cf44fea88`;
console SHA-256 in table order:
`95ee0f744218c0541b6febc7c38b79efc3d8b6fc38215b0cdf1b0a9095e827ae`,
`3eaf35dbe0419006996e6fb8d6a6a182f0caafdd43b231a38c831ce2baab27d2`.

#### Memory at mirror readiness

Two boots used the original `1fcd0f3c5` CLI, the same diagnostic initrd
and byte-identical copies of the re-exported pair above. Both required
`EXPORTED` labels, verified the live and saved views and exported before
rollback. The only QEMU setting changed was guest RAM. The diagnostic
wait remained in place. These are single observations, not clean trials.

| Guest RAM | Owner peak RSS (MiB) | Owner RSS at readiness (MiB) | Guest reads | MiB read | Wall seconds |
| --- | ---: | ---: | ---: | ---: | ---: |
| 1 GiB | 409.305 | 402.676 | 131,758 | 2,261.938 | 60.531 |
| 2 GiB | 409.496 | 402.527 | 803 | 1,355.000 | 11.636 |

Sample `VmHWM` and `VmRSS` in `/proc/$owner/status` when FUSE and
`pool status` are ready, before the first block attachment. Count time
and completed guest disk reads from just before launching the owner.
The peak covers the whole process through readiness. It does not isolate
the receipt maps, distinguish live allocations from retained heap pages,
or include the guest's block cache. Do not infer a minimum RAM size or a
cause for the extra reads from this pair. Repeat at both sizes when
changing import memory use. Console SHA-256 in table order:
`1eca3ccd2ad9c13ef4b3f85c8220a8ec9484a8d962e46f9d29cc7da467052715`,
`d568f5f96d7e2a24b7ea484c2ca7e26e15a4706cd3442424c778d0253123fe19`.

#### File cache pressure during mirror import

Four fresh boots repeated the diagnostic above in the order shown. Only
guest RAM changed. Each boot used the installed `1fcd0f3c5` CLI, a common
diagnostic initrd and byte-identical copies of the re-exported members.
All four checked both `EXPORTED` labels, the live file and volume, the
clone and the saved file, then exported cleanly. The longer diagnostic
wait and stop before rollback still apply.

| RAM (GiB) | Seconds to ready | Peak RSS (MiB) | Reads A / B | Total MiB read | File pages reclaimed | File refaults |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | 35.940 | 409.250 | 62,589 / 559 | 1,774.082 | 144,090 | 107,285 |
| 2 | 12.832 | 409.344 | 423 / 362 | 1,355.000 | 0 | 0 |
| 2 | 13.036 | 409.273 | 483 / 362 | 1,355.000 | 0 | 0 |
| 1 | 39.247 | 409.473 | 67,239 / 6,129 | 1,857.559 | 173,571 | 128,653 |

From owner launch to FUSE and status readiness, take the change in reads
and sectors from `/sys/block/{vda,vdb}/stat` and in `pgsteal_file` and
`workingset_refault_file` from `/proc/vmstat`. Neither swap counter moved.
At 4 KiB per page, the two refault counts correspond to 429,140 and
514,612 KiB. The extra reads over the 2 GiB runs were 429,140 and 514,620
KiB. These guest-wide counts agree within 8 KiB. They do not identify the
evicted records or the allocation that displaced them.

Test two costs separately. At 1 GiB, check whether reducing peak memory
also reduces refaults and the many small reads on A. At 2 GiB, check
whether the owner still reads 1,355 MiB before the first block attachment
even without reclaim. Neither a smaller map nor more RAM eliminates the
need to measure repeated verification. These boots do not qualify the
standard readiness deadline or compare throughput with OpenZFS.

Console SHA-256 in boot order:
`c0cd1a997b73f0b2bfb0daf05f575c232500329244ee28b96b2c430a9036ae9e`,
`35c12039ceca57748c10ef4244c570c23cec23aee30f9f5910f617587c2ade40`,
`ea6788fa5d4f3dad64628859b378b63e4aac99581f5a84549cb0122f2f9d0713`,
`ebe112f2b7646e2dc8fd9436114043831884f8399022a77bbf6ac8e2715ad20d`.

#### Live receipt storage during cold import

**Streaming the raw candidates alone leaves at least 58 MiB in two maps.**
When the [Pool](../../crates/tidefs-local-object-store/src/pool/mod.rs)
finished collecting the second member's candidates, both maps still held
the first member's receipts. These counts matched in all three scans at
both 2 and 1 GiB of guest RAM. Do not sum successive scans or count two
raw batches at once.

| Storage live together | Calculation | Bytes |
| --- | --- | ---: |
| Object map | 73,822 × (32-byte key + 232-byte receipt + 160 bytes of target vectors) | 31,300,528 |
| Generation map | 73,822 × (8-byte key + 232-byte receipt + 160 bytes of target vectors) | 29,528,800 |
| Second member's raw candidates | 131,072 reserved slots × 56 bytes + 25,468,590 bytes of payload buffers | 32,808,622 |
| **Total counted** | **89.30 MiB** | **93,637,950** |

In a diagnostic build of `c7fbe3dd4`, count the candidate vector capacity
and each raw buffer capacity just after `placement_receipt_candidates`.
After reducing each member in `discover_placement_receipt_inventory`,
count occupied keys and values by `size_of` in each map. Add capacity
times element size for each receipt's targets and optional replay targets
(8,268,064 and 3,543,456 bytes per map). The generation map owns a clone.
This excludes unused tree slots, links, allocator overhead and other
owner state. It is not an RSS breakdown or a predicted saving.

Both fresh boots used copies of the re-exported pair above. Both verified
live and saved data and exported before rollback. The diagnostic wait
and extra traversal rule out a readiness or performance claim.
SHA-256 of diagnostic CLI, 2 GiB console and 1 GiB console, respectively:
`2f24226d0e72387c11a9ffc3fda82d6da75b05f99e8932768276435b8f5378be`,
`6c485a3461845eb0dfdb1ee6b723352e7defb3a506906316ea33be49144868dd`,
`83b91c2fe7b8c6c32f0f1c4e1025cda06014d5e4a1328524a5c4459ecac4f11a`.


#### Compact receipt ceiling on the same cold mirror

The installed trial `024971ed1` replaced only the receipt-generation ceiling
check for an eligible direct pair. The exact no-patch parent was `fae0195b0`.
Both signed offline installs passed their local crash, corruption and native
handoff checks. Each cold test booted Linux `7.0.0-44-generic` from a fresh
copy of the same clean exported mirror after 1,536 file and 12,289 volume
writes with sync. It checked the live data, saved file, clone, rollback and
export, without extending readiness waits. The owner high-water mark was
sampled at mount and status readiness, before attaching the first volume.

The first 1 GiB trial reached an exact first file read on both builds.
The candidate then timed out waiting for FUSE after rollback; the parent
completed. In a separate alternating repeat, all three arms per build and
RAM size completed. These medians exclude the initial pair, not the failure
from the result:

| Guest RAM | First verified read, parent / trial | Peak owner RAM, parent / trial |
| --- | ---: | ---: |
| 1 GiB | 22.562 / 21.362 s | 413.516 / 318.121 MiB |
| 2 GiB | 11.029 / 9.519 s | 413.676 / 318.105 MiB |

The repeat confirms the memory reduction. It does not explain the initial
remount timeout or establish a better 1 GiB tail. This is not a matched
OpenZFS comparison. `MirrorReceiptErrorOrder.v` checks that the minimum
error rank preserves the old member and slot ordering; the model does not
predict allocation cost, mount latency, or kernel reclaim.

**Interrupted mirror reservation.** Both signed builds also completed the
[six-boot mounted cut](../power-cut/README.md#recover-the-same-interrupted-reservation-through-a-mounted-owner)
on packaged Linux `7.3.8`. The standalone read-only attachment and the
mounted read-only export left both member images unchanged. A second cut
held the lagging member's receipt sync; the next two boots recovered the
prior bytes and the successor's acknowledged file and volume writes.
The two carrier logs matched byte for byte. Rocq independently checked
`ReceiptCeiling.v` before these runs. This fixture does not reproduce the
1 GiB remount timeout after a large rollback.

| Evidence | SHA-256 |
| --- | --- |
| First failed candidate console | `76d038b1da7459cf44078e9ca33b0bc663acf05a66986216abb63f9a8112be37` |
| Alternating repeat log | `8c1808a1bcec32e6b64beb927509eae5a2af0beeaa393b49f6da2fda222a534e` |
| Twelve cold consoles | `c05e638384b5196b0477ef6500ad37d12f3b6354a9b07c125f80a4968ee21a91` |
| Formal check log | `98947528583cd9e6683763c7dc5d2b29c5013773295e5beeba36d772305d59b7` |
| Mounted cut log, both builds | `36405fc7bee9e83fd605b8ab215553bc11f6983905d55cf736a75ff3da62c3ce` |
| Parent six-boot console manifest | `a6db3974279fec2381ef028c727e0cd28cfc8a5c81bd24f8915aca40273975d6` |
| Trial six-boot console manifest | `4f4653ceefa76f44aa400cde585eb70f140f4f7f0330db5a01478166629e1d7f` |

**Signed replay with mirrored rollback space recovery.** The same exported
media and fixed polls were replayed on `tidefs/tidefs@7600ff336` with and
without the compact check (`tidefs/tidefs@0ebafe792`). Both exact signed
packages passed offline transfer and the packaged native gates. The compact
build finished all four matched cold runs. The control finished three; one
1 GiB run stopped at the first FUSE mount after export (500 polls, 27.533 s,
232,276 file-cache refaults). At 2 GiB the two measured remounts took 9.071 s
with the check and 11.112 s without it, with zero refaults in both arms.
Peak owner memory remained about 318 MiB with the check and 414 MiB without
it at both RAM sizes. These results verify the scoped memory reduction and
exact reads on the successful runs. The 1 GiB readiness tail remains open;
this is not an OpenZFS throughput comparison.

| Evidence | SHA-256 |
| --- | --- |
| Signed replay log | `28576b989145188cdc061bfb0f880f3fa61481fe49c7381e39ef50a012f15341` |
| Guest console manifest | `f7f60ba264dd0491f1d4db281d2ba248ffd7384e0c02bb6349e94b31d0520d4e` |
| Timed-out control console | `9b16ef5a01b86d4db05af93c2d6f3e5b6cddecfbb03debd416f68a8512f66112` |

#### The parent also timed out after rollback at 1 GiB

Another same-media replay sampled the guest's block and file-cache counters
at the start and end of the first mount, the offline rollback and the
second mount. Both readiness waits kept their original 500-poll limit.
The parent reached the first verified read and completed rollback, then
hit the same `wait=fuse` timeout as the initial compact trial. Its owner
had opened the two block devices but was not yet ready. This reproduces
the boundary without the compact check; it does not prove that the patch
has no effect on the tail.

| Guest RAM | Build | Remount wall time | File-cache refaults |
| --- | --- | ---: | ---: |
| 1 GiB | Parent | 24.772 s; 27.116 s; timeout at 27.753 s | 222,919; 234,910; 253,403 |
| 1 GiB | Compact | 21.649 s; 21.249 s; 16.613 s | 222,125; 231,222; 203,380 |
| 2 GiB | Parent | 11.008 s | 0 |
| 2 GiB | Compact | 9.363 s | 0 |

At 2 GiB, both matched remounts read 456.50 MiB across the members. The 1 GiB
parent read 1,450.41 MiB by the timeout, an extra 993.91 MiB. The 253,403
refaults represent about 989.86 MiB at 4 KiB per page. Neither swap
counter moved. These guest-wide totals are consistent with rereads;
they do not identify which member reads to omit.
All other replays verified the rolled-back volume and exported cleanly.

| Evidence | SHA-256 |
| --- | --- |
| Phase replay log | `49e6bed4010b16c036b3fe40bb3c74e5837bac8ad71fc80a40093cf23e56682e` |
| Parent timeout console | `a688dc5842d5bd7890f8069dffddc9892d7d4c515f0887bac2d84d543a559e94` |
| Nine-console manifest, including the 2 GiB smoke | `908fc54d32476d6085fd92463278891e24cdc36b4ff36ed69e9eb67075aa118c` |

#### Generation density on the exported mirror

The [same current slots](#receipt-locality-on-the-exported-mirror) held
73,822 distinct generations per member, from 1 to 96,229 with 22,407
holes. Both members' last reservation markers read 98,343. All current
receipt keys and full payloads matched across members. This is a useful
input for [direct indexing](../../docs/design/adaptive-storage.md#avoid-sorting-a-dense-generation-range),
not evidence that older pools stay dense.

This read-only count used the previously imported images. In receipt-key
order take the little-endian `u64` generation at payload offset 48 in each
selected [V3 receipt](../../crates/tidefs-local-object-store/src/placement_receipt_wire.rs).
The concatenated generations on each member had SHA-256
`f7a0e47afa215b62b573d5e45562b216e28283098028b1e387f581bbbbe0c45f`.
Reading the last marker here does not replace Pool's authority check.

#### Receipt locality on the exported mirror

**Keep exact reads for this layout.** In waves of 256 keys, even an
optimistic 16 KiB grouping saves only 1,178 of 73,822 calls per member
(1.6%). The least extra transfer at that call count is 8,659,676 bytes
(20.6%). These are calculated contiguous reads, not guest I/O or timings.

The input was the re-exported `1fcd0f3c5` pair used above. A read-only
walk followed 26 sealed spans and the active tail on each member. There
was no checkpoint. Of 76,891 ordinary receipt puts, 3,070 were retired.
All three canonical selectors agreed on sequence 206,295. Count just
that frame among 15,244 prepared versions. An independent count by
receipt header and key gave the same ordered offsets and lengths. Both
members had 73,822 current frames of 569 bytes each, consistent with the
owner's candidate counts. This layout check relies on the earlier import
for integrity. Searching for headers cannot select a valid inventory.

| Keys per wave | Max span | Frame pages summed over waves | Planned reads | Requested bytes |
| ---: | ---: | ---: | ---: | ---: |
| 1 | Exact | 84,029 | 73,822 | 42,004,718 |
| 256 | 4 KiB | 83,842 | 73,558 | 42,359,209 |
| 256 | 16 KiB | 83,842 | 72,644 | 50,664,394 |
| 1,024 | 16 KiB | 83,316 | 69,181 | 75,893,902 |
| 4,096 | 16 KiB | 81,123 | 58,048 | 145,483,633 |

To reproduce the bound, take consecutive waves in receipt-key order.
Count each 4 KiB page touched by a frame once per wave, excluding gaps.
There were only 45,062 distinct pages across the whole member. Most
frames that share a page land in different waves.

Within each wave sort frames by offset. For each prefix, try every last
group of consecutive whole frames that fits the span cap. Add one call
and the group's full byte span to the best cost for the previous prefix,
starting at `(0, 0)`. Minimize calls first, then bytes. This calculation
allows arbitrary gaps and ignores span boundaries, alignment, retries and
the cost of sorting. It does not authorize those reads. Layout SHA-256
per member, in key order over little-endian `u64` pairs of partition-relative
offset and frame length:
`17fbfdb7981b5b00577e79fa91ed899340997783cd83656de1eb325e4c530454`.

## Same-kernel recovery smoke on Linux 7.3.8

Both arms booted the same x86-64 Linux 7.3.8 image with built-in ublk.
The guest kernel used the repository's stable config fragment with the
options needed by the reference modules, without TideFS native modules.
OpenZFS 2.4.5 used SPL and ZFS modules built against that config and its
matching symbol table. The user tools' library search paths were relocated
out of `/dev` without changing the OpenZFS source. The original location
lost access to `libzfs` when the guest mounted devtmpfs; the runner now
rejects that input before starting a VM.

Each carrier seeded 16,384 pages, acknowledged 64 `pwrite`/`fdatasync`
pairs, and was cut while the device was still open. A separate boot
checked all 16,384 pages byte for byte. The same runner and TideFS CLI
also passed both arms on Linux 7.0.0-44-generic with matching external
modules. These are smoke tests, not sustained timing or physical cuts.

| Input or result | Revision or SHA-256 |
| --- | --- |
| TideFS CLI source | `0929e0fd7528224f9c85773a5779491428efce23` |
| Installed TideFS CLI | `370a00749031cdc73befa5966144fe030a42b6910c9b93bedbeafbfe1a0284a5` |
| Linux 7.3.8 guest image | `a2b9effcaf51c3d41466a1c57f9e5c48049e7ea1625c3aca7aac13e568c62e9f` |
| Built-in ublk and shadowed-path refusal log | `c9b86dfcdd2b46e73cbc8d8e8e556cc3c0477d41c407e3e00d36f0d0c8806811` |
| External ublk module control log | `f84a127e23906a0362c0c912020ccc59eefbc7a742a5ace841ebb675be64df5e` |

### OpenZFS build on the exact packaged kernel

The same-kernel smoke above used a reference-enabled kernel, not the
image in the offline package. On December 12, 2026, OpenZFS 2.4.5 did
not configure against the actual Linux `7.3.8` build from
`tidefs/tidefs@39d5cac6db7c0ef6c3041ece6755fde346646ba3`. Its probe confirmed
`CONFIG_MODULES=y` with the same unwrapped Clang used by the package's
native modules, then rejected the absence of `CONFIG_ZLIB_DEFLATE`.
No benchmark trial ran on that image. A run with a stock or reference-enabled
kernel can diagnose throughput and latency, but it does not supply a
measurement on the exact packaged kernel. Keep those results separate.

| Artifact | SHA-256 |
| --- | --- |
| Offline package kernel image | `5843baea027dd51e94cf0c0bdafb1eb7dcc0d1d31ea6c48898dff48ab54b3bcc` |
| OpenZFS 2.4.5 source archive | `d67b9492c4457e0825fe9265e5a5fd4d7563b0d0a75ca91e5bcf9674f1d3dfec` |
| OpenZFS configure log | `2eac9f09a00ec9e5c6b6b056d2f765f1d4c0e15720aa9136826cafbc413c44c3` |

A separate Ubuntu `6.8.0-147-generic` smoke recovered all 16,384 pages
with OpenZFS 2.2.2, but the installed TideFS CLI correctly refused to
attach ublk on a kernel older than Linux 7.0. No sustained timing ran.
Do not disable the TideFS preflight to make the comparator run.
TideFS refusal console SHA-256: `b3a292001da39458c32cc8aba279eb81c1f67a3428057183409e6b2effce8f05`.

### Stock Linux 7.0 recovery control

The authenticated offline install of `tidefs/tidefs@39d5cac6` passed both
smoke arms on stock Ubuntu `7.0.0-44-generic`. Each arm acknowledged 64
separately synced 4 KiB writes before the whole-VM cut and verified all
16,384 pages on a fresh boot. The smoke profile does not compare the
two backing selectors directly. This qualifies the comparator setup,
not sustained timing or the packaged Linux `7.3.8` image.

The kernel and modules came from Ubuntu Noble HWE packages at
`7.0.0-44.44~24.04.1`. The ZFS and SPL modules and the Resolute OpenZFS
user tools were all `2.4.1-1ubuntu5.1`. The reference tools used their
matching archive libraries; only the library search path was relocated
for the initrd. The QA host kernel and its OpenZFS install were unchanged.

| Artifact | SHA-256 |
| --- | --- |
| Offline-installed TideFS CLI | `0487203e125a6a947ba19e5f22a1b8e20c058dd38944f09a51e26092169a7abd` |
| Ubuntu stock kernel image | `b9bf9d1463a63a53512e473f3589e66097eb6d40981d6059af231b6ef251a3b9` |
| Staged comparator checksum list | `385c3dd766217659f569f192826a4a0d978b269654521990afe28752b3596b92` |
| Smoke console | `42d5ecc24c8eadca793e815c9f99015853223d1834ad82860d865a2855bcc5c9` |

### Sustained stock Linux 7.0 result on 9aee41c3

**Performance failed; all cut checks passed.** The offline-installed CLI
from `9aee41c369ff826ba894667fbdfda57aa0c8375d` used the same signed stock
Linux `7.0.0-44-generic` as OpenZFS `2.4.1-1ubuntu5.1`. This is not a
comparison on the packaged Linux `7.3.8` kernel. Each arm acknowledged
12,288 synced 4 KiB writes before the whole VM was cut. Reopen verified all
16,384 pages per trial, including untouched pages. All three TideFS trials
reopened with both members at inventory selector generation 17.

| Median | TideFS ublk | OpenZFS zvol |
| --- | ---: | ---: |
| Synced writes/s | 186.919 | 378.278 |
| p95 latency | 5.920 ms | 3.002 ms |
| Max deviation, rate / p95 | 0.10% / 0.70% | 1.26% / 1.41% |

TideFS delivered 49.4% of OpenZFS throughput with 1.97× its p95 latency.
The QA guest sampled its own virtual disk and CPU counters every two seconds.
Across the three write-VM windows per arm, the backing virtual disk recorded
37,712–37,885 flush completions for TideFS and 12,479–12,532 for OpenZFS;
QA guest CPU steal was 0.73–0.81 and 0.38–0.50 CPU-seconds, respectively.
These windows include boot and are bracketed by the samples. They do not
count physical-media flushes, isolate the timed write loop, or attribute the
extra flushes to a particular TideFS layer.

Sustained log SHA-256:
`49f5f9ccb045a0d3e05532c94267341617295269f872a0ee8f9cc3929aace2b0`.
Separate guest-counter log SHA-256:
`96c4728fb3edd421af8e06035ab26181636ecf10d9c50d6dbcdd66f05e61fa7a`.

### Sustained stock Linux 7.0 result: excessive timing variation

On the same offline-installed `tidefs/tidefs@39d5cac6` CLI and stock
kernel, all six trials completed 12,288 separately synced 4 KiB writes
before the whole-VM cut. Each cold boot verified all 16,384 pages, and
the two TideFS selectors agreed after every cut.

| Trial | TideFS writes/s / p95 ms | OpenZFS writes/s / p95 ms |
| --- | ---: | ---: |
| 1 | 96.631 / 13.483 | 167.877 / 8.211 |
| 2 | 116.813 / 12.428 | 391.611 / 2.909 |
| 3 | 189.107 / 5.759 | 379.936 / 2.975 |
| Median | 116.813 / 12.428 | 379.936 / 2.975 |
| Max deviation from median | 61.89% / 53.66% | 55.81% / 175.95% |

**Timing was inconclusive.** Both arms exceeded the 5% noise limit. Do
not use these medians to infer a change in performance. The prior
[stable comparison](#offline-verified-0c350861) still shows a shortfall;
no run on the packaged Linux `7.3.8` kernel is implied here.

Six-trial console SHA-256: `b238a8d3da027b314647b20b61ce398f779b3748fee0c4983ab673d3fcde11d4`.

### Exact installed `96076eebf` on stock Linux 7.0

The December 17, 2026 run used the QA-signed, disconnected install of
`96076eebf7779fa20b151a646e19c9b90061412c`. Both arms used stock Linux
`7.0.0-44-generic` and the same preallocated 256 MiB mirror geometry,
QEMU KVM and `cache=none` on private tmpfs. The archive reference used
OpenZFS userspace `2.2.2-0ubuntu9.5` and ZFS/SPL modules
`2.4.1-1ubuntu5.1`; only library placement was adapted to the initrd.
This is not a packaged Linux `7.3.8` or a physical power-cut comparison.

Both smoke arms and all six sustained trials recovered 16,384 exact
pages after QEMU SIGKILL. Each sustained trial acknowledged 12,288
separately synced 4 KiB writes before the cut; the TideFS members held
matching advanced raw selector generation 15 in all three trials.

| Median | TideFS ublk | OpenZFS zvol |
| --- | ---: | ---: |
| Synced writes/s | 486.455 | 1,966.636 |
| p95 latency | 2.599 ms | 0.510 ms |
| Maximum deviation, rate / p95 | 2.08% / 0.42% | 11.51% / 1.52% |

**The performance gate remains open.** The harness returned 1 for the
sustained comparison; OpenZFS throughput exceeded the 5% noise limit.
The observed throughput and p95 gaps point in the same direction as
the earlier stable failure. Do not treat these ratios as calibrated
parity margins or infer a regression from runs on different backing
media. Keep the untraced acceptance series separate from diagnostic
member-I/O or phase timing. Rounded evidence above is for ublk only;
it does not measure degraded FUSE handoff or the mixed file/volume path.

| Artifact | SHA-256 |
| --- | --- |
| Offline-installed TideFS CLI | `6a63379058d6af6fa8cae3695fd3f54fe19d262ed563643491d2fa1e351d24e7` |
| Stock kernel image | `b9bf9d1463a63a53512e473f3589e66097eb6d40981d6059af231b6ef251a3b9` |
| Install, smoke and sustained evidence manifest | `ddb0de0a3fd02d6feb818aec636a2ba65a7d2a4c71ac1081ac29bb05a93e8cf8` |

### Exact installed `db0f1a7c` on stock Linux 7.0

**Cold recovery passed. The stable sustained comparison failed the
performance gate.** On December 17, 2026 UTC, the
[disconnected QA-signed install](../offline-transfer/README.md#offline-verified-db0f1a7c)
ran with the same stock Linux `7.0.0-44-generic` in both arms. Both used
KVM, `cache=none` and two preallocated 256 MiB partitions in fresh raw
images on private tmpfs. The reference used OpenZFS userspace
`2.2.2-0ubuntu9.5` and ZFS/SPL modules `2.4.1-1ubuntu5.1`. The experiment
did not use the packaged Linux `7.3.8` kernel.

Each of the three pairs submitted 12,288 queue-depth-one 4 KiB direct
writes per arm, each followed by `fdatasync`. After SIGKILL of the whole
writer VM, every fresh guest checked all 16,384 volume pages. The two
TideFS member inventories agreed on generation 15 in all three trials.

| Metric | TideFS ublk | OpenZFS zvol |
| --- | ---: | ---: |
| Median synced writes/s | 476.811 | 2,212.458 |
| Median p95 | 2.559 ms | 0.516 ms |
| Maximum deviation from median, rate / p95 | 3.53% / 0.33% | 4.92% / 3.11% |

Both arms stayed within 5%. TideFS delivered 21.6% of the reference
throughput and took 4.96 times as long at p95. This result is for the
fixed standalone volume workload, not mixed file/volume timing, degraded
rebuild, or physical power loss.

Three separate, matched 64-write pairs traced guest block requests
within the consumer's `fdatasync` calls. Each TideFS member issued 194
writes, 130 pure flushes and one read within the measured calls; each
zvol member issued 64 writes and 64 pure flushes. Time with either
member's request in flight covered 7.9–10.0% of the *difference* in
consumer sync time across the pairs. The remaining difference was
118.6–119.3 ms per 64 writes. That interval can include kernel waits,
scheduling, buffered I/O handling and publisher work; the trace does not
assign it to any one of them. These short traced runs do not measure
sustained performance or time on a physical device. Reducing request
service time alone would not explain most of this short-fixture gap.

| Artifact | SHA-256 |
| --- | --- |
| Offline-installed TideFS CLI | `64237f8dba6904be6c66a9d8e64976b1a80655fd9a4f782617ce105efccddf75` |
| Stock kernel image | `b9bf9d1463a63a53512e473f3589e66097eb6d40981d6059af231b6ef251a3b9` |
| Install, smoke and sustained evidence manifest | `955c176471fb308a2032e3bfabc28cd2c1166d169543e0d904ba4518908b03d5` |
| Three traced smoke pairs, cold runs and input manifest | `813113aac9af4e079d1f869b313fed5c9d3819f8e661c9fd5735194a1c3c8cfc` |

#### Where the standalone sync waited

Three other 64-write pairs traced prepare and selection on the same
installed ELF. All six arms recovered all 16,384 pages. The first pair
measured Pool stages and raw member `fdatasync`; two more used a side
port to collect scheduler and positioned-I/O events. A separate serial
trace dump triggered a guest soft-lockup warning before cold reopen;
that run is excluded. No production code, queue settings, locks or
barriers changed.

Every TideFS sync entered both Pool stages. Each stage called
`fdatasync` once per member. The first sync also called two more outside
those stages. In the first pair, prepare and selection accounted for
135.634 of 168.098 ms of consumer sync time. All member `fdatasync` spans,
counting concurrent calls only once, accounted for 31.179 ms. The two
side-port pairs spent 36.252 of 245.707 ms and 33.752 of 160.679 ms in
member `fdatasync`. These syscall spans are not block-request service
time and do not measure a physical disk.

In the side-port traces, the slowest syncs were 129.609 and 54.196 ms.
Each contained two overlapping 96-byte positioned reads at the same
raw offset, one per member, in the prepare witness path. The earlier
stage-only trace also put its 54.702 ms outlier inside that prepare
stage but did not trace positioned reads. The two side-port runs had
median prepare-read unions of only 18 µs per sync; reducing the number
of routine reads does not explain the steady gap. These measurements
locate the outliers in a syscall, not in a device request, and cannot
separate host scheduling and guest page-cache behavior in that span.

The right-member helper started twice per sync. Median guest delay
from its wakeup to running was 33–35 µs per launch; median runnable
but off-CPU time for the owner was 0 µs per sync in both side-port
traces. This does not measure host vCPU stalls or the cost of spawning.
It does not justify retrying [the existing failed worker reuse trial](../../docs/PRODUCT_BACKLOG.md)
or removing ordered verification. To evaluate another design, account
for prepare, selection and the work outside both stages on the same
complete operation, and verify equal recovery and bounded debt before
claiming a speedup.

| Diagnostic | SHA-256 |
| --- | --- |
| Pool stages, member sync and per-write accounting | `eea48c674c6ce63c8ea2ae4891532b51445389f97233d218fbf0fd319be8ff67` |
| Two side-port pairs and verified accounting | `313e4a72272210c786189a8d2e3d58aba7f87ff4ef7d51cf034cf5ea227bfd0f` |
| Rejected serial dump | `97859ac393b3d1b68aa27903cf23f112130e968fe29b96d39f5bca36cb57bef0` |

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

## December 14, 2026 contended repeat

All six 12,288-write trials recovered all 16,384 volume pages on an
independent boot after SIGKILL of the write guest with its descriptor
still open. Both TideFS members had span generation 17 in every trial.
The selected inventories were empty, so this run does not show live
reuse. The CLI came from the published cold pack custody revision;
these comparison volumes did not use pack backing.

| Arm | Writes/s, trials 1 / 2 / 3 | Median writes/s | p95 ms, trials 1 / 2 / 3 | Median p95 ms |
| --- | ---: | ---: | ---: | ---: |
| TideFS ublk | 94.410 / 107.629 / 31.234 | 94.410 | 25.603 / 16.004 / 126.559 | 25.603 |
| OpenZFS zvol | 340.014 / 270.837 / 54.683 | 270.837 | 3.614 / 4.457 / 75.756 | 4.457 |

TideFS reached 34.9% of zvol median throughput at 5.74× its p95 in
this run. The QA guest lost 23.380% of CPU time to host contention
across the run. Both arms exceeded the 5% stability limit; the runner
exited 1. The timings do not qualify parity or estimate a regression
against an earlier build. The separate [timed xfstests repeat](../mirrored-block-xfstests/README.md#december-14-2026-contended-repeat)
passed functionally but also ran under host contention.

- Source: `7ac8c316a5148769dcdd8c90cfcfa44eef873892`.
- Optimized CLI SHA-256: `5095e7358c0899d9504c77a74d5849447cb43a59083a9633c6d5a4d8b9e37bd8`.
- Kernel `7.0.0-44-generic`, ZFS module `2.4.1-1ubuntu5.1`, and ZFS
  userspace `2.2.2-0ubuntu9.5`; default sustained profile without tracing.
- Sustained result log SHA-256: `65441eb31c77b1965dcf972b9cc6e9e5d5fb90f5ff93eac1d4021473644a2076`.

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

<a id="offline-verified-b9c0b688-phases"></a>

## Offline-verified `b9c0b688`: the gap is in `fdatasync`

All six uninstrumented trials and all six diagnostic trials recovered all
16,384 pages after the whole-VM cut. Both uninstrumented arms stayed
within 1.26% of their own medians for throughput and p95. **Performance
still failed:** TideFS delivered 189.445 writes/s at 5.783 ms p95, versus
392.376 writes/s at 2.866 ms for OpenZFS (48.28% of throughput, 2.02× p95).
The uninstrumented consumer binary matches the earlier `d18cfa27` trial.

| Diagnostic carrier | Median write total | Median sync total | Write p95 | Sync p95 |
| --- | ---: | ---: | ---: | ---: |
| TideFS ublk | 3.950 s | 62.522 s | 0.440 ms | 5.764 ms |
| OpenZFS zvol | 2.199 s | 30.206 s | 0.290 ms | 2.787 ms |

Across the three pairs, time inside `fdatasync` explains 94.54–95.06%
of the extra TideFS elapsed time. The diagnostic series had 2.67% and
3.84% lower median throughput than the uninstrumented series; total p95
was 6.74% and 5.15% higher, respectively. These separate runs do not isolate
the cost of instrumentation from run-to-run variation. Use the default
series for acceptance. Trace the existing mirrored publisher and member
barriers next; the syscall boundary does not identify which internal
work is responsible. No barrier or runtime code changed.

| Artifact | SHA-256 |
| --- | --- |
| Offline-verified CLI | `762e2a231cd9e7483aa9ee4dcaed6cd6b55134a50773236ef856e12b5946c648` |
| Default sustained log | `6ec691d383e3b1afe6e95c62dcf15ae2c9871baa714b31ee02ea254063d8cfca` |
| Diagnostic sustained log | `573bac9e7068d8c6190bd9f72c3673a3dc49a414769f64f2692955a221a1b35f` |
| Rocq check log | `f0532d0e8a885018e887fe9f2fc1415078fabe8f12825919a931ee3c625a3996` |

<a id="offline-verified-b9c0b688-member-io"></a>

## Guest member I/O during `fdatasync`

Add `--profile smoke --member-trace` to the same runner command. This
starts a trace only in the disposable write guest and uses the ordinary
consumer binary, not `--phase-breakdown`. The host cuts the whole guest
with its descriptor still open. On the offline-verified `b9c0b688` CLI,
three independent pairs completed 64 overwrites and recovered all 16,384
pages per arm. The final two used the stricter trace-text event-count
check; both first-pair traces also pass that check on replay. The
untraced smoke recovered exact bytes on both arms too.

Each entry below is a sum across the 64 application sync intervals, in
milliseconds. Concurrent requests on either backing member count once.
Flush overlap is a subset of member overlap, not an additional cost.

| Pair | TideFS sync | Member overlap | Flush overlap | No member request in flight | OpenZFS sync | Member overlap | Flush overlap | No member request in flight |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | 353.096 | 220.693 | 137.532 | 132.403 | 146.851 | 107.873 | 74.937 | 38.978 |
| 2 | 339.559 | 216.459 | 136.791 | 123.100 | 145.110 | 105.896 | 73.803 | 39.214 |
| 3 | 320.958 | 204.233 | 129.096 | 116.725 | 145.228 | 107.773 | 74.897 | 37.455 |

In each pair, 54.7–56.9% of the extra TideFS sync time overlapped
an issued member request. Each member received 196 writes, 136 pure
flushes and one read during TideFS sync windows, versus 64 writes and 64
flushes on OpenZFS. The remainder is not a CPU measure: it also includes
work or waiting before requests are issued and between completions. This
captures guest-visible issue and completion, not physical media timing,
and the short sample does not quantify sustained checkpoint costs.
Neither the default benchmark nor runtime barriers changed.

`MirroredMemberOverlap.v` proves the interval accounting bound and
partition under complete intervals. The Linux runner checks trace loss,
matched issue and completion, all successful consumer syncs, and cold
readback. Neither supplies a proof that every overlapping request is
causal. Missing, duplicate and lossy trace events were rejected on
replay. Evidence manifest SHA-256: `bc495541880b1a1a0b63ec7c4e5c0acb43387c1231dc1b571750247e737def3e`.

## Host I/O dispatch diagnostic

Changing both QEMU member drives to `aio=io_uring` and giving each drive
its own `iothread` did not yield a repeatable gain. The comparison kept
`cache=none` and the same two 256 MiB partitions per arm, backed by fresh
raw files on the same ext4 filesystem. QEMU 8.2.2 ran Linux
`7.0.0-44-generic` in KVM. TideFS used a release CLI from
`tidefs/tidefs@fc2d18456`. OpenZFS used the Ubuntu `2.4.1-1ubuntu5.1`
module and `2.2.2-0ubuntu9.5` tools.

Each arm ran 1,024 serial 4 KiB direct writes, with a separate
`fdatasync` after each write. The run reversed the order of the dispatch
settings and the carrier order in the second block. The numbers below
are in repeat order within each row.

| Carrier | Host dispatch | Writes/s | p95 (ms) |
| --- | --- | --- | --- |
| TideFS ublk | Default | 9.550; 40.139 | 250.058; 67.550 |
| TideFS ublk | io_uring + I/O threads | 27.833; 9.806 | 133.512; 309.969 |
| OpenZFS zvol | Default | 152.530; 47.957 | 18.989; 68.379 |
| OpenZFS zvol | io_uring + I/O threads | 240.104; 30.175 | 5.141; 105.920 |

Every writer acknowledged all writes before the host killed QEMU with
the original descriptor still open. Fresh guests verified all 16,384
pages per arm. The short TideFS run did not advance the inventory
selector past generation 2; the normal sustained runner stopped at
that assertion. A separate boot of each preserved cut image supplied
the byte check and clean export. No timed sample was rerun or replaced.

Both carriers reversed direction between repeats. These results do not
isolate worker dispatch, qualify sustained reuse, or justify changing
the default. There is no new acceptance result or physical power-cut
result. No publisher, recovery rule, or acceptance threshold changed.

CLI SHA-256: `38f194e87246d3cebc7c729a8a6b135d31b93ab540b54cad5e4a607691c9cabe`.
Timing log, separate TideFS cold log, and console manifest SHA-256:
`a40f5b30c216bf8c6db8351cf469f1b9c15e81d67b3c935397fdcff018e649b3`,
`25b3d33d68cc546471d4e7ebcc339db333cc579407d6e88d893e2a380115061b`,
`96e517fc00096c2157df067f2d2562e8264be84e505dcccde59cbb67fc82977a`.

## Persistent block backing diagnostic

Bypassing the intermediate ext4 filesystem made both carriers faster
in both repeats. It did not close the serial durability gap. On the
persistent block path, TideFS reached 171–181 writes/s at 6.48–6.81 ms
p95, versus 412–419 writes/s at 2.81–3.07 ms for OpenZFS.

Each inner KVM guest used two identical 256 MiB partitions, QEMU 8.2.2
with `cache=none`, and Linux `7.0.0-44-generic`. The control used fresh
raw files on the outer guest's ext4 root. For the block path, two
separate persistent 3 GiB virtual SCSI disks in the outer guest each
supplied fresh slices through device-mapper linear mappings. Their
Proxmox zvols used 16 KiB blocks and `sync=standard`. Both backing
paths ultimately used the same host storage pool. This was not a test
of independent physical device survival, nor does it isolate ext4
software time from differences in the virtual disk paths.

The release TideFS CLI from `tidefs/tidefs@fc2d18456` and OpenZFS
`2.4.1-1ubuntu5.1` with `2.2.2-0ubuntu9.5` tools each ran 1,024 serial
4 KiB direct writes, each with its own `fdatasync`. The second block
reversed the order of the backing settings and the carriers.

| Carrier | Outer backing | Writes/s, by repeat | p95 ms, by repeat |
| --- | --- | --- | --- |
| TideFS ublk | ext4 files | 145.046; 131.107 | 8.445; 9.701 |
| TideFS ublk | persistent block | 171.029; 180.638 | 6.803; 6.481 |
| OpenZFS zvol | ext4 files | 291.824; 315.476 | 3.997; 3.665 |
| OpenZFS zvol | persistent block | 419.401; 412.102 | 2.810; 3.066 |

Every writer acknowledged all writes before the host killed the inner
QEMU with the original descriptor still open. Fresh guests verified
all 16,384 pages per arm and exported. The timing runner's span
inspector expected a regular file and stopped before the two TideFS
block-backed cold boots. After the runs, a separate check read the same
cut block devices into files for span inspection and booted the
original block pair for each byte check. No timing sample was replaced.
All short TideFS arms remained at inventory generation 2; they do not
qualify sustained reuse. No default, publisher, or acceptance threshold
changed.

CLI SHA-256: `38f194e87246d3cebc7c729a8a6b135d31b93ab540b54cad5e4a607691c9cabe`.
Timing log, separate block-backed cold log, and console manifest SHA-256:
`762e761eb7f730fc48b168691d5c0daaf7bd80e6ebb5557ee508da0a6410fe70`,
`0623ba94aee7647a849d87cbfb87f86277c19776da2ede873ddff5b42d895e02`,
`9c05236c3f4f76ba09c523104cf79c67a96561f88fcd60ad2a763954433f3fed`.

## Two ordered member writes

A diagnostic probe tested whether two ordered durability stages alone
consume the entire zvol budget. Each stage issued one aligned 4 KiB
`O_DIRECT` write and `fdatasync` in parallel on the two members. The
probe waited for both members before starting the next stage. It reused
one worker thread and alternated two banks at 32 addresses. It did not
run ublk, write TideFS records, verify writes inline, or fold a log.

Three rounds rotated the order of the probe and the unmodified ublk and
zvol arms. Each ran 12,288 operations on Linux `7.0.0-44-generic` in KVM
with two fresh 256 MiB partitions per arm, QEMU `cache=none` and images
on the same ext4 filesystem. The ublk CLI was a release build from
`tidefs/tidefs@b5c202f32`, not an offline Nix install. OpenZFS used the
Ubuntu `2.4.1-1ubuntu5.1` module and `2.2.2-0ubuntu9.5` tools.

| Arm | Writes/s, three rounds | p95 ms, three rounds |
| --- | --- | --- |
| TideFS ublk | 126.256; 125.326; 179.926 | 8.928; 9.246; 6.318 |
| Two ordered raw writes | 335.280; 425.221; 421.700 | 3.318; 2.656; 2.684 |
| OpenZFS zvol | 264.472; 353.420; 333.189 | 4.256; 3.208; 3.513 |

The probe left 0.799, 0.478 and 0.630 ms per operation, respectively,
when subtracting its mean cycle time from the corresponding zvol mean
cycle time. At least one metric in every arm varied more than 20% from
its median. The experiment does not establish a hardware lower bound or
predict a product p95. Measure verification, dispatch and repeated folds
together in the actual publisher. Neither two waits nor a smaller record
alone determines whether the publisher can reach parity.

After SIGKILL of the whole write guest with descriptors still open,
each independent cold boot verified all 16,384 volume pages (ublk and
zvol) or all 256 latest bank pages (probe). Both TideFS members had
inventory selector generation 17 in every round. The probe tests final
bytes, not intermediate selection, reader pins, publication or physical
power loss. No runtime or acknowledgement rule changed.

CLI SHA-256: `3c87452fdce2e41df6c082acaeab460c67e4c618ed0ff45aa3cac6472da3f120`.
Timing and cold result log SHA-256:
`75a71dcbb423ce616c1b26106eb0aa00c153bdb0bb60468b99e95d919c1ff339`.

## Prewritten outer ext4 images

Writing all the outer ext4 extents before starting the guest made both
stacks faster but left the durable-write gap. The prewritten TideFS
path reached 40–41% of prewritten zvol throughput at about 2.48 times
its p95. This was a phase-timed diagnostic, not parity acceptance.

Each arm used two new 258 MiB raw images with identical GPT partitions,
QEMU `cache=none`, Linux `7.0.0-44-generic`, and the same 12,288 direct
4 KiB overwrites, each followed by `fdatasync`. After `posix_fallocate`,
the prewritten arm wrote all image bytes as zeros; both arms synced the
files before creating the partition tables. `filefrag -sv` confirmed
66,038 unwritten 4 KiB blocks per reserved image before seed and none on
the prewritten images before seed, after seed, after the write cut, or
after reopening. The second round reversed the four-arm order.

| Guest disk images | TideFS writes/s | OpenZFS writes/s | TideFS p95 ms | OpenZFS p95 ms |
| --- | --- | --- | --- | --- |
| Reserved | 166.190 / 174.552 | 372.981 / 360.520 | 6.996 / 6.550 | 3.040 / 3.131 |
| Prewritten | 201.001 / 203.459 | 498.497 / 494.628 | 5.779 / 5.777 | 2.328 / 2.333 |

Every VM was killed while its original writer was still open. In a
separate guest every arm checked all 16,384 pages; both TideFS members
agreed on inventory generation 17. This isolates an image preparation
cost, not the physical latency of each durability stage. The runtime,
format, cache policy and acceptance runner are unchanged.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Release source | `66c2fac7bcaabea154dcac3405b18d4a9eeb09cf` |
| Release CLI | `83a839fe3f5c377975fb3b0d335dc8de4af3b8a316992e634539ca1cdd55760a` |
| Diagnostic runner | `2ae8ad9f9b3a92937bf0b077e5b89d0d0708358e6497236329b802cefa126a77` |
| First round log | `2796455cb95fd9a85e5acea7826d8a28739620a0a4f97c4d665da332f4ae8070` |
| Reverse round log | `dfa3d124ef92efc7c9be497707084536df139c3be276890f105f7bfb37cb0f39` |

## Compact selected overwrite trial

A private build (`8045b14004107b4b74fb24cf9ff88c01a0e04004`) used the
ordinary mirror selector to publish one immutable 4 KiB replacement and a
bounded replay prefix in place of materializing the map on every sync. It
kept both ordered durability stages and folded the prefix into the ordinary
map, reusing the already written payload objects. It was never enabled in
an upstream build. The implementation put the prefix in the selected
body, not a walk through older canonical receipts.

A traced smoke run acknowledged 69 direct writes with `fdatasync`, including
66 compact publications and two 31-record folds. The original ublk file
descriptor returned the exact hot set, a hole and a distant guard. QEMU was
then killed without closing the writer. A fresh guest with both original
members recovered the last four records and checked all 16,384 pages.
This does not test either member alone, a torn selection, snapshot reads,
or power loss on physical hardware.

The untraced sustained comparison used Linux `7.0.0-44-generic`, the
Ubuntu OpenZFS `2.4.1-1ubuntu5.1` module and `2.2.2-0ubuntu9.5` tools,
and the checked-in alternating three-pair runner. Each arm started with
fresh mirror images and acknowledged 12,288 direct 4 KiB writes, each
with its own `fdatasync`. After a whole-VM SIGKILL, each fresh guest
verified all 16,384 volume pages. The two TideFS members agreed on
inventory selector generation 11 in all three trials.

| Arm | Writes/s, three rounds | p95 ms, three rounds |
| --- | --- | --- |
| TideFS ublk, compact prefix | 18.052; 143.500; 184.158 | 177.650; 9.005; 6.125 |
| OpenZFS zvol | 215.906; 341.945; 339.684 | 8.512; 3.316; 3.284 |

Median TideFS throughput was 42.2% of zvol, and p95 was 2.72 times as
high. The run did not meet the runner's stability criterion. Even the
fastest TideFS throughput result fell below the slowest zvol result.
This is a failed diagnostic, not an offline-installed acceptance test or
a controlled estimate of the change relative to stock TideFS. In
particular, the cut did not equalize ending fold debt; no timed xfstests
or single-member rebuild ran on this build. Reducing the prepared graph
in this implementation did not close the gap. Do not enable it.

CLI SHA-256: `acb02cc77e6f51ba9440b2588050914eca479359723c4efa3441a63441b94189`.
Timing and console manifest SHA-256:
`64d479df2d2dd9d834148c44030977b667b18d7e0cdc6641075d2e85039b239b`.

## Which stage the serial mirror waits for

The existing bounded two-member publisher used its ordinary prepare and
selection for 12,224 of 12,288 direct 4 KiB writes, each followed by
`fdatasync`. The remaining 64 attempts did not enter those stages. The
private timing build (`9053b098005821f32ff9b3366a21086d086f7646`, based on
`tidefs/tidefs@6a32b959f`) did not change writes or acknowledgements.

| Observed scope | Calls | Wall time in scope |
| --- | ---: | ---: |
| Prepare, including both members | 12,224 | 124.709 s |
| Selection, including both members | 12,224 | 81.344 s |
| Full Pool barrier | 128 | 0.799 s |
| Receipt refill | 15 | 0.173 s |

Every ordinary prepare and selection span contained two positioned Store
`fdatasync` calls, one per member. The union of the two Pool stages was
206.053 of 270.605 elapsed seconds (76.1%). The union of all 48,896 traced
Store `fdatasync` intervals was 173.932 seconds; count overlapping member
calls once. These intervals include time waiting for the OS and guest.
They do not measure physical device flushes and the Store probe does not
count calls outside that positioned I/O path. The full-barrier and refill
spans together accounted for less than one second; eliminating only their
observed time would not close the gap.

Linux `7.0.0-44-generic` served both disposable raw members. After the
write loop and trace collection, the host killed QEMU with the writer's
ublk descriptor still open. A fresh guest with both original members
verified all 16,384 pages. This was an instrumented, single-arm diagnostic
under variable host load, not a timed acceptance run, single-survivor
rebuild or a physical power cut. No durability stage was removed.

CLI SHA-256: `3740659928f85e035d01f44e755ff384a5ed2a6ae287f8f0e5f551027a0809a5`.
Timing and console manifest SHA-256:
`b566adf6e9189a011ee213501b56bdc3f8052bb73d69e074d91149e286b00a27`.

<a id="offline-verified-0c350861"></a>

## Offline repeat after paired FLUSH and standalone read changes

The default package from `tidefs/tidefs@0c350861881166f033a0f418e954f1e410fda4e2`
was installed on an authenticated offline receiver. All six sustained arms
on Linux `7.0.0-44-generic` acknowledged 12,288 direct 4 KiB writes with a
separate sync per write. After the guest kill, fresh guests verified all
16,384 pages per arm. The two TideFS members agreed on the inventory selector.

| Median | TideFS ublk | OpenZFS zvol |
| --- | ---: | ---: |
| Writes/s | 187.640 | 389.694 |
| Per-write p95 latency (ms) | 5.869 | 2.861 |

**Performance failed.** TideFS reached 48.15% of OpenZFS throughput with
2.05× p95 latency. Both carriers were inside the noise limit. This single
queue cannot exercise FLUSH pairing across volumes. It measures the
combined build, not the cost of any one change or physical power loss.

Signed offline manifest SHA-256:
`10fd31fd198c09089da89fb0ae47eb9472706f8ab898719be69a8bc841a5db18`.
Six-arm log SHA-256:
`6988112bfcbdbf9bca9adc3085ec5c4ae2fd80c13f8700bab95e7993483d2779`.

## Installed first-FLUSH build: unstable sustained run

The default package from `tidefs/tidefs@b5e0b8bdf` recovered all 16,384
pages in all six trials on Linux `7.0.0-44-generic`. Each arm ran 12,288
4 KiB direct writes, each followed by `fdatasync`, before its guest cut.
The median was 131.243 writes/s at 9.418 ms p95 for TideFS and 244.641
writes/s at 5.393 ms p95 for OpenZFS 2.4.1. Both arms varied by more than
35% from their respective medians on at least one metric. Do not compare
these medians with older runs or credit the first-FLUSH change with a
sustained speedup. The [stable comparison](#offline-verified-0c350861)
remains the evidence for the performance shortfall.

CLI SHA-256: `f5445017ad026346c47572ed9871111afbdc07bdeeaf4e6dc7c632dbd98e9115`.
Console SHA-256: `d628b3ea308647fdec0552dd787eb5bc284db8170181dda6cfa833c8d01c80c1`.

### Where the volume tail spent its time on `29a174f2f`

All three matched pairs on December 13, 2026 passed clean export, exact cold
access, and volume rollback. **The performance gate failed.** Median
throughput through export was 30.545 writes/s for TideFS and 408.367 for
OpenZFS. Median first verified file read after cold import was 23.219 s
and 6.386 s, respectively. Neither the speed target nor the run's 5%
spread check passed. The results describe this run, not a regression
against another machine or revision.

After the last file `fsync`, TideFS still had 89.6–90.3% of its volume
replies left. Volume `pwrite` accounted for 74.7–75.4% of that interval
in each trial. The measurement locates the delay at the application
boundary; it does not separate owner-lock waits, checkpoint work, media
I/O, or the cost of staging the next block.

Both two-vCPU KVM guests used Linux `7.0.0-44-generic` and the same
256 MiB-per-member mirror geometry. The TideFS guest used the signed,
disconnected-install CLI from `29a174f2fcfb577dea2a078cc314a4da8100ff6d`
(SHA-256 `0ee37dbea2dc1ed1a1b0a41126b32a388289e6fb49297a760c6c27c41dbd43d6`),
with the fixture from `d821b1a79` (published as `a1ab8eb62`). Each arm
ran 12,289 volume and 1,536 file writes with a separate `fsync` after
each 4 KiB write. The kernel is the comparator kernel, not the packaged
carrier kernel. The tail measurements do not affect acceptance limits.

| Pair | Arm | Volume replies left | Tail (s) | `pwrite` (s) | `fsync` (s) | Other (s) | Through export (writes/s) |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | OpenZFS | 10,776 | 30.431 | 2.341 | 27.949 | 0.141 | 394.485 |
| 1 | TideFS | 11,084 | 262.104 | 197.593 | 64.365 | 0.146 | 30.545 |
| 2 | TideFS | 11,096 | 244.144 | 182.353 | 61.649 | 0.142 | 32.592 |
| 2 | OpenZFS | 10,760 | 29.387 | 2.310 | 26.935 | 0.142 | 408.367 |
| 3 | OpenZFS | 10,782 | 28.662 | 2.337 | 26.185 | 0.140 | 415.781 |
| 3 | TideFS | 11,014 | 292.734 | 219.321 | 73.263 | 0.149 | 29.487 |

The first setup refused stale comparator library hashes before booting a
guest. The measured run used the same pinned kernel and OpenZFS tools
with a freshly hashed runtime-library snapshot; no failed setup is a
sample. QA host aggregate CPU steal was 0.17% over the run (not per-guest
steal). SHA-256 of the full transcript: `66cb5b52f2768519b988120cb74b0629d3c2165a080da82ab2da37d916f60ad5`;
comparator library manifest: `22213cb9907efd2a00286e82a7634df4b7785a7a559aa1978a6280ba947e9d0f`.

### Foreground checkpoint during the volume tail

One instrumented write arm on the same installed `29a174f2f` CLI located
**198.339 of 203.208 seconds** of tail `pwrite` time in the existing
pre-write checkpoint call. This is measured wall time inside the call,
not time spent in physical I/O. It excludes time before the last file
`fsync`. The run did **not** pass cold recovery or qualify as a matched
performance sample.

The 256 MiB mirror completed 12,289 volume and 1,536 file writes and
exported cleanly. After the last file `fsync`, the volume returned 11,102
more writes and spent 199.865 s inside the mounted write backend,
including the 198.339 s in its nested checkpoint call. The trace contained
49,156 of 49,156 expected probe events on one worker. The guest sent the
trace over a separate virtio port only after export and exited without a
watchdog warning. Two earlier attempts writing trace data to the kernel
console hit the guest watchdog and were rejected. Rocq checked nesting
and interval clipping; the parser checked the actual event sequence.

The first cold boot saw both labels `EXPORTED` but reached 500 readiness
polls without a FUSE mount. It never reached the content checks. A boot
of byte-identical copies of the resulting members saw both labels
`ACTIVE` and refused the clean-export leg before mounting, as designed.
A separate recovery boot started with new copies of those same active
members and extended only its initial FUSE readiness bound. The installed
CLI was unchanged. It read the first verified file after 27.996 s, then
checked the live file, live volume, saved file and clone. It verified the
rolled-back volume after another import and exported cleanly. The original
media stayed byte-identical. This recovers the retained data; it does not
turn the initial clean reopen into a pass.

To collect a comparable diagnostic, add `--mounted-write-trace` to the
`--profile mixed` command. Use an unstripped CLI and a guest kernel with
uprobes and built-in virtio console support. The runner captures one TideFS
write arm and checks cold recovery and rollback before reporting its timing.
The diagnostic does not run OpenZFS or score acceptance. It retains the
compressed capture and any failed trial's console and member images.

| Evidence | SHA-256 |
| --- | --- |
| Complete compressed trace | `9dc772dcf1ac909577dfd9f4ace09b6809fd8f04a6a2a05f304a5463201fe45d` |
| Write and export console | `75924aad6bc3c9bba66f6bf99c219d54ec848c47b33738d18941dd8bea450594` |
| Cold FUSE readiness timeout | `8d35fa14ef907dcb93ed214ee885d34f02615c5e11c83f64aadb285f305f85da` |
| Cold retry refusal on active labels | `0bb1802ac0466badbb59e306a9df375a1dea1185e2a03dc4e5c2dcc539304e83` |
| Exact active-member recovery and rollback | `63feaf6369794ba0acb46987170a4c4797f2d6a5c5cfcf0dcfc867c065fe2e97` |

### File reclaim dominated the traced checkpoint

On the same installed CLI, `--mounted-checkpoint-phases` attributed
**173.866 of 185.909 seconds** of the foreground checkpoint to draining
queued file reclaim after the last file `fsync`. There were 190.811 s of
volume `pwrite` and 65.484 s of volume `fsync` left in that interval.
The 256 MiB mirror completed all 12,289 volume and 1,536 file syncs.
Cold reopen passed the original bound: the first verified file read took
15.391 s. The live file and volume, saved file and clone, volume after
rollback, and clean export all passed. This does not resolve the earlier
cold readiness timeout. This run is not an OpenZFS comparison.

| Call on the mounted volume write worker | Calls (whole run) | Wall seconds (after last file sync) |
| --- | ---: | ---: |
| Drain queued file reclaim | 7,726 | 173.866 |
| Advance file reclaim protection | 38,623 | 4.998 |
| Volume retirement checkpoint | 7,726 | 5.166 |
| ↳ Walk selected raw predecessor ancestry | 7,726 | 0.737 |
| ↳ Select the prepared retirement inventory | 0 | 0.000 |
| Other foreground checkpoint work | — | 1.878 |

The nested rows are part of the 5.166 s, not additional costs. This trace
measures elapsed time inside calls, not physical I/O. It rules out the
probed retirement selector as the dominant cost on this worker, not
selector work in other paths. Removing only the measured file drain
would still leave 82.575 s of the 256.441 s post-file tail in this run.
Retain reclaim service, space reservation and all durable barriers while
reducing the file queue cost; do not treat skipping that work as a fix.

Add `--mounted-checkpoint-phases` alongside `--mounted-write-trace`
only for the recorded CLI. The digest guard binds offsets to that ELF;
the compiler emitted several distinct retirement specializations. The
parser retained 172,774 of 172,774 events and attributes nested calls on
the volume worker only. [CheckpointPhaseTrace](../../proofs/local-root/CheckpointPhaseTrace.v)
checks the disjoint interval sum and its complement; it does not prove
that the compiled probe targets match the source or that reclaim is safe.

| Evidence | SHA-256 |
| --- | --- |
| Complete compressed phase trace | `f5eb8af2c6d9af96a7d55fdcee58db3a139e6c1b9b095a77ac460ed3637b498e` |
| Cold reopen and rollback console | `ff8dc4ec974c2e3cc8946dc2dc18dce305608c3da2fba30219e7c1a43b3647fb` |
| Runner output | `e4328aa18e2250b0f0b061b3f720a1cc0ab1af4943c34bf635dc8852ff4e3711` |
| Checked model log | `f8165659d248dce3d74a71d766be497ae1b5b3049fbe2ac997717e84ef969ecb` |

### Repeated queue preparation did not publish

A third trace used the same `29a174f2f` CLI. After the last file `fsync`,
file reclaim drain took 177.886 s. Its exact pre-drain queue preparation
took **169.865 s** in 7,731 calls. None entered queue publication. The
pre-drain Pool barrier took 5.352 s in 7,731 calls, and all other work
inside the drain took 2.669 s. These are elapsed times on the volume
worker; other callers can still change the queue. The trace does not
separate encoding from selected-authority reads within preparation.

The measurement used probes immediately before and after the three calls
in the installed ELF, including the Pool barrier called through a
relocation. The trace kept all 203,790 events. All volume and file syncs
finished, and cold reopen, content checks, rollback and export passed.
The first verified file read took 19.112 s. This was not an OpenZFS
comparison. Keep the existing fresh predecessor checks, queue admission,
and durability ordering while removing redundant preparation.

| Evidence | SHA-256 |
| --- | --- |
| Compressed call-site trace | `2f8700c51f432d7e8ef67172425667f23abd850a4942a08e993036ca6f0d26b3` |
| Runner output | `55697713ac9b12baa49cf7a3dd6763e00af8d723152cddcd703da39d7d138ded` |
| Cold reopen and rollback console | `cc789a356e44b05011d22f7fe658cab8157ecbdffea05e5e118c1cdf4d0f71ab` |

### Nominate file reclaim before the mounted volume drain

The signed offline install of `tidefs/tidefs@70dfd862` passed all three
matched mixed recovery runs on Linux `7.0.0-44-generic`. Each arm synced
1,536 file writes and 12,289 volume writes on a two-member 256 MiB mirror,
exported cleanly, and recovered the live data, snapshots and clone before
verifying rollback. The same change landed on `master` as
implementation `tidefs/tidefs@6c5e9bcc` and regression `tidefs/tidefs@6c4eb1c3`.

| Median | TideFS | OpenZFS |
| --- | ---: | ---: |
| Sustained writes/s through export | 55.911 | 419.567 |
| File writes/s | 9.002 | 350.078 |
| Volume writes/s | 49.845 | 374.169 |
| Volume write-and-sync p95 (ms) | 120.681 | 3.047 |
| Import to the first verified read (s) | 22.041 | 6.345 |

After the last file `fsync`, TideFS spent 14.980–16.098 s in volume
`pwrite` and 58.428–59.674 s in volume `fsync`. The earlier
`tidefs/tidefs@29a174f2` runs on the same setup spent 182.353–219.321 s
in `pwrite` and 61.649–73.263 s in `fsync`. This is a comparison between
revisions, not a patch-only measurement. File sync and the remaining
volume `fsync` still dominate. The candidate missed the performance target
and the 5% repeatability bound. The exact published build repeated the
recovery result below; the no-patch parent is a separate control.

The [design](../../docs/design/pool-writeback-and-reuse.md#nominate-before-preparing-the-optional-file-drain)
limits this change to an optional volume-triggered turn with no eligible
file reclaim in the bounded batch. `VolumeNoHandoffDrain.v` checks the
cursor and authority rules assuming an exclusive mounted owner and the
same generation's protection set. The raw-mirror regression independently
exercises an all-protected batch, successful handoff on the next batch,
and refusal of that handoff when its selected queue page is missing.
Neither the model nor the regression establishes a throughput gain.

**Offline and native recovery on `master`.** The signed install of the
exact published `tidefs/tidefs@6c4eb1c3` passed the disconnected receiver
checks. It refused six invalid bundles before importing them, and two
correctly signed bundles with mismatched closure or modules before
publishing a profile. Its Linux `7.3.8` native guests recovered the
acknowledged FUSE rename and ublk flush after a cut and a torn selection,
refused corrupted file and volume data, and passed the native FUSE hard
link and block map-height recovery checks. These are local gates, not
performance or clustered acceptance.

**Untraced matched runs on `master`.** All three pairs using that exact
installed revision recovered the live file and volume, the saved file,
the clone and the volume rollback. The matched runs on Linux
`7.0.0-44-generic` still missed the performance and repeatability gates.

| Median | TideFS | OpenZFS |
| --- | ---: | ---: |
| Sustained writes/s through export | 48.399 | 409.744 |
| File writes/s | 7.417 | 348.500 |
| Volume writes/s | 43.161 | 365.558 |
| Volume write-and-sync p95 (ms) | 141.372 | 3.087 |
| Import to the first verified read (s) | 20.916 | 6.368 |

After the final file reply, volume `pwrite` took 16.558–18.750 s and
volume `fsync` took 60.919–69.834 s. The remaining sync cost is not part
of the reclaimed `pwrite` time.

**Exact no-patch control.** The signed `0007e3b05bd926cc9da1761c875fa8b21366e40c`
install was the patched candidate's direct parent. On the same geometry,
workload and untraced carrier/order, all three control runs completed and
reopened exactly. Median throughput rose from 31.378 writes/s on that
parent to 55.911 on the candidate. Their respective OpenZFS medians were
404.587 and 419.567. After the last file sync, volume `pwrite` fell from
190.063–207.555 s to 14.980–16.098 s. Volume `fsync` still cost
58.428–59.674 s, compared with 62.545–66.889 s on the control. Cold
access did not improve: the median to the first verified read was
12.444 s on the parent and 22.041 s on the candidate. The runs were not
interleaved across TideFS revisions; the result isolates the source
change but does not qualify performance, repeatability or cold readiness.

| No-patch control evidence | SHA-256 |
| --- | --- |
| Signed transfer manifest | `0c16f6cd44d1c2b1775be63dcbd0b6f197c1b30e969ba7ede40b89e40a5a4c78` |
| Receiver runtime manifest | `c9b5ec6ca4fa51f139c31bd7abfe3b16e5a533d674d104b53e8e3db68017a969` |
| Three untraced pairs | `bb54d28b3024c4eaf5612fe4237af091c7bfa2155733059cf98f79c049865244` |
| Write and cold recovery console manifest | `72b5e3862162b8f0376b38b2e002729ec7ea7089dfa9e3eae98e665ebbee1e63` |

#### Time inside mounted volume sync

One diagnostic run on the signed `6c4eb1c3` install paired all 12,289
volume `fsync` calls with their mounted callbacks. The run exported and
reopened with the exact live file, live volume, saved file, clone, and
rollback. After the last file sync, 11,044 volume syncs took 63.452 s.
These exclusive totals sum to that interval:

| Phase | Wall seconds |
| --- | ---: |
| Pool checkpoint preparation | 31.585 |
| Receipt selection inside checkpoint selection | 16.036 |
| Other work in the Pool shared checkpoint | 8.737 |
| Outside the mounted callback | 2.848 |
| Volume Runtime outside the shared checkpoint | 1.670 |
| Mounted callback outside the Volume Runtime flush | 1.220 |
| Canonical roster verification in selection | 0.682 |
| Other work in checkpoint selection | 0.673 |
| Separate full-member sync inside selection | 0 |

The prepare and receipt-selection frames include their own member work.
No separate full-member sync frame inside selection does not mean there
was no barrier. The trace measures elapsed time, not CPU use or a causal
speedup. It does not qualify performance or authorize skipping readbacks
or barriers. The Rocq model checks accounting for ordered, nested spans;
the runner checks the actual binary's call frames, timestamp windows,
and absence of lost records. An earlier capture used a Runtime frame
that was inlined on this path and was rejected by the parser.

| Sync trace evidence | SHA-256 |
| --- | --- |
| ROCQ check log | `44db039f8ca3ecbcb46d9984ac1f4963a55c880a761ecc3ddef4b2aed6c65d57` |
| Parser refusal checks | `c294fa96fe535bf76edeb3bb5904e4c21005af83817c6a5ff32015a27b162d40` |
| Diagnostic result | `7458f78ca4903561fada1a2a764c93a3cc82930e003d3962ba8b22581688ffa6` |
| Compressed trace | `3041a060af061ba0abe513624f4a4eafc24c2a98e8ac5c8cf278f970498e493d` |
| Write console | `20e553b351bf88d8eb089c016ad478437223a7ac92038227d90823ee78df6a01` |
| Cold recovery console | `5f319fabd65fd41f61160ee4cfe78b5f6e7f8cc126dd54ac7ce335d4bd71a46f` |


#### Time inside the joined mirror preparation

On the same signed `6c4eb1c3` install, use `--mounted-write-trace
--mounted-prepare-phases` for the member frames. A second diagnostic paired
all 12,289 volume syncs and verified an exact export and cold recovery.
After the last file sync, 11,035 volume syncs took 70.007 s. All 10,962
checkpoint preparations in that tail joined two off-owner member seals.

| Phase inside checkpoint preparation | Wall seconds |
| --- | ---: |
| Before and after the joined pair | 2.020 |
| Inside the pair, outside both seal frames | 2.153 |
| In either member seal, counting overlap once | 30.775 |
| **Total** | **34.948** |

Within those seals, either member's barrier routine was active for 29.537 s
and either member's prefix readback for 1.567 s. These two intervals can
overlap across members; do not add them. The barrier routine also builds
its witness. The trace does not separate device flush time from that work,
predict the result of an optimization, or qualify timed performance.
[`MirrorPrepareTrace.v`](../../proofs/local-root/MirrorPrepareTrace.v)
checks the interval union and partition. The actual run checks both nested
member frames and the ordered barrier and readback frames before reporting.

| Joined preparation evidence | SHA-256 |
| --- | --- |
| Rocq check log | `93a35e276d2b7bf45df1571eca8595c741b333ec0eb94e8e03377e95e6cdb569` |
| Parsed result | `62bce239cacc7823ae919b68c4c4005b693df7d19f9cefd11f62f7ec09093611` |
| Compressed trace | `e79f4f91e08f71684218382ec68e150e14e62feccb67d6e550fb08bcc11cc74f` |
| Write console | `3ad5420b9345f88c90105d41ac8e61c9a367486a00568aadc4b4294bdd381f34` |
| Cold recovery console | `9216e14f71833f04d9b8a36f94498c286decfd2b099962ccedc51f39e8756390` |

#### Time in member sync system calls

Add `--mounted-prepare-sync` to the joined preparation diagnostic. On the
same signed `tidefs/tidefs@6c4eb1c3` CLI, all 12,289 Linux volume syncs
paired with callbacks, and exact data survived export and cold recovery.
After the last file sync, 11,077 volume syncs took 62.152 s; 11,013 joined
preparations issued one successful `fdatasync` per member and no member
`fsync`. Intervals below count overlap between workers once.

| Tail volume sync phase | Wall seconds |
| --- | ---: |
| Member barrier routines | 26.601 |
| In those routines, inside member `fdatasync` calls | 23.851 |
| In those routines, outside the calls | 2.750 |

The call interval includes kernel work and scheduling; it is not device
flush time. Most of the barrier routine time, but less than half of total
volume sync time, was inside the calls. This measurement changes no
barrier, witness, or write policy and does not qualify performance.
[`MirrorSyncWall.v`](../../proofs/local-root/MirrorSyncWall.v) checks the
partition given ordered, contained intervals. The parser verifies the
successful entry/exit pairs on the actual member threads before reporting.

| Member syscall evidence | SHA-256 |
| --- | --- |
| Rocq check log | `9838d0c507cf50c4a10ababebad74ebc62434b73781b7ca3e81328478b95062b` |
| Parsed trace run | `3ed3c4a8a9635f12a485c6ead29ea4066561d7cf8ec7780ee403d621b84628b5` |
| Compressed trace | `b21d52b94990144e93fb24d44bc204a450525e6bd27038c75c48ec9fdabe466f` |
| Write console | `0a334c520d1d60473e9807373842663432a18673333bf99be9a9d08290f08e3e` |
| Cold recovery console | `52863f4f570d33854e02b4b1aa9acc9d1254442b2ae24cb77f3ded35b80bd66c` |

| Published install evidence | SHA-256 |
| --- | --- |
| Signed transfer manifest | `2718838ea91c06f03d91907ab57995bfa38286769ffd9248757c5b91d4574a6a` |
| Installed CLI | `76c1d845871b5b54afae99e9655b6c67275ef191ea8b650f35bee6d36079cf44` |
| Receiver runtime manifest | `c9dd20395da82e54dbc42be2b4486c462964bc9086d4f86ba4eae2ce8c08dd3b` |
| Receiver and local gate log | `4bb12e40e304a5fa965b749761197329ebc6a8b2ed5277c385f63af85bf4e8e5` |
| Three untraced pairs | `03a668f133630bdc30f83490fe1c55a11a69a9b4abef100489bf8c55650f327a` |
| Write and cold recovery console manifest | `f8e2bd3e34d3407faa5015a1c8d6cd224594c2c9881ade2c914f89ff9702b155` |

| Evidence | SHA-256 |
| --- | --- |
| Signed offline transfer manifest | `12d5cbde136f9d539c832d2132d2c1477588e1b5f379cb1dd277625ff87a1a3c` |
| Installed CLI | `7d49cdce9ca2680ba99045b41069a47b0bbc46b59d36a949b5e865a7ec5ab776` |
| Rocq check log | `3606e5d2f4829233f0c637a0d16f52ca52b981d7e87f5364d6ea3d91794c071d` |
| Raw-mirror regression and existing mounted idle tests | `10a380e395aef71a26f5922fd7617e331f24189922c8c1254671f88382f8e2aa` |
| Matched measurements | `ba40084751b5364067d279817f7ba1ebe3a63fded2700cc5be515ebc92834a76` |
| Write and cold recovery console manifest | `d560fcf6026d3b9d4abddfa1bfec6037030b56a34256c36c412cffa23f2cbd1b` |


#### Member sync during receipt selection

A replay of the same captured `tidefs/tidefs@6c4eb1c3` run found two
successful member `fdatasync` calls, one on the Pool worker and one on
its peer, in each of the 11,013 shared receipt-selection frames after
the last file sync. The replay matched the descriptor numbers to calls
inside the two member preparation barriers. It counted overlap once
and reproduced the receipt-frame wall time with the original parser.

| Receipt selection after the last file sync | Wall seconds |
| --- | ---: |
| Entire receipt-selection frame | 15.793 |
| Inside the member `fdatasync` calls | 12.943 |
| Outside those calls | 2.850 |

Member `fdatasync` in preparation and receipt selection together occupied
36.794 of the 62.152 s tail. Those phases do not overlap. This is system
call wall time, not measured device flush time or an estimate of all
avoidable time. The existing model checks the interval accounting, not
which bytes a device persists. Leave ordered receipt choices and their
readback checks intact. Removing readback alone cannot account for this
gap; test the [serial overwrite path](../../docs/design/transaction-writeback.md#make-one-mirrored-overwrite-durable-without-a-root-per-sync)
that avoids a full root checkpoint on each sync.

| Selection replay evidence | SHA-256 |
| --- | --- |
| Replay against the captured trace above | `ba018cbce53e1acb1d32cb8fc39888e0a2269fe602c6ddd949e28a301979b6d7` |
| Rechecked interval model log | `ec4f38fad2fa4d2932ea8434bc43f360c6202b666ed466e87762058087fcf5c2` |

## Adjacent normal selector write trial

Do not ship the contiguous prepared-selector write. It replaced two
80-byte positioned writes with one 8 KiB write across the reserved pages.
It left the disjoint witness, both ordered sync stages and all readback
checks in place. It did not assume the write was atomic.

Each arm ran 12,288 direct page overwrites and synced every overwrite.
Three rounds rotated stock, trial and zvol on the same KVM host and Linux
`7.0.0-44-generic`. All nine guests were killed with the writer still open;
a separate boot checked all 16,384 volume pages for each run. These cuts
check acknowledged bytes on the intact mirror, not prepare-only recovery,
snapshot rebuild, physical power loss or timed xfstests.

| Arm | Writes/s, rounds 1 / 2 / 3 | Median writes/s | p95 ms, rounds 1 / 2 / 3 | Median p95 ms |
| --- | ---: | ---: | ---: | ---: |
| TideFS stock | 178.67 / 185.96 / 186.46 | 185.96 | 6.319 / 5.932 / 5.912 | 5.932 |
| Contiguous selectors | 181.66 / 169.75 / 187.08 | 181.66 | 6.277 / 6.975 / 5.846 | 6.277 |
| OpenZFS zvol | 376.42 / 390.38 / 380.09 | 380.09 | 3.023 / 2.904 / 2.973 | 2.973 |

The trial missed the 5% stability bound, so the small stock-to-trial
change is inconclusive. The fastest trial completed less than half as
many writes per second as the slowest zvol. This does not justify another
selector-only change that leaves the two ordered waits in place.

| Artifact | Revision or SHA-256 |
| --- | --- |
| Stock revision | `57280bf7c16e67c70115619a7ab9407505661d25` |
| Local trial revision (not published) | `01418818f18e9daebe68e4ac1c7c24c32303157e` |
| Stock CLI | `f5120b0a54e91cb924a89c4abcd388e712a965a5c6eda96043f665bfa36d82da` |
| Trial CLI | `c6c49fca14f36f1e07240c3c5e73ad01e19399e031667bcd75215b0c8d27d88b` |
| Comparison log | `754db2c6f902a8ca85d7a3e891c2196e7405cf2c344e25e493342881fa5342fd` |

## Exact mixed recovery after the compact mirror change

The signed default `tidefs/tidefs@9ea3b7418` recovered the expected state
in all three mixed FUSE/ublk runs, but it did not meet the OpenZFS-class
performance target. Each arm checked the live volume (including the
extra allocation and guards), clone and saved file after a clean export
and cold reopen, then checked rollback. The fixture did not cut power.

The comparison reused the untraced `tidefs/tidefs@6c4eb1c3` runner and
its unchanged two-writer schedule on stock Linux `7.0.0-44-generic` in
KVM. The OpenZFS control used the same `2.4.1` kernel module and `2.2.2`
userspace as the earlier runs. Both arms used fresh equivalent mirrors;
each writer ran at queue depth one and synced every 4 KiB write (12,289
volume operations and 1,536 file operations). The run order was OpenZFS
then TideFS, TideFS then OpenZFS, and OpenZFS then TideFS.

| Arm and trial | File writes/s | File p95 (ms) | Block writes/s | Block p95 (ms) | Writes/s through export | Final drain (s) | Import through exact file read (s) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| TideFS 1 | 8.661 | 149.751 | 48.364 | 124.450 | 54.240 | 0.791 | 24.554 |
| TideFS 2 | 7.326 | 203.281 | 42.595 | 142.441 | 47.802 | 0.703 | 10.549 |
| TideFS 3 | 7.495 | 190.231 | 41.665 | 143.566 | 46.756 | 0.743 | 19.302 |
| **TideFS median** | **7.495** | **190.231** | **42.595** | **142.441** | **47.802** | **0.743** | **19.302** |
| OpenZFS 1 | 322.405 | 3.560 | 327.695 | 3.667 | 367.614 | 0.106 | 6.329 |
| OpenZFS 2 | 351.085 | 3.186 | 330.709 | 3.601 | 370.868 | 0.118 | 6.485 |
| OpenZFS 3 | 287.643 | 4.206 | 241.879 | 7.731 | 271.462 | 0.122 | 6.375 |
| **OpenZFS median** | **322.405** | **3.560** | **327.695** | **3.667** | **367.614** | **0.118** | **6.375** |

Through export TideFS reached 13.0% of the control median. The spread
in that metric exceeded the 5% bound on both sides (13.5% and 26.2%
maximum deviations from their medians). Keep the slow OpenZFS trial; even
it was five times faster than the fastest TideFS trial. This bracket
cannot rank small changes against earlier builds. The separate receipt
scan improvement does not close the sustained foreground gap.

| Evidence | SHA-256 |
| --- | --- |
| Signed transfer manifest | `c93b27215ae9059ae1226597f394ab49eca2ca22a8edd7600cc6bf9907c72ed9` |
| Receiver runtime manifest | `350e137471c3aa6d013077e0c46a1a59298b2fa6894a7c1ad5c7bb26d1291583` |
| Comparator manifest | `385c3dd766217659f569f192826a4a0d978b269654521990afe28752b3596b92` |
| Comparator runtime dependency manifest | `22213cb9907efd2a00286e82a7634df4b7785a7a559aa1978a6280ba947e9d0f` |
| Six matched runs | `579306b410afc42ba6ba5188c8e2da8373935661486e05d6bd904d57b6370c14` |
| Write and cold recovery console manifest | `12951fabe3684c59c1f2aeb37db34b38f0ea0ad562b2980b95eb0930f1dff3ca` |

## Serial FLUSH after detached mirror map reads

**Cold recovery passed. The sustained performance gate did not.** Exact
`tidefs/tidefs@370f7a6e8` includes the serial map read change. The pinned
source built with `cargo build --locked --release -p tidefsctl --features
block-volume` (Rust 1.88.0), not the signed offline install. Use the default
sustained command above without tracing. Both arms used KVM with Linux
`7.0.0-44-generic` and QEMU 8.2.2. The OpenZFS arm used kernel module
`2.4.1-1ubuntu5.1` and userspace `2.2.2-0ubuntu9.5`.

Each trial synced 12,288 direct 4 KiB writes, one at a time. After each
whole-VM cut, a new guest checked all 16,384 volume pages, including
holes and guards. Both TideFS members agreed on selector generation 17
in all three TideFS trials.

| Carrier | Trial 1 writes/s / p95 ms | Trial 2 | Trial 3 | Median | Max. deviation: rate / p95 |
| --- | ---: | ---: | ---: | ---: | ---: |
| TideFS ublk | 158.807 / 7.575 | 159.395 / 7.336 | 162.518 / 7.379 | 159.395 / 7.379 | 1.96% / 2.66% |
| OpenZFS zvol | 322.563 / 3.659 | 352.211 / 3.249 | 353.082 / 3.226 | 352.211 / 3.249 | 8.42% / 12.62% |

TideFS reached 45.3% of the OpenZFS median throughput at 2.27× p95
latency. OpenZFS exceeded the 5% noise limit, and even its slowest
trial was nearly twice as fast as the fastest TideFS trial. This is
not a paired comparison against the parent build. It does not
establish an isolated regression, qualify timed xfstests, or test
physical power loss or single-survivor recovery. The separate
[held-map progress test](../standalone-volume-read-progress/README.md)
checks sibling overlap and fallback, not serial throughput.

| Evidence | SHA-256 |
| --- | --- |
| Exact release CLI | `8e531510d975b2789f4bc288527621479f8d6b0bee95402eaaf30009ed78df83` |
| Guest kernel | `b9bf9d1463a63a53512e473f3589e66097eb6d40981d6059af231b6ef251a3b9` |
| Six runs and input digests | `302b0abba57eb9ccdca57b44d87bf9f807307f0d2d097897c204403f6c32bec2` |
| All 18 guest consoles and host CPU sample | `d64cc902813cba6ed9ac7782a4454a615cb503dc0407f89d047707348a89c107` |
| Unchanged `DirtyVolumeMap.v` Rocq recheck | `b3bf9f64be4f8d254383781fbee7f46c40c49c68b6217b28ba1d92d4bb7a9b41` |

## File-backed virtio-pmem diagnostic

**Do not use file-backed virtio-pmem to close the serial gate.** Both
arms used the same two ext4-backed files under QEMU 8.2.2, with each
256 MiB GPT partition exposed by `virtio-pmem-pci`. The guest reported
write-back on both devices. The Linux `7.0.0-44-generic` kernel, direct
4 KiB consumer, syncs and whole-guest cuts were unchanged. TideFS ran
`16d21d100`; OpenZFS used module `2.4.1-1ubuntu5.1` and tools
`2.2.2-0ubuntu9.5`. This tested regular host storage, not real persistent
memory or host power loss.

Both 64-write smoke arms reopened exactly. In the first sustained pair,
both fresh guests verified all 16,384 pages after the cut. TideFS reached
82.216 writes/s at 15.219 ms p95; OpenZFS reached 92.870 writes/s at
14.974 ms p95. This was slower than the earlier `virtio-blk` result on
both arms, but was not a controlled comparison between transports.

The second TideFS arm completed all 12,288 synced writes, and both
members agreed on generation 17. Its cold boot hit the original attach
readiness deadline before the byte check. On separate copies of the
same members, a traced virtio-pmem boot passed the original readiness
check, verified all pages and exported; a virtio-blk boot failed before
verification and logged a member read I/O error during shutdown. The
cause of the variable startup time was not established. The runner
stopped at the failed trial, so there is no sustained median. This
experiment changed neither the default carrier nor the publisher.

| Evidence | SHA-256 |
| --- | --- |
| Release CLI | `05064d3d5c2b28a1ae4df325110d42758f2e053281bdb08925cbaac26b9032f1` |
| Two smoke arms | `fafc947bb5a0ce292f472496768881b60499f164c5a349ff023ec7f4185de847` |
| Sustained run and input digests | `f053a9872a82b02b6c1d7c0a481c271fd4b9862f447e4798ded962363cbed4fd` |
| Copied members and traced cold verification | `cfb5d177774728e52952620aead9636ceb5fa3772542dda3018136674d305de6` |
| Cold virtio-blk control | `8d07fdb6a2fea6b43bcf5464c4e477bea615fa8a7b2e80da9961e57c63f34818` |

## Cold attach on the same mirror members

A complete, plain raw mirror now validates the receipt ceiling and its
inventory on the retained writable Store handles. Raw Store replay does
not write. The volume-access probe still runs first, and split repair
still checks deletion records against the lower ceiling before writing
and verifying the missing marker. Path-based opens and other layouts
retain their prior preflight.

On Linux `7.0.0-44-generic`, four fresh KVM guests reopened independent
byte-identical copies of the post-cut members from the pmem diagnostic,
now using ext4-backed virtio-blk for every arm. The two controls
(`tidefs/tidefs@16d21d100`) took 15.69 and 14.11 seconds from owner start
to the existing readiness marker. The two integrated candidate boots
(`tidefs/tidefs@b2033ab7c`) took 10.31 and 12.24 seconds. Each control
made 417,268 positioned reads before serving; each candidate made
278,210. All four verified every page and exported. An earlier candidate
repeat showed the same read reduction but variable elapsed time,
including a control that missed readiness. The cut in read work is
repeatable; these timings are not a startup bound.

The same integrated CLI passed `--ordinary-ublk-siblings
mirror-ceiling-readonly`: cut after the second marker append was held,
verified that read-only attachment did not change either image, cut
again at repair sync, then recovered the prior and successor bytes in
separate boots. The [`ReceiptCeiling.v`](../../proofs/local-root/ReceiptCeiling.v)
refinement assumes exclusive custody and non-mutating raw replay. The
unit regression also checks refusal without media changes. No change
to the durable-write timing gate follows from these startup results.

## Matched mixed repeat on ce405c21b

**Cold recovery passed in all six runs. Sustained performance failed.**
The signed default `tidefs/tidefs@ce405c21b34a22226baa6fd716a280d2e733fe56`
ran the same `6c4eb1c3` fixture, stock `7.0.0-44-generic` KVM guest and
OpenZFS runtime as the previous mixed comparison. The run order was
OpenZFS/TideFS, TideFS/OpenZFS, then OpenZFS/TideFS. Both writers synced
every 4 KiB write at queue depth one (12,289 volume and 1,536 file
operations). Fresh guests verified the live volume, clone and saved
file after export and checked rollback. These were clean reopens, not
power cuts or runs on the tight 64 MiB members.

| Arm and trial | File writes/s | File p95 (ms) | Block writes/s | Block p95 (ms) | Writes/s through export | Import through exact file read (s) | Block tail after last file sync (s) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| TideFS 1 | 7.272 | 182.068 | 39.610 | 153.179 | 44.434 | 25.012 | 99.029 |
| TideFS 2 | 6.762 | 210.575 | 38.517 | 168.399 | 43.232 | 27.539 | 91.898 |
| TideFS 3 | 5.869 | 310.534 | 32.616 | 164.001 | 36.608 | 17.386 | 115.070 |
| **TideFS median** | **6.762** | **210.575** | **38.517** | **164.001** | **43.232** | **25.012** | **99.029** |
| OpenZFS 1 | 283.598 | 4.398 | 255.221 | 5.460 | 286.386 | 6.433 | 42.734 |
| OpenZFS 2 | 298.323 | 3.933 | 302.292 | 3.831 | 338.891 | 6.418 | 35.504 |
| OpenZFS 3 | 322.531 | 3.526 | 305.523 | 3.846 | 342.740 | 6.446 | 35.461 |
| **OpenZFS median** | **298.323** | **3.933** | **302.292** | **3.846** | **338.891** | **6.433** | **35.504** |

Through export TideFS reached 12.8% of the OpenZFS median. The maximum
throughput deviation from the median was 15.3% for TideFS and 15.5% for
OpenZFS; both exceed the 5% bound. Even the slowest OpenZFS run was
more than six times faster than the fastest TideFS run. The repeat
confirms a large gap but does not isolate a regression from the
previous TideFS build. The separate [tight mirror refusal and cut
recovery](../power-cut/README.md#cold-reopen-after-a-refused-file-or-volume-overwrite)
uses the same signed revision and does not qualify performance.

| Evidence | SHA-256 |
| --- | --- |
| Signed transfer manifest | `8708f0ca761f3f1835f5a14db46f716a5ae97d3f4c1558d259f513664df7242c` |
| Receiver runtime manifest | `3d54e7bc28cc2c45de2062b7ce755099a6972e7b71538c75f72dafa6024eb7e3` |
| Comparator runtime dependency manifest | `22213cb9907efd2a00286e82a7634df4b7785a7a559aa1978a6280ba947e9d0f` |
| Six matched runs | `49c07416c33e0305c188d929f17cdf9d584e412be0fb23abbdb54cf4edd61e28` |
| Write and cold recovery console manifest | `e1bdd991bc49efa62e18fc0dd2726e463e4d013407c73c206a65e667c40c9413` |

## Mixed cold readiness on signed 887aa49cd

On the [signed `887aa49cd` install](../offline-transfer/README.md#local-recovery-and-administration-on-signed-887aa49cd),
the first attempted mixed comparison stopped at TideFS cold readiness.
The OpenZFS arm verified both mounts and rollback. TideFS acknowledged
12,289 volume and 1,536 file writes and exported, but its cold guest
reached the original 500-poll limit before the first FUSE mount. The
console reported member read errors during shutdown after the timeout.
This sequence does not establish that a device error caused the timeout.
Direct reads of both backing files succeeded afterward. A copied retry
saw `ACTIVE`, not `EXPORTED`, so it could not repeat the clean-import test.

A fresh TideFS run completed the same writes and exported. Before starting
its cold guest, the runner saved byte-identical copies of both members.
On the unchanged 1 GiB guest, the first verified read took 22.958 s. The
file, volume, clone, saved file and rollback all matched. Throughput was
46.890 acknowledged writes/s through export, with p95 of 135.649 ms for
volume and 180.755 ms for file writes. The 11,570 volume replies after the
last file sync took 84.894 s, of which 66.840 s was spent in sync calls.

Four more boots each started from fresh copies of the saved `EXPORTED`
images, with the original 500-poll limit for both mounts:

| Boot order | Guest RAM | Import to first verified read | Rollback |
| ---: | ---: | ---: | --- |
| 1 | 1 GiB | 14.986 s | Pass |
| 2 | 2 GiB | 9.139 s | Pass |
| 3 | 2 GiB | 10.080 s | Pass |
| 4 | 1 GiB | 16.434 s | Pass |

Both arms used stock Linux `7.0.0-44-generic`, KVM, two vCPUs, and
`cache=none` for the member files. The same-image runs show faster cold
access with 2 GiB on this export, not that memory caused the first
failure. The successful repeats do not erase the timeout, establish
stable cold readiness or complete the three-pair performance gate.

| Artifact | SHA-256 |
| --- | --- |
| First comparison log | `c0284f061e478e99ecb5b9b10f385427ddf6713124978741ecbf9f5b78af967d` |
| First failed import console | `8ffb89e4f5fc95e3bb3e8e4b6c0fec63251e130874ad9038588a019a4be622ed` |
| Fresh full-workload export and recovery log | `217ccc28dc05b4a0297d9e19b88e963ec0e3b982689bff14b630208e100333e1` |
| Preserved exported member A | `36263f7fca64aeb8d4381d905950e6f8f92df23dd274ca127d1f947c22c3cbf9` |
| Preserved exported member B | `6be4914f6f0ca8d035937553481e96e0fdf3aad2e3487a88de8390e63740b654` |
| Four same-image cold boots | `8b754f4f6ce7eb5f93894d28c0d7b6ebdc3e35ec69434a852a6e84f762e34c66` |

## Cold mount timed out again on signed 91ba456da

The [signed `tidefs/tidefs@91ba456da` receiver](../offline-transfer/README.md#signed-receiver-after-restoring-the-frame-peer-sources)
ran the same mixed comparison on stock Linux `7.0.0-44-generic`, with
1 GiB and two vCPUs in each guest. On December 13, 2026 UTC, the first
OpenZFS arm verified both mounts and snapshot rollback at 359.339
acknowledged writes/s through export. TideFS acknowledged the same 12,289
volume and 1,536 file writes and exported at 45.826 writes/s. Its p95 was
114.256 ms for volume and 178.284 ms for file writes, versus 3.634 ms and
3.281 ms on OpenZFS. The 11,604 volume replies after the last file sync
spanned 103.138 seconds; 80.242 seconds were spent in sync calls.

The TideFS cold guest found both `EXPORTED` members and acquired the
import claim. It reached the original 500-poll limit waiting for FUSE
while the owner was opening the block-backed Pool. No guest member I/O
error was printed, including at shutdown. The same readiness failure can
therefore occur without the shutdown errors printed on the earlier
[`887aa49cd` run](#mixed-cold-readiness-on-signed-887aa49cd). This does not
identify the remaining work inside import. The run did not verify cold
TideFS bytes or rollback; its write figures describe the first attempt,
not a completed paired performance result. Neither gate passes.

| Artifact | SHA-256 |
| --- | --- |
| Matched run, stopped on first TideFS cold boot | `22007ea68d843a300e05b9119fd0735e8bdade90bb703f6ecd61adb811ac4216` |
| TideFS writer and export console | `3c1940b86023020b746621a80ecb6264b2504e67ff33663819e6f9c6f0e01183` |
| TideFS cold guest console | `9e486876510a7a244c805e3d62b9e2ad89722d9dcd755cc0e26dc5039dd882c7` |

## Bounded receipt reads on the same cold mirror

The signed candidate `tidefs/tidefs@2be2eb732` recovered all six cold
boots. The signed `tidefs/tidefs@91ba456da` control recovered five. One
1 GiB control reached the original 500-poll limit before FUSE mounted.
Each boot started with hash-verified copies of the same two `EXPORTED`
images, with two vCPUs and stock Linux `7.0.0-44-generic`. Only the CLI
and guest RAM varied. The test read the exact mounted file and block
volume, clone and saved file, then verified rollback.

| Guest RAM | Control exact boots | Control median to first verified read | Candidate exact boots | Candidate median to first verified read |
| --- | ---: | ---: | ---: | ---: |
| 1 GiB | 2/3 | 19.743 s | 3/3 | 18.863 s |
| 2 GiB | 3/3 | 9.638 s | 3/3 | 8.548 s |

Medians exclude the failed control boot. At 1 GiB, the exact control
reads took 11.715 and 27.770 s, so the median there is not a reliable
speedup estimate. At 2 GiB all three candidate first reads preceded the
fastest control first read. This is a repeatable result on one exported
pair, not a sustained-write result or a general cold-readiness pass.

Rocq checked exact result order and first-refusal selection under stable
indexed locations and equal frame outcomes. The real raw Store tests
compared the wave, inline, and general readers on both sides of a wave
boundary, including a busy worker lane and conflicting frame and semantic
errors. The model does not prove the Rust I/O or VM recovery.

The reader and its regression landed together at `tidefs/tidefs@2001ca6ca`.
The [exact published revision passed signed installation and local recovery](../offline-transfer/README.md#signed-receiver-with-bounded-compact-mirror-reads).
The combined Store checks ran on matching source at `9f7ae6c97`. The
six-boot mounted cut passed on both signed builds with packaged Linux
7.3.8: it verified prior data, left both members unchanged during
read-only recovery, and recovered the next acknowledged write. That cut
uses a small inventory; the raw Store tests, not the cut, cross a receipt
wave boundary. The [fresh matched run](#fresh-mixed-recovery-on-signed-2001ca6ca)
used new media and the original readiness deadline.

| Artifact | SHA-256 |
| --- | --- |
| Matched cold boot log | `a2b95b2df35d82f9b4a2ca2a4ea6c80d3b314c94562e998d63766da608e36dbf` |
| Candidate signed transfer and local gates | `2f1df7d4848ae8b5c64804f9b6fce94f8e1d7210478f68b267f456cfc09ab6ed` |
| Model checks | `25ef4e90c7b73add8ecd1951a7b8b2b8010d2b06e8e1037f4a3a6d142dd75380` |
| Combined Store checks | `c475c97f7c88ee0e46e0364adc1af6bc9b87bee5fdea6d07f396052a3642e82c` |
| Signed mounted cut run | `5a6c8303309bbe15337703bc6226253f9060377803c0ae531cf138864e4b5bee` |
| Restored named-retirement fixture checks | `4a6db7abc278b307a957502030f8c23791b220a9f5e59f0ffa1a7c31943abf0a` |

## Fresh mixed recovery on signed 2001ca6ca

All three TideFS trials verified exact contents and rollback after clean
export and cold reopen on fresh mirrors. All three OpenZFS trials passed
the same checks. This signed `tidefs/tidefs@2001ca6ca` repeat kept the
original readiness deadline and the untraced `tidefs/tidefs@6c4eb1c3`
runner on stock Linux `7.0.0-44-generic`: 1 GiB and two vCPUs per guest,
12,289 volume and 1,536 file writes per trial, with a sync after each
write. It did not reuse the exported images from the narrow cold test.

| Arm and trial | File writes/s | File p95 (ms) | Block writes/s | Block p95 (ms) | Writes/s through export | Final drain (s) | Import through exact file read (s) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| TideFS 1 | 8.339 | 178.402 | 42.738 | 111.410 | 47.940 | 0.840 | 12.293 |
| TideFS 2 | 8.256 | 163.395 | 45.930 | 121.576 | 51.505 | 0.864 | 11.668 |
| TideFS 3 | 8.618 | 150.861 | 46.827 | 114.643 | 52.504 | 0.875 | 11.315 |
| **TideFS median** | **8.339** | **163.395** | **45.930** | **114.643** | **51.505** | **0.864** | **11.668** |
| OpenZFS 1 | 350.635 | 3.276 | 372.085 | 3.073 | 417.378 | 0.096 | 6.323 |
| OpenZFS 2 | 330.089 | 3.488 | 360.199 | 3.175 | 403.779 | 0.122 | 6.396 |
| OpenZFS 3 | 345.783 | 3.338 | 357.619 | 3.193 | 400.990 | 0.114 | 6.348 |
| **OpenZFS median** | **345.783** | **3.338** | **360.199** | **3.175** | **403.779** | **0.114** | **6.348** |

TideFS reached 12.8% of OpenZFS's median throughput through export.
Throughput spread around the median was 6.9% for TideFS and 3.4% for
OpenZFS, so the 5% stability check also failed. In TideFS, the remaining
volume work after the last file sync took 81.508–103.359 s. The volume
sync calls occupied 64.108–80.635 s of that interval. All six recovery
checks passed; this result does not qualify performance or power cuts.

| Artifact | SHA-256 |
| --- | --- |
| Installed TideFS CLI | `443296ceb4fc7ebff759155daabdff849c64ae3a626c91fffcdd7ba9ea43aca3` |
| Matched run, including final decision | `b08b6976e7ebe1ca9cf729d1a4df7a55caeb5a098b6d4ff56846165cd9083a91` |

## Signed mixed recovery and performance on 333038d3e

All six arms exported and verified the live file, live volume, saved file,
retained clone, and volume rollback after cold reopen. Performance did
not qualify. The signed `tidefs/tidefs@333038d3e` CLI and OpenZFS
ran on fresh mirrors under stock Linux `7.0.0-44-generic`, using the
unchanged `tidefs/tidefs@6c4eb1c3` runner and the same two-vCPU, 1 GiB guest
limits. Each arm synced 12,289 volume writes and 1,536 file writes. The
sequence was OpenZFS then TideFS, TideFS then OpenZFS, and OpenZFS then
TideFS.

| Arm | File writes/s | File p95 (ms) | Block writes/s | Block p95 (ms) | Writes/s through export | Final drain (s) | Import through exact file read (s) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| TideFS 1 | 1.238 | 2361.574 | 8.574 | 303.226 | 9.635 | 1.530 | 6.343 |
| TideFS 2 | 5.099 | 425.712 | 20.152 | 255.571 | 22.647 | 0.632 | 1.166 |
| TideFS 3 | 7.997 | 183.006 | 44.446 | 117.441 | 49.909 | 0.510 | 0.701 |
| **TideFS median** | 5.099 | 425.712 | 20.152 | 255.571 | 22.647 | 0.632 | 1.166 |
| OpenZFS 1 | 34.403 | 81.742 | 71.975 | 52.134 | 80.574 | 0.843 | 8.978 |
| OpenZFS 2 | 169.932 | 13.022 | 160.240 | 15.324 | 179.905 | 0.155 | 6.479 |
| OpenZFS 3 | 178.944 | 11.673 | 214.252 | 9.725 | 240.534 | 0.119 | 6.383 |
| **OpenZFS median** | 169.932 | 13.022 | 160.240 | 15.324 | 179.905 | 0.155 | 6.479 |

Median TideFS throughput through export was 12.6% of OpenZFS. Median
file and block p95 were 32.69 and 16.68 times the reference, respectively.
The largest throughput deviations from each median were 120.4% for
TideFS and 55.2% for OpenZFS, far beyond the 5% stability limit. The QA
guest also reported 26.9% CPU steal across the run; these data do not
isolate its effect on either arm. OpenZFS itself was much slower than in
the [earlier run](#fresh-mixed-recovery-on-signed-2001ca6ca), so the
cross-revision difference does not establish a TideFS regression.

This comparison did not use the packaged Linux `7.3.8` kernel. Building
OpenZFS `2.4.5` for that kernel stopped at the missing
`CONFIG_ZLIB_DEFLATE` check. The stock kernel does not forward the FUSE
mount-wide `syncfs` request. Retain the same per-write sync and cold
checks and repeat under stable conditions; do not score this run as
packaged-kernel or physical power-loss acceptance.

| Artifact | SHA-256 |
| --- | --- |
| Installed TideFS CLI | `8238caa17b6fdcd576d2731881777f072830e099c2a4ed78fa30b218baca86d8` |
| Matched run, including final decision | `64ff3b328a065b98c11e655435015a347e80a0057ef5524191cba668f85b2394` |
| Runner log with CPU counters | `5be5988df57cf1ec6353304bf0cf3c5af81b48b2d549cedb5444dd231584996f` |

## Shared Linux 7.3.8 mirror smoke

On December 14, 2026 UTC, OpenZFS 2.4.5 zvol and signed TideFS ublk from
`tidefs/tidefs@333038d3` both passed the mirrored block cut smoke
using the same Linux 7.3.8 image and unchanged `tidefs/tidefs@6c4eb1c3`
runner. Each arm checked the 16,384-page seed, acknowledged 64 synced
writes, then lost the whole guest while the writer was still running. A
separate guest reopened the same mirror and verified all 16,384 pages.

The comparison-only kernel enables `CONFIG_CRYPTO` and
`CONFIG_CRYPTO_DEFLATE` on the packaged configuration so OpenZFS can use
kernel deflate. It retains built-in FUSE and ublk and the packaged FUSE
`syncfs` forwarding patch. The packaged kernel is unchanged. This check
qualifies neither sustained throughput nor hardware power loss.

| Artifact | SHA-256 |
| --- | --- |
| Shared kernel image | `aa9b4cb8fd51177f41a2e46832eda276ae475a26f16d39f7e4a5b0833ceeec01` |
| OpenZFS 2.4.5 source archive | `d67b9492c4457e0825fe9265e5a5fd4d7563b0d0a75ca91e5bcf9674f1d3dfec` |
| Runner and comparator input hash list | `8e9d75754b46d31799041345a9ee61e5398b2e3f53c300ffe3c3d0f7cf33b541` |
| Both smoke arms and host cut markers | `99dc45e234660f4b927a29b84c3cc6b34482f70b00f11fb5cb560a830aeba6ab` |
| Exact OpenZFS cold read | `6347a69c8461d38c40ecd6cc50f79e88cb73c1913ed38255adc5a406cca07bcb` |
| Exact TideFS cold read | `eebbb4049f6d6629e0572ebb86c96413b7bc9c248d6b75b3326af7abf23fb170` |

## Sustained mixed comparison on shared Linux 7.3.8

On December 14, 2026 UTC, all six arms passed exact cold recovery on
[the shared comparison image](#shared-linux-738-mirror-smoke). The
unchanged `--profile mixed` runner used the same signed
`tidefs/tidefs@333038d3e` CLI and OpenZFS 2.4.5 as the block cut smoke.
Every fresh mirror ran 12,289 volume writes and 1,536 file writes with
per-write sync and a clean export. Independent cold boots checked the
live file and volume, saved file, retained clone, and volume rollback
against the exact expected bytes. Unlike the smoke, these boots followed
clean export, not a cut with the writer alive.

**Performance did not qualify.** Through-export throughput varied from
the median by up to 10.4% on TideFS and 75.1% on OpenZFS, outside the 5%
limit. TideFS's median throughput was 12.7% of OpenZFS's. Even the
fastest observed TideFS arm was slower than the slowest observed
OpenZFS arm. Median file and volume p95 latency were 59.1 and 25.2 times
as high, respectively. These are measurements from this run, not stable
ratios or a cross-revision regression estimate.

The outer QA VM passed the quiet preflight (1.11–1.49% CPU steal across
three 15-second intervals). It then lost 16.0% of aggregate CPU time
to the hypervisor over the measured run. Per-arm steal brackets the
write console's lifetime with five-second outer-VM samples. It is not
a per-process or physical-device metric. The comparison does not show
how much of the throughput gap is due to contention.

| Arm in run order | Writes/s through export | File writes/s | File p95 (ms) | Volume writes/s | Volume p95 (ms) | Drain (ms) | Import through exact file read (ms) | Outer VM steal during write guest |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| OpenZFS 1 | 77.460 | 36.239 | 74.548 | 68.918 | 57.333 | 165.348 | 404.645 | 31.7% |
| TideFS 1 | 35.423 | 6.663 | 271.075 | 31.526 | 153.002 | 482.144 | 912.422 | 14.8% |
| TideFS 2 | 39.531 | 6.497 | 354.161 | 35.213 | 141.814 | 737.258 | 1684.749 | 14.7% |
| OpenZFS 2 | 310.875 | 264.228 | 5.991 | 277.296 | 5.624 | 153.943 | 418.229 | 8.0% |
| OpenZFS 3 | 398.247 | 333.114 | 3.408 | 355.682 | 3.285 | 164.090 | 566.119 | 1.6% |
| TideFS 3 | 43.528 | 6.418 | 358.186 | 38.778 | 139.440 | 709.008 | 867.562 | 9.9% |
| **TideFS median** | 39.531 | 6.497 | 354.161 | 35.213 | 141.814 | 709.008 | 912.422 | — |
| **OpenZFS median** | 310.875 | 264.228 | 5.991 | 277.296 | 5.624 | 164.090 | 418.229 | — |

The TideFS volume writer still spent 63.264–134.942 s inside sync calls
after the last file sync. Reducing the end-of-run drain alone cannot
remove that wait. Keep the two writers and the cold checks in the next
matched comparison. This result does not qualify performance on the
shipped kernel or hardware power loss.

| Artifact | SHA-256 |
| --- | --- |
| All six timed arms and recovery results | `22b5f2e48eb23f1cb23b9a6aef3ababc73d0d2108d963332293cfd6210af8487` |
| Outer VM CPU and pressure samples | `a13a5c961641fd640ea3b1772b36baccab7b2b0b4c8fa55e56fc02c21233b558` |
| Quiet preflight samples | `35633b5797db989f2251d4973e5f46424609c68e13bdc28ef054e8fb182dd2b1` |
| Runner and comparator input hash list | `8e9d75754b46d31799041345a9ee61e5398b2e3f53c300ffe3c3d0f7cf33b541` |

## Signed reclaim candidate on shared Linux 7.3.8

All six arms recovered exact data after clean export. Performance
failed: median throughput through export was 43.426 durable writes/s
for TideFS and 324.650 for OpenZFS. Throughput deviated from the
median by up to 45.0% and 29.8%, respectively, beyond the 5% bound.
The fastest TideFS arm was still slower than the slowest OpenZFS arm.
These are observations from this run, not stable ratios or a regression
estimate between TideFS revisions.

On December 14, 2026 UTC, the unchanged mixed runner used the
QA-signed `tidefs/tidefs@e4aee9d04b64670854ed91da71b07526f344a9a8` CLI (SHA-256
`2100ee877a57cb9faddc415cad6da262f6e73a598f3ab0b7b5a096f02470f231`)
and OpenZFS 2.4.5 on the same Linux 7.3.8 comparison kernel. The
comparison kernel adds deflate for OpenZFS and is not the shipped
TideFS kernel. A separate process-cut smoke after 64 durable replies
per arm verified all 16,384 volume pages on both systems before the
mixed trials. Each mixed arm ran 1,536 file writes and 12,289 volume
writes with per-write sync and clean export. Independent cold boots
verified the live file and volume, saved file, retained clone, and
volume rollback. Neither check simulates loss of physical power.

| Arm in run order | Writes/s through export | File writes/s | File p95 (ms) | Volume writes/s | Volume p95 (ms) | Drain (ms) | Import through exact file read (ms) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| OpenZFS 1 | 345.593 | 290.711 | 4.360 | 308.263 | 4.167 | 138.388 | 364.525 |
| TideFS 1 | 43.426 | 7.742 | 186.784 | 38.673 | 137.054 | 595.184 | 849.100 |
| TideFS 2 | 47.108 | 7.553 | 213.655 | 41.942 | 133.948 | 474.576 | 2288.678 |
| OpenZFS 2 | 227.975 | 139.681 | 17.856 | 203.160 | 11.218 | 153.168 | 479.717 |
| OpenZFS 3 | 324.650 | 228.634 | 7.452 | 289.584 | 4.756 | 147.564 | 408.331 |
| TideFS 3 | 23.900 | 2.989 | 1370.634 | 21.266 | 156.188 | 585.122 | 725.855 |
| **TideFS median** | 43.426 | 7.553 | 213.655 | 38.673 | 137.054 | 585.122 | 849.100 |
| **OpenZFS median** | 324.650 | 228.634 | 7.452 | 289.584 | 4.756 | 147.564 | 408.331 |

The outer QA VM passed the quiet preflight (less than 0.1% CPU steal
in each of the three 15-second intervals) but lost 16.6% of aggregate
CPU time to its hypervisor during measured runs. This does not isolate
contended device service time from software cost. The TideFS volume
writer still spent 51.615–98.555 s inside sync calls after the last file
sync; the final drain was 0.475–0.595 s. Keep the two writers and cold
checks in the next comparison: a faster final drain cannot account for
this gap.

| Artifact | SHA-256 |
| --- | --- |
| Six timed arms and recovery results | `a27d11a88578b87da7fd8428f673277685140d4313ef9324cccc9c538a782be3` |
| Matched block recovery smoke | `7b17838248ba863e32f03ef9736945c7be4e87c5c626a5af62c8e235d570d15d` |
| Runner and comparator input hashes | `08df225273429e2e593275a81377d02028f558eed12789729d1eed8ec1e7c038` |
| Quiet preflight samples | `4e7d4668a96d3ad4d249b038b765f99863d026f3742ec8948402d7c95bf9e7dc` |
| Outer VM CPU and pressure samples | `7b2c4df9aab536642b9a180be297c240430775678f1d37a59f902d83f01bd3bf` |

## Shared-kernel smoke on signed 3c99cf487

On December 14, 2026, the signed `tidefs/tidefs@3c99cf487` userspace
and OpenZFS 2.4.5 ran on the same Linux 7.3.8 comparison kernel. The
mirror smoke made 64 acknowledged synchronous writes on each arm, cut
the entire guest, and verified all 16,384 pages after restart on both
arms. The comparison kernel includes the OpenZFS modules and is not the
offline package's kernel image.

The sustained comparison did not start. No sequence of three consecutive
15-second samples met the quiet-host criteria within nine minutes. CPU
steal exceeded the 2% bound in all 36 samples (3.776% minimum, 6.716%
median, 16.727% maximum). The smoke qualifies neither sustained speed
nor cross-revision speed changes.

| Evidence | SHA-256 |
| --- | --- |
| Exact post-cut smoke | `8d3d4179bf893fbf8b65675df6c568299a38ad9d7d5574e8b302e62953c2b3a5` |
| Sustained preflight refusal | `409d2cf0eacfd1ae402ff83623132b35eca75826af17aee46be34e983626aa3a` |
| Host samples | `574a1271647474c9bdaefdbb182d70236e763360c6b3fa8715b6fccc32bf95a8` |

## File writer alone on the saved mixed mirror

On the same signed `tidefs/tidefs@2001ca6ca` CLI, removing the volume
writer did not close the file performance gap. Three fresh pairs kept
both mounted carriers and the original saved file, volume snapshot, and
volume clone. Only the file issued 1,536 4 KiB overwrites, each followed
by `fsync`. The kernel, memory, vCPUs, verified OpenZFS tools, original
readiness deadline, and media geometry matched the mixed repeat above.
The diagnostic used a private variant of that runner, not the acceptance
run. All six boots verified the final live file, saved file, unchanged
volume, and clone. The file-only arm verifies the unchanged volume
against its saved bytes instead of asking for a rollback with no change.
An earlier fixture invocation tried that no-op rollback; TideFS refused
it as already matching, so that invocation is not a timed pair.

| Arm and trial | Writes/s through export | File p95 (ms) | Import through exact file read (s) |
| --- | ---: | ---: | ---: |
| TideFS 1 | 7.595 | 176.742 | 3.235 |
| TideFS 2 | 8.911 | 146.019 | 3.214 |
| TideFS 3 | 9.186 | 141.344 | 3.120 |
| OpenZFS 1 | 383.144 | 2.832 | 6.371 |
| OpenZFS 2 | 417.192 | 2.599 | 6.362 |
| OpenZFS 3 | 427.979 | 2.550 | 6.356 |
| **TideFS median** | **8.911** | **146.019** | **3.214** |
| **OpenZFS median** | **417.192** | **2.599** | **6.362** |

TideFS file p95 was 146.019 ms alone and 163.395 ms in the
earlier mixed run. The two runs do not isolate every scheduling cost.
They do show that the large file slowdown does not require competing
volume writes. Keep the single-writer service cost in scope; pairing
requests alone cannot qualify this file path. The finite workload and
its spread do not qualify sustained performance or physical power loss.
The checked diagnostic model covers disjoint logical updates, not I/O.

| Evidence | SHA-256 |
| --- | --- |
| Three matched file-only pairs | `cd3e9ffa1102e16b642914150099ed375d87812c027dde9f71f7a70ee05a5235` |
| Diagnostic source manifest | `1d566a18aee6e26e079e1987ff18c2a7ac2f2d8c33fb5b4afd50d5dc7939cefa` |
| Checked oracle | `ad1b3c3e147409a6dbd38ae261616daf0884132dd646716a861263b8b423ad3e` |

### Where the isolated file writer spent its time

One additional matched pair on the same signed `tidefs/tidefs@2001ca6cad48bc1e51466379ae3f103803f38f75`
separately timed the application `pwrite` and `fsync` calls for the 1,536
file overwrites. It kept the same saved views, kernel, VM and fresh-media
geometry. Both arms exported and restarted, then verified the final live
file, saved file, unchanged volume and clone.

| Arm | In `pwrite` (s) | In `fsync` (s) | Outside both calls (s) | Writes/s through export |
| --- | ---: | ---: | ---: | ---: |
| TideFS | 1.362 | 175.016 | 0.021 | 8.676 |
| OpenZFS | 0.035 | 3.770 | 0.021 | 390.473 |

More than 99% of TideFS's consumer write interval was inside `fsync`,
not `pwrite` or the time between calls. This locates the cost at the
application boundary, not at a particular lock, metadata operation, or
member barrier. Use this isolated control to evaluate changes to the
file durability path. Do not treat one pair as throughput acceptance.
The checked `MixedMirrorTail.v` model covers disjoint, ordered timing
intervals, not the filesystem or storage timing.

| Evidence | SHA-256 |
| --- | --- |
| Matched syscall partition and cold recovery | `81ac20ea7478200b20fe7b815e9c017cbb976a1140894d8bb90b8ab40462b7bc` |
| Diagnostic source manifest | `de8f5b62ab2806e05361e5d645fb14ac4e9fde2076f2a86a771b8c82363fdf9b` |
| Checked model source | `5349a903a27236fcd8aea4b8e37e554f678f92933726c247b9d3f15af204591a` |

### Mounted commit time inside isolated file fsync

An untraced control and a traced repeat on signed `tidefs/tidefs@2001ca6c`
each completed 1,536 file syncs without a volume writer. Both verified
live and retained bytes after clean export and a cold boot on stock
Linux `7.0.0-44-generic`. The control reached 8.182
writes/s through export and the traced arm reached
8.003. This is a diagnostic pair, not a stability
or performance gate.

The trace kept all 84,410 events and matched each successful
consumer syscall to one FUSE request. Of 189.591 seconds
inside `fsync`, 180.844 were inside the mounted commit.
The following rows do not overlap:

| Part of file sync | Wall seconds |
| --- | ---: |
| FUSE preflush | 7.349 |
| Filesystem checkpoint publisher | 68.356 |
| Other work within the mounted commit | 112.489 |
| Final local sync check and barrier | 0.711 |
| Other request work and time outside the traced request | 0.686 |

All 1,536 calls entered the checkpoint publisher; none entered the
probed intent flush. The publisher includes preparation and selection.
The remaining commit interval has not been split into its internal
stages. This measures wall time, not device latency or removable work.
Keep the durability checks and test any new committed-work design under
both steady overwrites and pressure. `MixedMirrorTail.v` and
`CheckpointPhaseTrace.v` check interval ordering and accounting, not the
compiled probe locations or media behavior.

| Evidence | SHA-256 |
| --- | --- |
| Trace | `efcd51e23d0ebea8f0f015f0daeba6010f2b2cb328771926ec74c5e390881ed6` |
| Traced run and recovery | `9706701e615e7ca78ef153a1c0616de93645a10968e5fd9966ec920b0860f0c3` |
| Untraced control and recovery | `37af132a9f38779c5d2450d6b3bf3a7f038e7b80913aa786626bfd2319fd6a89` |
| Diagnostic source manifest | `919495b2d3e7055fca2f644fa173ce935d4dc9161c3c99336b185265e18f7965` |
| Combined Rocq check | `7d23f313f7d7a13ff6d5360a2f8aa4b4be742768049b903c7bc3ee0315d16f0f` |

## Volume writer alone on the saved mixed mirror

Three more matched pairs used the same signed CLI, both carriers, and
saved mirror layout as the file-only run. Only the volume issued writes:
12,289 4 KiB writes including the new allocation at page 48, each followed
by `fsync`. All six cold boots verified the final volume, untouched pages,
the unchanged live and saved file, and the volume clone. Both stacks
rolled the volume back to its saved snapshot and exported cleanly.

| Arm and trial | Writes/s through export | Volume p95 (ms) | Import through exact file read (s) |
| --- | ---: | ---: | ---: |
| TideFS 1 | 168.981 | 6.860 | 5.295 |
| TideFS 2 | 172.039 | 6.525 | 5.233 |
| TideFS 3 | 169.205 | 6.653 | 5.153 |
| OpenZFS 1 | 370.673 | 3.016 | 6.374 |
| OpenZFS 2 | 352.757 | 3.140 | 6.404 |
| OpenZFS 3 | 367.721 | 3.045 | 6.397 |
| **TideFS median** | **169.205** | **6.653** | **5.233** |
| **OpenZFS median** | **367.721** | **3.045** | **6.397** |

Before drain, TideFS reached 170.549 volume writes/s alone
versus 45.930 writes/s in the mixed run. Its p95 was 6.653 ms
alone versus 114.643 ms mixed. These separate runs do not assign the
increase in mixed latency to one lock or checkpoint. They show that the
cost of the mixed path matters, and that removing the file writer still
leaves TideFS at 46.0% of the OpenZFS
through-export rate. Neither problem can substitute for the other. The
mixed sustained gate remains a separate acceptance run.

| Evidence | SHA-256 |
| --- | --- |
| Three matched volume-only pairs | `2f2012de9a92e371552035c1ca85eb31b3e78435f5b0013d80a3abae46f7a0eb` |
| Same installed run including both single-writer profiles | `f3b5ecb06a67105f0ed2a116bc2c98f6b750167c82fdaf34e5d1a80415c586b0` |

### Reclaim draining inside the mirrored file commit

A second matched pair on December 13, 2026 UTC used the same signed
`tidefs/tidefs@2001ca6ca` CLI, fresh media, file-only workload, stock Linux
`7.0.0-44-generic` and 1 GiB/two-vCPU guest. Both arms recovered exact
cold data and preserved the seeded volume and saved views. The trace
retained all 117,828 records and paired one FUSE request with
each of the 1,536 successful syncs. The untraced control took
191.253 seconds in application `fsync` and completed
7.946 writes/s through export. The traced run took
197.383 seconds in application `fsync` and completed
7.677 writes/s through export.

| Observed scope | Calls | Wall seconds |
| --- | ---: | ---: |
| Mounted commit | 1,536 | 188.699 |
| Checkpoint publisher, inside commit | 1,536 | 70.809 |
| Post-commit maintenance, inside commit | 1,536 | 117.204 |
| Reclaim drain, inside maintenance | 1,380 | 117.179 |
| Queue persistence, nested in maintenance | 1,825 | 40.736 |
| Final barrier, outside commit | 1,536 | 0.740 |

Only 0.685 seconds of commit wall time
were outside the publisher and maintenance scopes. Do not add nested
rows. The drain includes making reclaim obligations durable and handing
off obsolete objects. The trace does not show which work can move out
of sync safely or how much time a bounded replacement would save. Keep
the final barrier and the rule that reclaim cannot delete an object
before its obligation and exclusion from retained roots are verified.
This pair is diagnostic, not throughput acceptance.

| Artifact | SHA-256 |
| --- | --- |
| Complete trace | `b025bcb86c3ac917f6bb3187392f67335fa6a398936f856b9c4a28c5aaf90c4f` |
| Untraced control | `83d073ad79a8f6fa2b7cbbe466ad5159a6316dfff95f67567c934c4f6fdf5adf` |
| Traced run | `b7e923e2de2e06cfd18039ba601d0f565b153cf85b2f3c50641a2593d0069bcf` |

### Queue preparation inside the mirrored file reclaim drain

On December 14, 2026 UTC, two file-only arms ran the unchanged signed
`tidefs/tidefs@0fbbd8279a31294c41c88012c610487ecd07dd03` CLI on fresh
256 MiB mirror members under Linux `7.0.0-44-generic`. Each arm synced
1,536 file writes through FUSE. The ublk volume was attached but did not
write during measurement. Both arms exported and then verified exact
file data, the saved views, and the unchanged volume in an independent
cold guest. The untraced control took 228.781 seconds in `fsync`
at 6.636 writes/s through export. The traced arm took
251.913 seconds at 6.013 writes/s. Outer-VM CPU steal was
6.7% and 2.4%, respectively. This is a diagnostic pair, not a tracing
overhead estimate or an OpenZFS comparison.

The capture retained all 2,670,954 records and matched one completed
FUSE request to each `fsync`. The live parser's 200 MiB decoded limit
rejected the capture after both guest checks passed. Offline replay
raised just that limit to 256 MiB and checked the same capture without
relaxing event counts, nesting, or request matching.

| Scope | Calls | Wall seconds |
| --- | ---: | ---: |
| Mounted commit | 1,536 | 241.183 |
| Checkpoint publisher | 1,536 | 89.711 |
| Reclaim drain | 1,380 | 150.572 |
| Queue preparation within reclaim | 3,206 | 89.399 |
| Strict receipt reads within reclaim | 835,044 | 83.709 |
| Queue publication within reclaim | 1,380 | 32.087 |
| Raw retirement within reclaim | 1,380 | 15.679 |
| Serial retirement within reclaim | 447 | 8.694 |
| Pool barriers within reclaim | 4,586 | 8.114 |
| Canonical protection within reclaim | 1,380 | 1.243 |
| Final file sync barrier, outside commit | 1,536 | 0.907 |

These are inclusive timings; don't add nested rows. In this workload
queue preparation was the largest measured reclaim stage. It encodes
queue rows and verifies the current paged queue against Pool receipts.
The receipt counter also includes calls outside preparation. The trace
counts function calls, not physical reads. Neither removing the final
barrier nor speeding up the retained-root walk addresses this cost.
The [selected-debt design](../../docs/design/foreground-storage-redesign.md#keep-reclaim-debt-in-the-selected-commit)
must bound queue updates and retirements, not just foreground additions.
Keep exact protection, ordered handoff and bounded progress under pressure.

| Artifact | SHA-256 |
| --- | --- |
| Untraced control | `498ae6d8fc63dabb802a26b2255e6a4c2aace234cc41c50625b0c6c3d449064c` |
| Full trace capture | `7a937f83af5fd14e833fe0416aa3b653586b8a26a449da189b8cd4d02a29add3` |
| Exact traced cold guest | `09cd29f064d90f54e061678d8be3128ba58bebb7c16f80bae2a412a42f7ac47f` |
| Offline trace accounting | `794f5b5ea712561f3b3e5548b524532f6b06420add24722d5ca6a16a4e18ee7d` |

### Same-commit reclaim queue reuse

This experiment is not on `master`. On December 14, 2026 UTC, two matched
pairs gained 4.2% and 3.2% through export, below the 16.5% spread between
the unchanged controls. The p95 got worse in the first pair and was
nearly unchanged in the second. This does not justify changing the
acknowledgment path.

The trial omitted duplicate queue preparation only when the same owner
had just verified and selected the exact queue and no deferred trim had
added debt since selection. It did not omit the pre-drain Pool ordering
sync, the protection and retirement checks, or the final carrier sync.
The Rocq check models the same-commit rule, a later trim invalidating it,
and the separate ordering requirement. It assumes exact current
observations. It does not establish how the device persists them.

Both CLIs used the same locked Nix toolchain. Each arm offered 1,536
file writes and syncs through FUSE on a fresh two-member 256 MiB mirror
with the ublk volume still attached but not writing. The untraced
`--mixed-only file --tidefs-control-only` fixture and stock Linux
`7.0.0-44-generic` match the earlier file-only diagnosis. It is not the
stock sustained mixed comparison: there was no OpenZFS arm here.
All four cold imports verified the acknowledged bytes, seeded volume,
and saved views.

| Order | Build | Writes/s through export | Application `fsync` sum (s) | Write plus `fsync` p95 (ms) |
| ---: | --- | ---: | ---: | ---: |
| 1 | Control | 7.918 | 191.952 | 178.840 |
| 2 | Candidate | 8.252 | 183.864 | 184.466 |
| 3 | Candidate | 9.520 | 159.404 | 140.848 |
| 4 | Control | 9.224 | 164.611 | 141.067 |

A separate KVM run with the candidate and packaged Linux `7.3.8` on
64 MiB mirrored members recovered all 12,289 volume and 1,536 file
acknowledgments in the concurrent arm. Cuts before inventory selection
and after the first member synced the selector also recovered the
acknowledged prefix and retained snapshot and clone data. These arms
were not timing runs. A focused test on a complete raw mirror flipped
one byte in a selected reclaim page before syncing a dirty file. File
sync returned the same error as a strict queue read. After byte
restoration, a cold read-only open recovered the prior Pool generation,
filesystem root, reclaim index, exact queue, and original file bytes.
The first attempt stopped before corruption because it asked the mirror
for a singleton-only selection ID. Neither test used a signed candidate
install.

| Build | Source | CLI SHA-256 |
| --- | --- | --- |
| Control | `tidefs/tidefs@840125ca5d59f54f414db706906561267f8f6fcb` | `34c44fad482de747047930711bc6223159734b43f850da518d342df18bc95f53` |
| Private trial | `tidefs/tidefs@19c0636eefb627dd748ade9b3de85b6bd8b8a683` | `cdd0de7e4f5170b7c601de3ee84dc3df696206fc81960ec800a4449b402ff2a6` |

| Artifact | SHA-256 |
| --- | --- |
| File-only runner | `6467c05b6ac843781c3d9685b7a21b4a0099f9917f4a407d21dfcc49b47c24a8` |
| File-only guest consumer | `c7c073e834bb7d1338c7b972a2f1d5655e12589e1d939203ab5c36e2c7aaf2d1` |
| Timing and exact recovery (1-control) | `becbaf366c0e823f1a2a76ff801e076bb53e951d35254b0a37cc26d435297a4e` |
| Timing and exact recovery (1-candidate) | `1cc21706114cd7f1e6e255bbe89bb628b83940b09c86c59877a60720ef55d6cf` |
| Timing and exact recovery (2-candidate) | `733ba491adda63e083e1ca2d94dd38d67ee49cf15070bdd5b8408a7b49063e8d` |
| Timing and exact recovery (2-control) | `10dfd2722bbc09ea6f9b5e52e5f784e23d61df304bf3e99d6bcb31c7b4efbcf4` |
| 64 MiB concurrent mirror | `71d0534f42c2db3dc8a9dd136835a4d1f0349dda17abfd50916184c8276a877d` |
| Before inventory selection | `14e48d39caecda90828cf5beb0309a1ba04ce008636ef85043993086ab43e13a` |
| After first member synced its selector | `00862f6ee12ec6d651c7906bec98bba89c2b6e8bf62833372e5539450397cd62` |
| Rocq and `rocqchk` | `f9c0777ad1575bf80f7106be4a7231b18428be0424ca9ce5897acc5100f81529` |
| Corrected mirror damage test | `c23fdfea9d248ebbed68e01e580a3d4a9a6ddd4729126da797e3cb751ad68e4f` |

### Repeat the installed mirror gate on `f2dbb3d08`

On December 17, 2026 UTC, the [offline install](../offline-transfer/README.md#offline-verified-f2dbb3d08)
provided the exact CLI, SHA-256
`75de00da30d9520ac5f8b2bd56dd59fce070bf78f106ec9b4a74a5b638382257`.
The same stock `7.0.0-44-generic` kernel and OpenZFS module as in the
`db0f1a7c` control ran both arms, on two preallocated 256 MiB partitions
per arm with QEMU `cache=none` and private tmpfs backing. Each of three
alternating pairs wrote 12,288 direct 4 KiB pages at queue depth one,
with an `fdatasync` per write. All six sustained arms recovered all
16,384 expected pages after abrupt VM death. Both 64-write smoke arms
also passed exact recovery. These were VM cuts, not physical cuts.

| Arm | Median writes/s | Median p95 (ms) | Max deviation in writes/s | Max deviation in p95 |
| --- | ---: | ---: | ---: | ---: |
| TideFS ublk | 477.160 | 2.600010 | 0.891% | 0.793% |
| OpenZFS zvol | 2,188.403 | 0.507176 | 15.418% | 4.497% |

`stable: false`, `matched_durable_write_target: false`. The first zvol
trial deviated from the OpenZFS throughput median by more than 5%;
no trial was dropped. TideFS's median throughput was 21.804% of zvol's,
and the median of TideFS's p95s was 5.126 times the corresponding zvol
figure. The run is not eligible as a stable comparison and does not
replace the prior stable failure. It neither isolates the cause of the
zvol variation nor shows a performance regression across revisions.
`checks.sha256`, covering both the smoke and sustained results in the
QA archive, has SHA-256
`08a828dd485d4fedff855867a36205397dbdd7e320cba79bc44916ea0e4ed122`.

### Repeat the installed mirror gate on `aaf6e1b43`

On December 17, 2026 UTC, the [offline install](../offline-transfer/README.md#offline-verified-aaf6e1b43)
provided the exact CLI, SHA-256
`10551ce8d56716f1900358b6b5003dbd149265f4c2dfc27fc9e247e33ee478c9`.
The comparison used the same stock `7.0.0-44-generic` kernel and
OpenZFS reference as above. Each of three alternating pairs ran 12,288
4 KiB direct overwrites at queue depth one, each followed by `fdatasync`.
Both smoke arms and all six sustained arms recovered all 16,384 expected
pages after killing QEMU. The host backing remained powered.

| Arm | Median writes/s | Median p95 (ms) | Max deviation in writes/s | Max deviation in p95 |
| --- | ---: | ---: | ---: | ---: |
| TideFS ublk | 482.253 | 2.597350 | 3.577% | 0.244% |
| OpenZFS zvol | 2,177.645 | 0.510826 | 5.703% | 1.139% |

`stable: false`, `matched_durable_write_target: false`. OpenZFS throughput
exceeded the 5% deviation limit; no trial was discarded. TideFS reached
22.146% of reference median throughput at 5.085 times its median p95.
This does not replace the previous stable failure or establish a change
in performance between revisions. The full smoke and sustained manifest,
`checks.sha256`, has SHA-256
`e049b5677438535f1aa4dd7dea60e67ca87222814e9e0d81b44337c1137acc3c`.

### Repeat the installed mirror gate on `ba575dbdb`

On December 17, 2026 UTC, the [offline install](../offline-transfer/README.md#offline-verified-ba575dbdb)
provided `tidefsctl` SHA-256
`1cd09e11481aad475a75b04e0b15866c60c35bcb3e9ead0ca9a780d03dee8e48`.
The run kept the stock `7.0.0-44-generic` kernel and OpenZFS reference,
three alternating pairs of 12,288 direct 4 KiB overwrites at queue depth
one, and `fdatasync` after every write. Both smoke arms and all six
sustained arms recovered all 16,384 expected pages after a QEMU process
cut; the host backing stayed powered.

| Arm | Median writes/s | Median p95 (ms) | Max deviation in writes/s | Max deviation in p95 |
| --- | ---: | ---: | ---: | ---: |
| TideFS ublk | 475.918 | 2.589741 | 2.824% | 0.613% |
| OpenZFS zvol | 2,222.699 | 0.514297 | 12.988% | 0.272% |

`stable: false`, `matched_durable_write_target: false`. OpenZFS throughput
exceeded the 5% deviation limit; no trial was discarded. TideFS reached
21.412% of reference median throughput at 5.035 times its median p95.
This does not supersede the earlier stable failure, isolate the source
of variation, or establish a change in performance between revisions.
The smoke and sustained manifest `checks.sha256` has SHA-256
`ec9f8511a12768bfa71aa86e8a3896b5c1eb75deb28c6ee6bdcb04b22808c5d8`.
