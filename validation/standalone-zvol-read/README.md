# Sustained warm reads on standalone ublk and OpenZFS

Run the comparison in a disposable Linux guest with ublk, OpenZFS, Python 3,
and ext4 scratch space. Use a block-enabled TideFS CLI pinned by SHA-256.

```sh
TIDEFS_TEST_ISOLATED_UBLK=1 unshare --mount --propagation private \
  python3 -I -B -u validation/standalone-zvol-read/run.py \
  /absolute/path/to/tidefsctl CLI_SHA256 /absolute/path/to/new-scratch
```

The runner seeds and syncs identical data on two 64 MiB block volumes with
separate 256 MiB loop members. It reopens each carrier and warms the entire
512 KiB working set before each run. Each batch checks 65,536 aligned 4 KiB
`O_DIRECT` reads at queue depth one in the same seeded order. Throughput
includes byte comparison; p95 measures the read call. The runner reports
guest CPU steal and loop-device read counters, including warm-up. It stops
its own ublk owner, exports its own zpool, and detaches both loops. A batch
with the wrong bytes fails; exit status 1 with a complete timing summary
means the warm comparison did not meet the timing target.

Add `--trace-named` to count member `pread64` calls and bytes for five
individually verified reads in a separate run. This mode requires `strace`
and does not report latency or physical media traffic.

## First comparison

Linux `7.0.0-44-generic`, six shared vCPUs, OpenZFS userspace `2.2.2` and
kernel module `2.4.1`. The zvol used 4 KiB volume blocks, checksums on,
compression off, `primarycache=all`, and `sync=standard`. TideFS used an
optimized Cargo CLI from `tidefs/tidefs@617bdd1ee` (SHA-256
`aad11d9876badeaa6e552e73409b064335507bcb4a5d02a75f30a1d18deb44ea`).
Order was zvol/TideFS, TideFS/zvol, then zvol/TideFS. All reads were exact.

| Carrier | Trial IOPS | Trial p95 (ms) | Trial guest steal |
| --- | --- | --- | --- |
| OpenZFS zvol | 8,537 / 8,944 / 8,461 | 0.151 / 0.131 / 0.137 | 7.5% / 7.4% / 6.3% |
| TideFS named ublk | 1,720 / 1,733 / 1,790 | 0.684 / 0.697 / 0.682 | 2.9% / 3.9% / 3.0% |

TideFS delivered 20.3% of the zvol's median throughput at 5.00 times its
median p95. Worst deviations from the median were 4.8% in IOPS and 10.3%
in p95 for the zvol, and 3.3% and 1.9% for TideFS. The zvol tail exceeded
the 5% noise allowance, so the comparison did not qualify new cache policy.

For all five traced 4 KiB reads, TideFS requested 68,908 member bytes in
eight calls, including a 65,664-byte read for the full allocation record.
The untraced TideFS runs each counted just nine loop reads including warm-up.
The results show member-read amplification on this warm path, not physical
I/O amplification. They do not measure write durability or clustered reads.

## Compare a base volume and its clone under one owner

Run `shared.py` in place of `run.py` with the same CLI, digest, scratch
arguments, and isolation requirements. Pass `--zvol-id /absolute/path/to/zvol_id`
in a guest without udev. The runner seeds identical data on both carriers,
snapshots and clones each volume, then overwrites the first 4 KiB on each
base. It checks the different base and clone bytes after reopening. On
TideFS, the clone attaches through the base volume's live standalone Pool
owner. The runner checks that detaching the clone leaves the base device
and its disk sequence unchanged.

Three alternating pairs per workload check 8,192 warm 4 KiB `O_DIRECT`
reads per reader per trial by default. In the two-reader arm, each reader
uses queue depth one and starts the measured batch at the same barrier.
Throughput counts both readers; p95 is the higher of their two p95s.
Exit status 1 with both timing summaries means the comparison completed
but missed the gate. Do not mix traced runs with these timing results.

The optimized CLI from `tidefs/tidefs@716025fa1` ran on Linux
`7.0.0-44-generic` in a four-vCPU guest with OpenZFS kernel module 2.4.1
and userspace 2.2.2. Both arms used 64 MiB volumes and separate 256 MiB
loop members. All timed replies were exact.

| Workload | TideFS median IOPS / p95 | OpenZFS median IOPS / p95 | Largest deviation from a median |
| --- | ---: | ---: | ---: |
| One reader | 1,915 / 0.641 ms | 5,129 / 0.322 ms | 4.36% |
| Base and clone | 3,774 / 0.693 ms | 11,359 / 0.289 ms | 3.68% |

Both workloads met the 5% noise bound and missed the throughput and p95
targets. The loop counters include warm-up; they do not separate member
record loads, payload verification, or time waiting for the Pool owner.
An earlier timed attempt stopped on a retryable `owner_busy` status during
clone setup. The runner now retries that typed readiness response, not
failed reads. The completed run did not change TideFS runtime code.

| Artifact | SHA-256 |
| --- | --- |
| CLI | `df5540574950b6b33d3b79739c5b9109feca6ba39ddc3f85b6899c4399077846` |
| Completed timing log | `e505c47ed04fc2b5a845b58d3436c8904dd6c119251a961b6116331b38af7a14` |

## Verify positioned buffer reuse

On Linux with glibc, build the test-only allocation probe:

```sh
cc -Wall -Wextra -Werror -fPIC -shared \
  -DTIDEFS_PROBE_BYTES=65536 -DTIDEFS_COUNT_CALLOC \
  -o /tmp/named-alloc.so validation/auxiliary-pack-zvol/frame-alloc.c
```

Run the comparison command with `--trace-named --allocation-probe
/tmp/named-alloc.so`, once per pinned CLI with a fresh scratch directory.
This checks matching `malloc` and `calloc` calls, not every allocation.
It also damages a byte in the selected allocation outside the requested
4 KiB. The same live device must refuse the read and return exact bytes
after restoration. A fresh attachment then verifies the whole working set.

The control (`tidefs/tidefs@542da9f63`) allocated a second 64 KiB payload
in each of five reads. The candidate (`tidefs/tidefs@e66519786`) did not.
Both requested the same eight member reads and 68,908 bytes per sample.
Three alternating warm pairs on the same member gave median IOPS of
1,714 and 1,937, and median p95 of 0.707 and 0.655 ms. The candidate was
slower in the last pair, and control p95 ranged from 0.618 to 2.285 ms.
The trace demonstrates less copying, not a qualified performance gain.

## Count allocation receipt reads

Run the trace with `--allocation-receipt-reads 1`. For the earlier build,
pass `--allocation-receipt-reads 2`. The trace uses the allocation key to
identify its receipt, rather than counting every record of the same size.
The runner damages the selected receipt while the device is live, checks
that the read fails without returning a block, then restores the receipt
and checks the exact reply on the same device. It also checks damage in the
allocation outside the requested block and reopens after restoration.

On Linux `7.0.0-44-generic`, the candidate issued seven member reads and
requested 68,415 bytes on each of five exact 4 KiB reads. The control
issued eight reads and requested 68,908 bytes. Both builds refused damaged
receipts and allocations. The candidate still reads the whole allocation.
With `--sparse-control --trace-named`, the candidate still needed four
member reads for a hole in a mapped leaf and two for an absent leaf. All
three regions refused a damaged map and read exactly after restoration.

| Artifact | SHA-256 |
| --- | --- |
| Candidate CLI | `0e11d4bc34b835a42c17f7559df979f19826346af7a308431c11e2dd2d479a25` |
| Control CLI | `54e035a3e4dbc7f1eff0f0b2b946a36df83e51d5b1b131a7494155ebcee9f5cc` |
| Candidate trace summary | `5dda6e3bc1bba2716feddf4d19bc1e2677328cd88aedbedccf99441729b7f4d9` |
| Sparse trace summary | `88fbffdff6466c5419b84a86b983893061f876767b2c5d1a8bd915745ed0b63a` |

## Compare allocation sizes

Run `allocation-grain.py` with the same CLI, digest, and scratch arguments
as `run.py`. Add `--trace-only` to check layout and corruption refusal
without an OpenZFS run. The existing writer creates 4 KiB objects when
the fixture syncs each 4 KiB write, and 64 KiB objects when it syncs each
64 KiB write. Both contain the same 512 KiB. No runtime or format change
is needed.

On Linux `7.0.0-44-generic`, receipt and map work stayed in the read path.
The traces verified the allocation lengths in the raw record headers:

| Allocation size | 4 KiB request: member reads / bytes | 128 KiB request: member reads / bytes |
| --- | ---: | ---: |
| Separate 4 KiB | 8 / 15,615 | 101 / 164,818 |
| Packed 64 KiB | 7 / 68,415 | 10 / 134,668 |

Both layouts refused a read of a damaged block on the live device. The
adjacent block remained readable only when it was in a different
allocation. Both layouts read the full working set exactly after restoring
the damaged byte and reattaching. This checks whole-allocation integrity;
it does not authenticate a slice of a damaged allocation.

Six rotated orders completed 294,912 exact timed reads. Guest CPU steal
reached 21.6%. The reference exceeded the 5% noise allowance at both
request sizes, and neither layout showed OpenZFS parity.

| Arm | 4 KiB median IOPS / p95 | 128 KiB median IOPS / p95 |
| --- | ---: | ---: |
| Separate 4 KiB allocations | 2,157 / 0.451 ms | 483 / 2.644 ms |
| Packed 64 KiB allocations | 2,201 / 0.606 ms | 1,139 / 1.050 ms |
| OpenZFS zvol | 8,608 / 0.139 ms | 4,703 / 0.212 ms |

The initial seeds took 2.33 s for separate allocations, 0.16 s for packed
allocations, and 0.58 s for the zvol. The former and the zvol each synced
128 times, versus eight times for packed allocations. The two TideFS
loop images used 1,716,224 and 618,496 allocated backing bytes after seed,
respectively. These are fixture setup costs, not a matched write benchmark,
live space accounting, or physical media traffic.

| Artifact | SHA-256 |
| --- | --- |
| CLI | `912d7cba8f7bad18dbd42823ff5544efbe944f762957f8f8836e85562e5f008d` |
| Timing summary | `0ada7e08233c2789e03610933794a4f43fd191298e65aa7f399e8b93fd4a55ec` |
| Integrity and trace summary | `a518ff5583b0b42ca289dc44fcc8ea7899abf6efbc97430134ba3ce201fca05c` |

## Gather adjacent allocations in a sealed pack

Candidate `tidefs/tidefs@086964f71` (`experiment/named-pack-gather`)
reads a bounded physical run from one sealed inode, then checks each
whole allocation against its selected digest before copying any result.
Gapped, overlapping, and mixed-pack selections keep the ordinary read
path. No placement, journal, or recovery format changes.

Use the candidate runner with the control build from
`tidefs/tidefs@276fb1da2`. In an isolated Linux guest with ublk, OpenZFS,
and ext4 fs-verity, run:

```sh
pack-ranges.py CANDIDATE CANDIDATE_SHA256 NEW_SCRATCH \
  --control CONTROL --control-sha256 CONTROL_SHA256 --zvol-id ZVOL_ID
```

Both TideFS arms use independently authenticated 4 KiB allocations in
one 256 KiB pack. On Linux `7.0.0-44-generic`, six rotated trials per arm
used 4,096 warm direct reads per size per trial. All 147,456 reads
returned exact bytes. OpenZFS used a 4 KiB zvol with checksums enabled.

| Arm | 4 KiB median IOPS / p95 | 64 KiB median IOPS / p95 |
| --- | ---: | ---: |
| Separate page reads | 2,767 / 0.568 ms | 1,028 / 1.184 ms |
| Gathered page reads | 2,804 / 0.527 ms | 1,937 / 0.663 ms |
| OpenZFS zvol | 4,600 / 0.349 ms | 3,982 / 0.353 ms |

Separate `range-pages` and `range-gather` live-owner cases traced the
same 4 KiB request at one pack read of 4 KiB in both arms. The 64 KiB
request used sixteen pack reads in the control and one in the candidate,
with no change in bytes requested. Both cases cut the guest with the
original ublk descriptor open, recovered the exact live and snapshot
images, and refused the stale instance after boot.

The 64 KiB improvement did not reach zvol parity. Reference variation
exceeded 5% at both sizes; one gathered 4 KiB trial reached 5.658 ms p95
and remains in the summary. These are warm guest results, not physical
media or competitive performance qualification. No runtime was merged.

| Artifact | SHA-256 |
| --- | --- |
| Control CLI | `af0f45edf78f706a70b09c975a41dc74f8b07d4ff286515857899c2f5fd4bff3` |
| Candidate CLI | `f1074ff8b7c313833d593ea5fda87ae46e4816b807807b9add85eb25a036cd7d` |
| Timing console | `424e1cc99b6d55a429d843428e1ca535bd74964cff1671f407730ede6ec19b08` |
| Separate-page trace and recovery | `da43afd69933450a8b694a4fd82906748ca62e3cfa3dcb265106dd0421d4b927` |
| Gathered trace and recovery | `7b901e602bf213ac37849cb0958e5eb4699ed9b7020ca28869f4db1aa55141c4` |
| Store digest test | `58d299ad3ef95a74c0552f809c7d57bc6c2d190bc6a178e188ba40f17e64eba5` |
| Pool Runtime tests (175 passed, 2 ignored) | `5453e377ea6d5f3da5c4c7264c4c8b9014034dd42117b7db42a5a3492f996659` |
| Rocq assumption audit | `5839f11a3e6b25e9c4da95dda3be73fc3c8d3ece2b29caedacae91f4a259fa82` |

## Compare adjacent allocation and receipt reads

The standalone experiment at `tidefs/tidefs@e2136a796` reads a published
allocation and its adjacent receipt in one positioned call. It verifies
each complete record against its independently selected location and
checks both the receipt and allocation digest before returning data.
The final candidate did not repeat the map walk when the allocations
were too fragmented for the two-allocation path.

Linux `7.0.0-44-generic` traces showed the following member call counts.
Requested bytes were unchanged for each matched shape.

| Layout and request | Control calls | Candidate calls | Requested bytes |
| --- | ---: | ---: | ---: |
| Separate 4 KiB allocations, 4 KiB read | 8 | 6 | 15,615 |
| Packed 64 KiB allocations, 4 KiB read | 7 | 5 | 68,415 |
| Separate 4 KiB allocations, 128 KiB read | 101 | 101 | 164,818 |
| Packed 64 KiB allocations, 128 KiB read | 10 | 6 | 134,668 |

Both builds refused damaged allocations and returned exact bytes after
restoration and reopen. The candidate also refused damage to a selected
receipt on the live device, and a damaged map on populated and sparse
reads. Hole read counts stayed unchanged.

Six rotated orders completed 294,912 exact timed reads. Both TideFS
builds read the same packed volume. The reference exceeded the 5% noise
allowance at both sizes. Fewer member calls did not produce a meaningful
timing gain, and the runtime change did not land.

| Arm | 4 KiB median IOPS / p95 | 128 KiB median IOPS / p95 |
| --- | ---: | ---: |
| Unchanged reader | 2,722 / 0.436 ms | 1,471 / 0.714 ms |
| Combined reads | 2,718 / 0.440 ms | 1,479 / 0.713 ms |
| OpenZFS zvol | 12,385 / 0.094 ms | 6,492 / 0.141 ms |

| Artifact | SHA-256 |
| --- | --- |
| Control CLI | `17cce038fa68fe8857607d44c1eff49649b003d4e77639fc9aa08a73fb294aa5` |
| Candidate CLI | `93aef44435c072c4dca65eaa837fd706b20d5b3ece0c5a8c80a976c1f72c4c7c` |
| Matched timing | `e988a8c8cb91fb445b001738ca8081f6df5f873ac2dfa833995d58280919e3a3` |
| Control trace | `fff554fb2400633a08a65dc6a3f1db67240f3fc71eee31f1c38119257648c9cc` |
| Candidate trace | `a052df83954068bcc4f290cccdebd53ff339b0ca2cd2d4a38de4fd2964365a41` |

## Attribute warm read work

On isolated Linux ublk QA, use this diagnostic with `bpftrace`, `nm`, and an
unstripped CLI built from the revision you want to inspect. Use a fresh
scratch directory on ext4. The example uses the profiled build and its digest.

```sh
TIDEFS_TEST_ISOLATED_UBLK=1 unshare --mount --propagation private \
  python3 -I -B -u validation/standalone-zvol-read/profile.py \
  /absolute/path/to/tidefsctl \
  d26a0d909228493401d2873e1fd5b51ae695ed944f1f6297170cd4b1c846eb41 \
  /absolute/path/to/new-profile-directory
```

The runner reattaches the same volume before each of three arms: untraced,
profiled, and untraced again. It checks every 4 KiB reply and records the
observed function calls and preads. Phase timings include the 128 warm-up
reads and overlap. For example, preparation includes map lookup, leaf read,
and plan selection. The difference between client syscall time and backend
time also includes scheduling and instrumentation; it is not ublk cost alone.

On `tidefs/tidefs@0b91a838c`, two Linux `7.0.0-44-generic` runs with
`bpftrace` 0.20.2 each checked 8,192 replies per arm. Every profiled request
entered the backend, map, leaf, plan, and large raw-record reader once. It
entered the raw verifier seven times and issued eight member preads totaling
68,908 bytes. Both profiled runs counted nine backing loop reads including
warm-up. Mean profiled client times were 11.15 and 17.33 ms. The shared
guest recorded 32–33% steal during profiling, and the untraced controls
varied widely. Use the call counts to locate work, not the times to rank
bottlenecks or qualify a cache policy.

### Attribute reads from a base volume and its clone

Run `shared-profile.py` with the same CLI, digest, scratch arguments and
isolation requirements. Pass `--no-udev` if the guest uses devtmpfs without
udev. For each reader count the runner reopens the seeded volumes for an
untraced run, a traced run and another untraced run. It matches the client
and backend call counts, including warm-up, and separates the `pread64`
calls and record checks by the enclosing map or payload phase. The owner
slow-path probe counts only contended mutex calls inside the Pool lock
helper during a read. It does not measure lock hold time.

Two traces of `tidefs/tidefs@716025fa1` on Linux `7.0.0-44-generic` with
`bpftrace` 0.20.2 each checked 1,152 requests with one reader and 2,304
with two. Each 4 KiB reply incurred four map preads for about 2.2 KiB and
three payload preads for about 64 KiB. The record verifier ran four times
in the map phase and twice in the payload phase. There were two Pool lock
acquisitions per request. With one reader none took the mutex slow path;
with two readers, 100 and 102 of 4,608 acquisitions did so.

In both traces the payload phase took more time than the map phase or
lock acquisition. These instrumented times overlap and include scheduling
and probe overhead. The counts make the authenticated payload path a
better next target than changing the lock for this workload; they do not
justify skipping any verification or predict a throughput gain.

| Artifact | SHA-256 |
| --- | --- |
| CLI | `df5540574950b6b33d3b79739c5b9109feca6ba39ddc3f85b6899c4399077846` |
| First trace log | `f7a5041748d210e77b9d445faa475a974bb0d1ac6a0a8b060c46dd15223e825d` |
| Second trace log | `85efc015d16316516b3cf11f50a443a7295d9ff36fcd261cc927a1a123673cb6` |

### Compare one vectored allocation read

The experiment at `tidefs/tidefs@d081c475a` reads the indexed header and
tail of a detached allocation together, without changing the verifier or
the placement receipt read. The control was `tidefs/tidefs@4e6f46c64`.
On Linux `7.0.0-44-generic`, the payload phase went from three scalar
preads to one scalar pread and one vectored pread per request. Total bytes,
four map preads and six record verification calls were unchanged.

Both builds rejected live damage to the clone's record header, payload
outside the reply, footer, trailer and placement receipt. A refused
read left the caller's buffer unchanged and the base volume stayed
readable. Restoring each byte recovered the clone on the same attachment;
both working sets matched after reattach.

Three trials rotated zvol, control and candidate, with each arm leading
once. Both TideFS builds used the same named member. Each reader warmed
its 512 KiB working set and checked 8,192 direct 4 KiB reads per trial. All 221,184 timed reads matched across the three arms.
The guest had four vCPUs and 4 GiB RAM. OpenZFS used 2.2.2 userspace and
the 2.4.1 kernel module. Median IOPS and p95:

| Arm | One reader | Two readers |
| --- | ---: | ---: |
| Control | 1,730 / 0.846 ms | 3,195 / 0.917 ms |
| Vectored read | 1,698 / 0.882 ms | 3,054 / 0.951 ms |
| OpenZFS zvol | 4,536 / 0.358 ms | 9,277 / 0.359 ms |

The largest deviation from a median was 29.3%, above the 5% gate. These
timings do not establish a regression or gain. The runtime change remains
on the experiment branch. It does not reduce bytes or digest work.

| Artifact | SHA-256 |
| --- | --- |
| Control CLI | `8f1b9179ef0f1548ef085818ca8af82395dc0994e9f044d4c5fad7adad8adf44` |
| Candidate CLI | `ca92c1397905ebf0419ea4abfcc1ad6669ed4fbe5b45aedf8879c5250843b71f` |
| Control trace log | `52ba4f4750a5db28a00d136e3b816cb6425f4bed7e96918868d7f94756e0b85a` |
| Candidate trace log | `a402ae625df94323c20a022f801e7a29051588489fc40b36af3580013eeb2315` |
| Damage log | `2758bc8d05f099fb9a2658ab2ff124849fb2a9a6668a8cdf3159dc389dbb72de` |
| Timed comparison log | `ab43389e11214b6acacbee91cb8106446915242cb6f8e4de63bc0fe33dc49f3a` |

## Compare populated and sparse regions

Add `--sparse-control` to the comparison command to use one named TideFS
volume without a zvol. The runner seeds the first 512 KiB, then rotates
among three 512 KiB regions: the populated data, the hole in the rest of
its 1 MiB map leaf, and the hole at the start of the next, absent leaf.
It reattaches and warms only the selected region before each timed batch.
Add `--trace-named` for a separate count of member reads at three offsets
per region, without timing.

On Linux `7.0.0-44-generic`, using the same `tidefs/tidefs@0b91a838c` CLI
as the profile, both diagnostic modes returned exact bytes or zeros. Each
timed batch checked 8,192 replies.

| Region | Member reads per 4 KiB | Member bytes per 4 KiB | Median IOPS | Median p95 |
| --- | ---: | ---: | ---: | ---: |
| Populated | 8 | 68,908 | 1,418 | 1.132 ms |
| Hole in mapped leaf | 4 | 2,162 | 3,020 | 0.950 ms |
| Hole with no leaf | 2 | 827 | 3,207 | 0.978 ms |

The mapped hole removes the data allocation and its receipt work. The
absent leaf removes another metadata and receipt pair, but still reads the
map and its receipt. The absent-leaf arm saw no backing loop reads, including
warm-up. Timings exceeded the 5% noise allowance in every region, so the
medians do not establish the size of either latency difference or the cost
of ublk alone.

The sparse trace also checks map corruption. It locates the shared map
record in the disposable member, damages its child reference, and requires
all three reads to fail without writing a reply. After restoration, the
same export must return the expected data and zeros. The point lookup build
`tidefs/tidefs@1892f56d3` passed this check and kept the same member read
counts as the control. No latency gain was measured for this change.

## Compare durable overwrites on a shared owner

From the same isolated root mount namespace used for `shared.py`, run:

```sh
python3 validation/standalone-zvol-read/writes.py \
  "$cli" "$cli_sha256" "$empty_ext4_workdir" "$zvol_id" strict
```

Run again in another empty directory with `writeback`. Use an isolated
`/run/tidefs`, keep other I/O off the test devices, and provide matching
OpenZFS userspace and kernel support. The runner creates and removes only
its own unique pools, zvols and loop members. It never uses an existing
pool. Existing idle ublk devices must remain unchanged.

Each profile runs four alternating pairs on fresh 256 MiB singleton loop
members. Both sides seed the same two blocks on sparse 8 MiB volumes.
The timed phase does one aligned direct 4 KiB in-place overwrite and one
successful `fsync` per operation; timing excludes import and readback.
OpenZFS uses `ashift=12`, 4 KiB zvol blocks, `sync=standard`, checksums on,
and no deduplication or compression. TideFS uses the installed named
attachment of a real FUSE owner. Exact readback checks the initial image
on the live device and the final image after clean withdrawal and fresh
attachment, including the updated block, untouched guard, and all holes.
The runner reports the overwrite batch both alone and with all work
through detach and export. It does not insert a live read between the
last sync and withdrawal. `--split` counts lower I/O for both intervals.

| Profile | TideFS IOPS / p95 | OpenZFS IOPS / p95 |
| --- | ---: | ---: |
| Strict | 571 / 1.99 ms | 1,698 / 0.64 ms |
| Writeback | 546 / 2.06 ms | 1,564 / 0.67 ms |

Linux `7.0.0-44-generic`, OpenZFS kernel `2.4.1-1ubuntu5.1`, userspace
`2.4.1-1`, and the ordinary TideFS CLI from the `e6dfb2557` validation
build (`4bff495ab23971a30ae70a16e8bd571526721cd3381a32d75b4fcf2c448ee660`).
The maximum single-arm deviation was 16.61%, above 5%. The measured gap
is not parity; use tighter runs before reporting smaller changes. This
is not a contended, near-full, or power-loss benchmark. Raw samples and
whole-volume checks are in evidence
`e24dbbd8a9b0ff49dfac613a682da18c7ee8bf164602dc666116d32ebf35a129`.

### Where the caller waits

Append `--split` to the command above for both profiles. The extra clock
read follows `pwrite` and precedes `fsync`. Subtract each `pwrite_ns`
sample from its paired `latency_ns` before summarizing. `member_io` counts
loop-device completions and bytes across the timed batch, before readback.
It includes concurrent background work, excludes later drain and cannot
identify individual persistence barriers or physical device traffic.

**Before the two-barrier publisher**, 97.4–98.0% of the extra time per
operation fell between write return and sync return. This is the difference
in mean sync times divided by the difference in mean total times within
each of eight matched pairs, not a subtraction of percentiles.

Installed `86ef45722`, same kernel, OpenZFS versions and setup as above,
four alternating pairs per profile, 192 operations per arm. Each cell below
lists one metric across the four runs. Phase times are means per run.

| Profile and carrier | IOPS | p95 (ms) | Write (µs) | Sync (µs) |
| --- | --- | --- | --- | --- |
| Strict ublk | 181, 180, 170, 177 | 5.92, 6.23, 6.58, 6.41 | 178, 180, 192, 173 | 5333, 5377, 5677, 5477 |
| Strict zvol | 522, 496, 504, 488 | 2.04, 2.12, 2.14, 2.20 | 89, 93, 112, 98 | 1822, 1918, 1867, 1947 |
| Writeback ublk | 165, 171, 170, 168 | 6.67, 6.38, 6.51, 6.80 | 208, 178, 183, 185 | 5830, 5644, 5693, 5751 |
| Writeback zvol | 456, 505, 478, 484 | 2.42, 2.14, 2.27, 2.17 | 109, 98, 106, 102 | 2079, 1877, 1980, 1960 |

Median throughput ratios were 0.357 and 0.352. Median p95 ratios were
2.97 for both. Every ublk batch recorded 576 member flushes, 5,120 KiB
read and 4,708 KiB written. Every zvol batch recorded 192 flushes, zero
reads and 1,536 KiB written. The timing window does not price all work
deferred by either system.

Strict without `--split` also missed parity (168 vs 490 median IOPS,
6.88 vs 2.30 ms p95). Maximum p95 deviations reached 8.96% with the
split and 46.79% without. Do not compare absolute times across hosts or
infer small gains. Every complete run verified all 8 MiB after reopen.
An initial run stopped before TideFS timing on a busy loop member. On
hosts with a udev control socket the runner now waits for device setup
before Pool creation, outside the measured interval.

| SHA-256 | Artifact |
| --- | --- |
| `36aabbc5383ae84b9a37012bedb6ed06f225b808ebc389b083cc90eb4e517d1c` | Installed CLI |
| `6de6f387e44b0929c790d5393809600adb818af5c52d20c0677ea1f34350524b` | Strict split |
| `1c0a0f5b51ea8168673e644c3b634b4be59f4679444f1b6d2fb1c4e4e829c721` | Writeback split |
| `be185bcc617571e1036c40d2640909d4d4800d6f66a89e8ffa7d3960e4a88748` | Strict unsplit |

### Repeat with two barriers

The installed `47f11c544` build includes `8c39c6c74`. In the [same
comparison](#where-the-caller-waits) on the same guest, each TideFS batch
now recorded 384 loop flushes and 960 writes instead of 576 and 1,248.
Read and write bytes were unchanged on both sides. The matched zvol still
recorded 192 flushes. The two builds ran separately, not interleaved.

| Profile and carrier | IOPS | p95 (ms) | Write (µs) | Sync (µs) |
| --- | --- | --- | --- | --- |
| Strict ublk | 245, 249, 238, 242 | 4.43, 4.27, 4.65, 4.76 | 159, 155, 160, 166 | 3920, 3848, 4044, 3967 |
| Strict zvol | 555, 503, 500, 527 | 1.91, 2.25, 2.32, 2.05 | 81, 97, 89, 88 | 1717, 1886, 1903, 1804 |
| Writeback ublk | 245, 236, 251, 252 | 4.88, 4.79, 4.30, 4.27 | 156, 162, 150, 154 | 3925, 4068, 3823, 3809 |
| Writeback zvol | 493, 499, 499, 513 | 2.30, 2.31, 2.34, 2.20 | 103, 89, 95, 84 | 1921, 1909, 1903, 1859 |

Strict medians were 243 vs 515 IOPS and 4.54 vs 2.15 ms p95 (0.472×
throughput, 2.11× latency). Writeback reached 248 vs 499 IOPS and
4.54 vs 2.31 ms (0.497×, 1.97×). The sync interval still accounted for
96.5–97.4% of the paired gap. Even the shortest TideFS mean sync time
exceeded the longest zvol mean **total** time across the eight pairs.
Optimizing only the write call cannot close that gap at unchanged sync cost.

Strict without the split reached 246 vs 520 IOPS and 4.36 vs 2.15 ms
p95. All 24 arms verified the full volume after reopen. Maximum p95
deviation reached 11.07%. This does not qualify parity, isolate the effect
of one commit or test crash recovery.

| SHA-256 | Artifact |
| --- | --- |
| `eb7d8e2ab38fa27f0477146233f3b51b99da7bf739e560b463ba72f73f1d9a66` | Installed CLI |
| `b6cfe852b429ca56bb35e141c719dafaacd27598fdbf99e13751600dd9af15c8` | Strict split |
| `d9b40cef74b7390afc7805bfbda6950202b368e037e654ad2c80049c9aff46e2` | Writeback split |
| `2357114f057006f1cba3d70d026579a4e9d2d287f2b8bf3f5d21900f64ce1c9a` | Strict unsplit |

### Repeat after funded named-volume refill

Built `89b8c5377` on Linux 7.0.0-44 on the same guest as OpenZFS 2.4.1.
Repeat `writes.py … strict --split` and `writes.py … writeback --split`
using fresh 256 MiB ext4-backed loop members. Each trial used one direct
4 KiB overwrite of the same block followed by `fsync`, 192 times. Alternate
the two systems across four pairs per profile. Locate the exported reference
pool by its exact scratch loop member. Every arm verified all 8 MiB,
including the last block and unwritten holes, after export and reattach.

| Profile and carrier | IOPS across four runs (median) | p95 ms across four runs (median) |
| --- | --- | --- |
| Strict ublk | 594, 654, 651, 663 (**652**) | 2.054, 1.761, 1.799, 1.725 (**1.780**) |
| Strict zvol | 1,417, 1,482, 1,475, 1,602 (**1,478**) | 0.885, 0.812, 0.834, 0.673 (**0.823**) |
| Writeback ublk | 663, 669, 656, 675 (**666**) | 1.689, 1.636, 1.657, 1.635 (**1.647**) |
| Writeback zvol | 1,604, 1,578, 1,693, 1,575 (**1,591**) | 0.722, 0.678, 0.636, 0.681 (**0.679**) |

Across the eight pairs, 95.4–96.1% of the excess mean time fell after
`pwrite` and before `fsync` returned. Each TideFS batch completed 384
member flushes and wrote 4,820,992 bytes, versus 192 and 1,572,864 for
OpenZFS. These are loop counters, not physical drive traffic. Run-to-run
noise exceeded 5% in some arms. These measurements establish a large miss,
not a small difference or a power-loss qualification.

A separate traced trial removed a stop-header read immediately before
the first barrier. In all 13 sampled publications, the later exact
stop read and both barriers remained. When the test corrupted the returned
post-barrier stop bytes, `fsync` returned `EIO` before either normal selector
advanced in both profiles. After killing the owner, fresh read-only import
returned the exact predecessor and FUSE guard without changing the member.
The private trial reached 617 IOPS / 1.862 ms in Strict and 671 / 1.675 ms
in Writeback against 1,444 / 0.797 ms and 1,584 / 0.721 ms. Do not select
that patch for speed. It changed neither loop writes nor durability work.

| SHA-256 | Artifact |
| --- | --- |
| `ba5ec1d695b394ffe025b36be2a97c33c6a5ff6562f69cfb5c7e5fe826ffdf49` | Installed control CLI |
| `9ed42714df8f8d38a391c8df581561fad6672a713eb07ce5dd883858bef793d4` | Private stop-read trial CLI |
| `1cfc933ab4add041502d42de97d20165e6a54709041994409c11d42cd0ed9429` | Scripts, per-run samples, traces, and fault logs |

### Repeat on `05fb3e847f`

VM 104, Linux `7.0.0-44-generic`, OpenZFS kernel `2.4.1-1ubuntu5.1`.
Four alternating 192-operation pairs per profile used the same sparse
8 MiB volume and fresh ext4-backed 256 MiB loop members. The runner used
`--split` and `zpool import -d <exact-member>` instead of scanning a
symlink directory. All arms matched the entire expected image on clean
reopen. This was not a crash or sustained refill test.

| Profile and carrier | IOPS across four runs (median) | p95 ms across four runs (median) |
| --- | --- | --- |
| Strict ublk | 669, 669, 622, 625 (**647**) | 1.556, 1.555, 1.691, 1.705 (**1.623**) |
| Strict zvol | 3,266, 3,510, 3,344, 3,015 (**3,305**) | 0.331, 0.340, 0.330, 0.350 (**0.335**) |
| Writeback ublk | 655, 658, 622, 663 (**656**) | 1.670, 1.621, 1.690, 1.609 (**1.646**) |
| Writeback zvol | 3,338, 2,958, 3,000, 3,763 (**3,169**) | 0.326, 0.359, 0.357, 0.291 (**0.342**) |

Across eight pairs, 88.1–88.7% of the excess mean time fell between
`pwrite` return and `fsync` return. A TideFS batch issued 960 writes and
384 flushes and wrote 4,820,992 bytes. A zvol batch issued 384 writes and
192 flushes and wrote 1,572,864 bytes. These are loop completions, not
physical drive traffic. Run variation exceeded 5% in some arms. TideFS
used `opt-level=0` for LocalObjectStore, PoolRuntime, and LocalFilesystem
so the build would fit on the guest. The split locates the gap; it does
not establish optimized release speed or qualify small changes.

| SHA-256 | VM 104 artifact |
| --- | --- |
| `9ec979d1634517e950fa39b4602fedf5d4a184bb3b0b049fe2ce9588301d6090` | CLI |
| `a6ff637d2395a77bbcfd01e5c0f5764d78b43c9612e73fd189f5c470995fdef9` | `mounted-refill-working/public-delay-05fb3e847f-matched.log` |
| `b73fbbae6aa29483222035804047b00eeaec012700d5d222de7e380dc62e0d10` | `shared-prefix-match/writes-head-device.py` |

### Repeat with optimized storage crates on `f33af3c099`

VM 104, Linux `7.0.0-44-generic`, OpenZFS userspace `2.4.1-1` and
kernel `2.4.1-1ubuntu5.1`. The same fixture used `--split` and imported
OpenZFS by the exact scratch loop member. It ran four alternating pairs
per profile, with 192 direct 4 KiB overwrites and one successful `fsync`
per overwrite. Every arm reopened the complete 8 MiB volume byte-exact.
This was a clean export and fresh attachment, not a crash or refill test.

Each build used the same `f33af3c099` userspace sources. The first used
`opt-level=0` for LocalObjectStore, PoolRuntime, and LocalFilesystem;
the next optimized just LocalObjectStore at level 2; the last used
level 2 for all three. Codegen-unit and linker overrides kept these
builds within VM memory. None is the default installed binary. The
builds ran in separate batches, each with its own alternating reference.

| Storage optimization | Profile | TideFS IOPS / p95 | OpenZFS IOPS / p95 |
| --- | --- | ---: | ---: |
| None in the three crates | Strict | 626 / 1.690 ms | 3,067 / 0.345 ms |
| None in the three crates | Writeback | 621 / 1.693 ms | 3,072 / 0.346 ms |
| Store only | Strict | 1,005 / 1.048 ms | 3,134 / 0.347 ms |
| Store only | Writeback | 998 / 1.052 ms | 3,090 / 0.350 ms |
| All three | Strict | 1,127 / 1.067 ms | 3,187 / 0.341 ms |
| All three | Writeback | 1,093 / 0.989 ms | 3,117 / 0.344 ms |

All three TideFS builds issued 960 loop writes and 384 loop flushes and
wrote 4,820,992 bytes per batch. OpenZFS issued 384 writes and 192
flushes and wrote 1,572,864 bytes. Those are loop completions, not
physical drive traffic. Only the first set kept every arm within 5%
of its median. The comparisons identify a large remaining gap; they
are not a release-speed qualification or a verdict on small differences.

In separate 24-operation traces of the unoptimized build, the owner
issued 22 positioned reads, four positioned writes and two `fdatasync`s
on the member descriptor per overwrite. The two syncs together took
451 µs (Strict) and 504 µs (Writeback) per operation on average; together
the positioned calls took about 41 µs. A separate instrumented build
placed the prepublication batch plan and append at 277–281 µs median
and the post-barrier prefix check at 82–84 µs. These timings apply to
the unoptimized diagnostic only. They explain why removing a small
read is not a credible route to parity; they do not justify skipping
readback or either barrier. The candidate must reduce the work required
for one acknowledged overwrite, including any fold and drain it defers.

| SHA-256 | VM 104 artifact in `mounted-refill-working/named-durability` |
| --- | --- |
| `488f6f6b2973f9253af6a7a6d39aa89f2db758a71dffaeb02b1a1c34867e8d25` | `head.log` |
| `968ac7c210b3d3676aed2bf3ecbee185620f7faad4fdb7342e129cea0241932a` | `store-opt.log` |
| `6030b4865e054f4db6d99aae0360f459988f52f4d4999985c5fad65cba9a0e80` | `storage-opt.log` |
| `0f44f4637c274daf5ec561c173ce7d5f4d02a9cfa5514a9a8ea152611540aac5` | Member trace archive |
| `6743fa22179490499b7de93abf3135d1d9957f56fa96f90c68c22afe9c49d35c` | Instrumented phase archive |

### Charge drain and export on `220dd99e46`

On VM 104, Linux `7.0.0-44-generic`, OpenZFS userspace `2.4.1-1`,
and kernel module `2.4.1-1ubuntu5.1`, both profiles completed four
alternating 192-overwrite pairs using the same build settings as the
optimized-storage-crates run above. Every fresh attachment verified the
same 8 MiB final image. This is orderly recovery, not a cut test.

| Profile and carrier | Batch median IOPS / p95 | Median IOPS through export | Median drain and export |
| --- | ---: | ---: | ---: |
| Strict ublk | 1,067 / 1.028 ms | 278 | 510.0 ms |
| Strict zvol | 3,220 / 0.351 ms | 2,166 | 29.0 ms |
| Writeback ublk | 1,100 / 1.007 ms | 278 | 516.4 ms |
| Writeback zvol | 3,406 / 0.329 ms | 2,244 | 28.3 ms |

Each TideFS batch issued 384 member flushes and wrote 4,820,992 bytes,
versus 192 flushes and 1,572,864 bytes for zvol. With export included,
TideFS issued 393 flushes and wrote 4,845,568 bytes; zvol issued 200
flushes and wrote about 3.01 MB. These are loop completions. The roughly
half-second TideFS withdrawal is an observed interval including control
operations, not a measurement of storage fold time alone. Its impact on
throughput is specific to this short batch. Variation exceeded 5% in both
reference profiles and in the TideFS Writeback p95. This run does not
qualify parity or small changes.

| Artifact | SHA-256 |
| --- | --- |
| CLI | `7c52e2290a85edf699ba8602659f044e9bcbfc25b40f5fdea1dd6c2f0ae95ba0` |
| Strict log | `e9042f17a4cb588b2e144ffba4ff06b39aceeda3134f3a346e711c52c7b0da07` |
| Writeback log | `0441577c3b98ad92176f80c602ced3412021cc00ed9bfcb2057d13cefd5e9447` |

### Repeat after retained-volume refill

Built `294c7473f3` with the same storage optimization level 2 and
single-threaded linker as the [optimized repeat](#repeat-with-optimized-storage-crates-on-f33af3c099).
On Linux `7.0.0-44-generic`, OpenZFS userspace `2.4.1-1` and kernel
`2.4.1-1ubuntu5.1`, ran four alternating pairs per mounted profile on
fresh ext4-backed loop members. Each arm synced 192 direct 4 KiB
overwrites and verified all 8 MiB after reopening on a fresh attachment.
The two profiles and both carriers returned identical bytes.

| Profile | TideFS IOPS / p95 | OpenZFS IOPS / p95 | IOPS through export, TideFS / OpenZFS |
| --- | ---: | ---: | ---: |
| Strict | 664 / 1.674 ms | 1,453 / 0.787 ms | 489 / 1,189 |
| Writeback | 702 / 1.604 ms | 1,653 / 0.646 ms | 509 / 1,302 |

Every TideFS batch issued 960 loop writes and 384 loop flushes, writing
4,820,992 bytes. Each reference batch issued 384 loop writes and 192
flushes, writing 1,572,864 bytes. Median TideFS withdrawal was about
103–105 ms, versus 31 ms for OpenZFS. The two sides within this run used
the same backing; the earlier tmpfs-backed repeats are not a paired
comparison with these timings. Both reference profiles and TideFS
Writeback exceeded the 5% noise limit. This shows a substantial remaining
gap, not a release-speed qualification, physical cut, or small regression.

| Artifact | SHA-256 |
| --- | --- |
| CLI | `8b8948e329504467bb9439032d95e2f789cc826ddbe116c89d3a2cf3a02ef08a` |
| Strict log | `3c4e6b2e93772e38656b1a21b5906c5fec4c23fb28032d94dcfd17f4754a51d2` |
| Writeback log | `a0b0200ba328792c57fdadf0c54f79bfa9125e7cc470545ee86077438f94b434` |

### Repeat with the bounded discard relocation

On the same Linux and OpenZFS stack, applied the discard fix to `82c59b9a29`
and repeated the four alternating pairs per profile with the same storage
optimization and link settings. This measures ordinary durable overwrite,
not the cost of the near-full discard. Every arm verified all 8 MiB after
fresh attachment.

| Profile | TideFS IOPS / p95 | OpenZFS IOPS / p95 | IOPS through export, TideFS / OpenZFS |
| --- | ---: | ---: | ---: |
| Strict | 679 / 1.619 ms | 1,589 / 0.720 ms | 491 / 1,272 |
| Writeback | 723 / 1.527 ms | 1,725 / 0.624 ms | 524 / 1,363 |

Member write and flush counts were unchanged from the previous repeat on
both carriers. Ordinary TideFS throughput and p95 showed no clear
regression from that repeat. Variation exceeded 5% in some arms, so do not
infer a small improvement. The comparison still misses the required
throughput and latency in both profiles.

| Artifact | SHA-256 |
| --- | --- |
| CLI | `3a1fa2193c852c4445a4be1775ce714e351afef359025d8307f4782758fc0a58` |
| Strict log | `6b586a95e36ba9b412e1d7b63c3a0e3806c50dfed9ea27f8c75c7069d232f308` |
| Writeback log | `3bc5bcf72d3dd98370a6bff3f81335841dfd8c02aa2eb81f3441dd50bd9f3d83` |

### Wake the attach client reader

The live owner used to join the attach socket reader after the block
carrier had already closed. The reader might still be waiting on its
200 ms timeout. The owner now marks the monitor cancelled and wakes only
the read half of that connection before joining. The same socket's write
half delivers the terminal `block attach` reply. Peer loss while the
carrier is serving still requests kernel safe stop.

On VM 104 (Linux `7.0.0-44-generic`), compare `5cc6285f0b` with only the
live-owner change, using the same optimized CLI settings as above. Each
of three alternating pairs used a fresh 256 MiB loop member, an ordinary
FUSE owner, and an 8 MiB ublk volume. Each arm checked busy detach with a
Linux opener and made three timed repeat detaches after a synced 4 KiB
overwrite. A separate row killed the attach client with the block device
still open, wrote and synced on the same disk, then closed the opener. It
required automatic retirement and verified every byte on fresh attachment.
All six arms passed; successful detaches also returned a clean terminal
attach reply and removed the ublk device.

| Build | Median repeat detach in each arm (ms) |
| --- | ---: |
| Stock | 386.4; 386.0; 389.2 |
| Read-side wake | 221.3; 219.6; 214.9 |

Detach plus export and process exit still takes hundreds of milliseconds
on this guest. The repeat write rows issued five lower flushes through
withdrawal in both builds. This is a teardown comparison, not a second
OpenZFS bracket, a cut, or a qualification of durable overwrite speed.

CLI SHA-256 (stock): `e180a7dd969122fd20d1f31fc7321f482baa6d6d05ad98cd169cd82693bd8b9b`.
CLI SHA-256 (candidate): `25dae2ee702cbf87b29dab43d75f21741c2ed96ef10a3a6f0b441da942ca76f2`.
Paired log SHA-256: `95157da5b287ffb1533749da1ae522baf9a00f516bb7cf6d0c24862168a11358`.

### Wake the serving queue

On VM 104 (Linux `7.0.0-44-generic`), a trace of repeat detach after a
synced overwrite showed two empty 100 ms queue waits: one before the queue
noticed the detach request and one after it had reaped the last tag while
`TRY_STOP_DEV` was returning. The separate control command completed in
12–15 ms in those repeats. Neither timeout moved file data.

Compare the optimized `a691cebeee` CLI with only the queue wake change.
Use a fresh 256 MiB loop member, an ordinary FUSE owner and an 8 MiB named
ublk volume per arm. In each profile run stock, candidate, candidate, stock,
stock, candidate. On each member first verify busy refusal with an open
Linux descriptor. Use three timed detaches after reopening, reading the
whole volume, rewriting 4 KiB and syncing it. Separately kill the attach
client with a descriptor held open, write and sync on the same disk
sequence, close the descriptor and require automatic retirement. On
reopen compare the whole volume, including holes, and the synced FUSE
guard. All 12 arms passed. Timings below exclude `strace`.

| Profile | Detach median, stock → wake | Detach through Pool export and owner exit, stock → wake |
| --- | ---: | ---: |
| Strict | 218.6 → 38.6 ms | 343.9 → 146.2 ms |
| Writeback | 219.8 → 36.6 ms | 342.8 → 143.4 ms |

Each median has nine repeat rows per build and profile. All 36 repeat rows
issued five lower-member flushes through export. The change does not alter
write acknowledgement, eliminate the final flush, or qualify durable
write throughput or crash recovery.

| Artifact | SHA-256 |
| --- | --- |
| Stock CLI | `a7f90279456baa1c6459b0e1b2d9a339172195d94e318ec512859e35eef70cb0` |
| Wake CLI | `3fd548f4c4ab1558a533bb7d206ec68f1d3f5a55f89623623f71eeb6ad7e77d8` |
| Paired log | `70d55ffbfb4038ecb741914d887dbb5a414c00b085ba4b597122fa150ac17448` |

### Standalone Pool export wakes the serving queue

On VM 104 (Linux 7.0.0-44), three alternating pairs each ran three
exports on a fresh 256 MiB loop member with an ordinary standalone
ublk owner. Before each export, an opener held the Linux device: the
command refused, the same disk sequence stayed live, and the original
file descriptor read the previous page and synced a new one. After the
opener closed, export ran the final backend flush and the owner exited.
The next attachment checked all 8 MiB, including the guard and holes.
All 18 timed rows and all six final reopens passed.

| Median of nine rows per build | Stock | Queue wake |
| --- | ---: | ---: |
| Busy export refusal | 196.2 ms | 16.8 ms |
| Clean `pool export` | 225.5 ms | 75.6 ms |
| Export through owner exit | 228.3 ms | 104.8 ms |

Both builds recorded two lower-member flushes from the end of the last
client fsync through each export. Both used the same reduced optimization
settings for the three storage crates. This isolates export on this
carrier, not write throughput, OpenZFS parity, or a power cut.

Run `export-wake.py CLI SCRATCH` as root in a private mount namespace
with a private `/run/tidefs` on the test VM. `SCRATCH` must be empty.
The fixture creates a disposable loop device. Do not run it in a
namespace serving other ublk test devices.

| Artifact | SHA-256 |
| --- | --- |
| Stock CLI | `c36d77c746bf3f483e0f078846ceb737757a5879f31eac520fae1bd2a937dd61` |
| Wake CLI | `0d3b1085c8ea5b8ac664947c65f85b0bf7f6abcf1114a501520eea7a77d9adf9` |
| Paired log | `1b90b6c485b229097eefa927309ef77364b2bc60f69bdd9faf03833eda7906b5` |

## Refuse offline rollback to a damaged volume

Run `python3 -B rollback-damage.py CLI SCRATCH` as root on the test VM in
a private mount namespace with a private `/run/tidefs`. Use an empty
scratch directory. The fixture creates a disposable 256 MiB Linux loop
member. Use `--control` only with the pre-fix CLI.

The fixture syncs a saved page and a guard through named ublk, takes an
offline snapshot, then syncs a replacement for the first page. It flips
one byte only in the retained payload. On VM 104 (Linux 7.0.0-44), the
control's snapshot scrub failed, but rollback reported success and wrote
36,864 member bytes. On a fresh attachment, the first page returned `EIO`
and the guard remained readable. The fixed CLI reported the same integrity
failure as scrub, returned nonzero with no success confirmation, and
wrote no member sectors. Both the entire damaged member and the fresh
8 MiB live volume matched their expected bytes. After the fault was
restored, rollback selected the intact snapshot and a new attachment
matched all 8 MiB, including the guard and holes.

The focused Runtime test introduces damage after successful preflight;
the writer refuses without advancing the selected root or member frontier.
[RetainedSnapshotScrub](../../proofs/local-root/RetainedSnapshotScrub.v)
checks the exact identity and completeness required at both decisions. It
does not model device I/O, digest implementation, or label ordering. The
Linux result does not test physical power loss or the live rollback mode.

## Refuse live rollback to a damaged volume

The same fixture takes `--mode strict`, `--mode writeback`, or
`--mode standalone`. The first two send the rollback by pool name to a
mounted owner and check a live filesystem guard. The standalone case
keeps the owner alive with an unrelated named ublk volume. In each case,
the volume being rolled back is unexported. Verification runs in bounded
owner turns and rechecks the exact target and live root before selection.

On VM 104, the control reported success and wrote 28,672 member bytes in
all three live modes. A new named ublk attachment returned `EIO` on the
selected damaged page. The fixed command returned the same integrity
error as snapshot scrub, wrote no member sectors, and left both the raw
member and current 8 MiB volume byte-exact. Restoring only the overwritten
byte enabled live rollback and a fresh named attachment matched the
entire 8 MiB snapshot, including its guard and holes. The offline case
also passed. These tests use a Linux loop member; they do not simulate
power loss or establish performance for a large retained volume.

## Refuse a clone from a damaged retained volume

Run the same `rollback-damage.py` fixture with `--operation clone`. Use
`--mode offline`, `strict`, `writeback`, or `standalone`. The test corrupts
one byte of a page retained only by the snapshot. The pre-fix CLI reported
successful clone creation in all four modes. A fresh named ublk attachment
then returned `EIO` for that page but still read the other end of the volume.

The fixed command reports the same integrity failure as snapshot scrub. It
leaves the clone name absent, writes no member sectors, and preserves both the
whole member as found and the whole live source volume. Restoring only the
changed byte lets the command create a writable clone. A new named attachment
reads the entire 8 MiB snapshot exactly and can change the clone without
changing the source. The retained snapshot still passes verification.

The Pool Runtime tests also cover damage after offline preflight and an
incomplete or stale live verification. [RetainedSnapshotScrub](../../proofs/local-root/RetainedSnapshotScrub.v)
checks the selection rule, assuming the verifier can identify and authenticate
the reachable objects. This does not qualify clone setup latency on a large
volume, physical power loss, or clustered clones.

On VM 104 (`7.0.0-44-generic`), all four clone cases and all four rollback
regressions passed on the same release-profile functional build. The Pool
Runtime suite reported 187 passed and two ignored. The build reduced Rust
optimization for the larger crates; it is not a performance result.

| VM 104 evidence | SHA-256 |
| --- | --- |
| Fixed CLI | `e008cdfa57f50a68a7a5361b83f07444652a8845f3eb5c229da9b41a145879cd` |
| Rust delta on `e2a2ad183b` | `42fd2df01c7e1daeb9731547bc668ee9d6d63ca0d1d4b326f7cd07d1c021ae8b` |
| Pool Runtime test log | `8b30e189b141dad8a674dda430839ed32d327a5caf61c3ee732925722021b3c9` |
| Pre-fix clone control | `624b05e32f07c8f7a709ade1c9ba857e9f73d5645795c71e18a83c411c2ca84c` |
| Fixed clone run | `0bfc5efd364ea4b7edc1875dbfeecee2be2fa6f44030e0133a466046e7b8c001` |
| Fixed rollback run | `6090634f4b5924daf3bc4976c7e10a77f647c6273bcd3ac3f7e7b12bfccbd7d5` |

## Reuse released space on the same standalone attachment

Run `release.py CLI NEW_SCRATCH_DIRECTORY` as root on a disposable Linux
QA host with loop and ublk support. The test makes a fresh 28 MiB member
and takes an ordinary standalone ublk attachment. It destroys a different
volume while a direct write still holds capacity, checks that the destroy
leaves a selected reclaim plan, then syncs the writer and waits for both
pending counts to reach zero. The same Linux descriptor and disk sequence
must then sync the full 16 MiB volume. A fresh standalone attachment
compares the entire volume. `--retain` keeps the victim selected and
requires `ENOSPC` on the same fill; only the acknowledged prefix and holes
may be recovered. Neither arm simulates power loss.

## Compare mounted 2+1 named writes with a RAIDZ1 zvol

Use the same direct 4 KiB overwrite and `fsync` workload with `--raidz1`.
Both arms use three fresh, preallocated 128 MiB ext4 loop members and an
8 MiB volume. The TideFS volume uses ublk under its mounted FUSE owner; the
OpenZFS volume uses a Linux zvol with `ashift=12`, 4 KiB volume blocks,
checksums on, compression and deduplication off, and `sync=standard`.
Run in a private mount namespace as in the singleton comparison, with at
least 640 MiB of free scratch. Pass `--raidz1` after the profile argument.

On VM104 (Linux `7.0.0-44-generic`, OpenZFS tools `2.4.1-1`, module
`2.4.1-1ubuntu5.1`), four alternating trials per arm and profile each issued
192 writes at queue depth one. [The optimized TideFS build](../performance/hosted-ec/OPTIMIZED-WRITE.md#matched-comparison)
was the unmodified `4fba7798b4dac00b37754d73b5659e869460851d` build.
Every trial cleanly exported, attached a new disk, and checked all 8 MiB,
including the untouched guard and holes. The reopened SHA-256 was
`fa44424f23d09672ab32da398367aa3ed147639f067987b4ceff57158928bfa6` in all 16 trials.

| Profile / arm | IOPS by trial | p95 ms by trial | Median MiB/s | Median p95 ms | Max deviation IOPS / p95 |
| --- | --- | --- | ---: | ---: | ---: |
| Strict / TideFS | 41.55 / 41.17 / 40.99 / 41.19 | 25.957 / 26.073 / 26.050 / 25.934 | 0.161 | 26.003 | 0.90% / 0.27% |
| Strict / RAIDZ1 | 1635.86 / 1466.60 / 1451.07 / 1475.95 | 0.880 / 0.907 / 0.961 / 0.951 | 5.747 | 0.929 | 11.19% / 5.29% |
| Writeback / TideFS | 40.95 / 40.62 / 40.88 / 40.86 | 26.137 / 26.147 / 26.056 / 26.129 | 0.160 | 26.133 | 0.62% / 0.30% |
| Writeback / RAIDZ1 | 1470.91 / 1388.53 / 1456.44 / 1583.05 | 0.970 / 0.995 / 0.949 / 0.761 | 5.717 | 0.960 | 8.16% / 20.67% |

TideFS reached about 2.8% of RAIDZ1 throughput; its p95 was 27–28 times
as high. The RAIDZ1 arms exceeded the 5% noise threshold, and the fastest
TideFS trial still fell short of the slowest RAIDZ1 trial on both metrics.
Including drain and export, median IOPS were 40.48 versus 1164.82 (Strict)
and 40.17 versus 1173.22 (Writeback). This does not qualify performance,
near-full reuse, or recovery after a process or power cut.

| Artifact | SHA-256 |
| --- | --- |
| Strict run | `6923390ac6706f51c5b52b52356a1f55c5fc6f0f1a5bbd1bde2dd43d00102f07` |
| Writeback run | `bb711a500adefc48cca24835a677adea2b1ac595ee5a3376383bdda2b2768374` |
| Fixture manifest | `d0345ab999bb06d405ff791205259542e272d8f5d0869f1c3e32e900a8c2fc0b` |

With `--split` as well, the same control and workload recorded a median
sync interval of about 24 ms on both profiles; the median `pwrite` was
about 0.12 ms. Each TideFS batch issued 12,096 backing-member flushes and
wrote 43,253,760 member bytes, compared with 576 flushes and 3,153,920
bytes for RAIDZ1. The sync interval subtracts each write interval from its
paired write-plus-sync sample. The flush count is the sum of Linux loop
member counters, not a count of physical power barriers. All 16 volumes
reopened with the same full-volume SHA-256 as above.

| Phase split artifact | SHA-256 |
| --- | --- |
| Strict run | `f4bd12083ba3c1822589439e649caf87ddfa58aada58d951bf4910a3d675045b` |
| Writeback run | `c637805c26c8a9117f907a7859bb69d38f15cf8c5847aa12461ecbef8b07976a` |

### Repeat with a funded 2+1 dependency batch

Run `writes.py CLI SHA256 SCRATCH ZVOL_ID PROFILE --raidz1 --split` as above.
On VM104 the optimized CLI built from `a8e3ae9c57` plus the batch patch kept
the same three-member roster and root selection. It checked the complete
append against each member's available space, including held file and
volume credit, before staging. The existing Pool publisher sealed and
verified the immutable dependencies before selecting the new root.

| Profile / arm | IOPS by trial | p95 ms by trial | Median MiB/s | Median p95 ms | Max deviation IOPS / p95 |
| --- | --- | --- | ---: | ---: | ---: |
| Strict / TideFS | 75.25 / 76.55 / 77.68 / 75.22 | 14.153 / 13.628 / 13.280 / 14.097 | 0.296 | 13.862 | 2.35% / 4.21% |
| Strict / RAIDZ1 | 1383.20 / 1342.65 / 1436.02 / 1404.40 | 0.986 / 1.012 / 0.962 / 0.965 | 5.445 | 0.976 | 3.67% / 3.72% |
| Writeback / TideFS | 78.49 / 79.19 / 75.17 / 76.39 | 13.802 / 13.156 / 14.053 / 14.021 | 0.303 | 13.912 | 2.94% / 5.43% |
| Writeback / RAIDZ1 | 1399.68 / 1429.80 / 1404.02 / 1427.84 | 0.948 / 0.960 / 0.968 / 0.738 | 5.531 | 0.954 | 1.15% / 22.59% |

Every TideFS trial recorded 6,336 loop-member flushes and 26,161,152
member write bytes, down from 12,096 and 43,253,760 in the phase-split
control. RAIDZ1 recorded 576 and 3,153,920. All 16 volumes reopened
with the same full-volume SHA-256 as the control. Including drain and
export, median TideFS/RAIDZ1 IOPS were 73.52/1101.42 (Strict) and
75.00/1118.33 (Writeback). Writeback p95 noise exceeded 5%; even the
fastest TideFS trial fell short of the slowest RAIDZ1 trial.

In each profile a separate named-volume test killed the real FUSE owner
before the first matching member flush during the second `fsync`, and
in a second run killed it after that `fsync` returned. Both read-only and
writable cold imports read the entire 8 MiB volume: the pre-flush cut
kept the previous synced bytes and the post-acknowledgement cut kept the
new bytes. The retained snapshot scrubbed clean, the 4 MiB file grant
converted and reopened exactly, and read-only inspection left raw members
byte-identical. These are process cuts, not power cuts.

In the separate near-full fixture both profiles synced 240,910,336 bytes
and seven 256 KiB discards. The next discard returned `ENOSPC` at offset
2,097,152, before sync. Both cold imports verified the entire volume,
retained snapshot and converted grant. The baseline had refused the first
discard; the batch does not restore repeatable refill.

[MountedErasureVolumeSeal](../../proofs/local-root/MountedErasureVolumeSeal.v)
checks the three-member floor, selection only after the modeled seal, and
fallback only after a dry refusal. It assumes the existing Pool writer and
reader enforce the seal and is not a Rust or media refinement proof.

| VM104 artifact | SHA-256 |
| --- | --- |
| Optimized CLI | `98208cb53895ad2b204e6e62223272fafe28abbaa5cc260cc6212b24cc77e491` |
| Strict comparison | `20ad4cd16e5d6f84efd1f3cd684a879fd65fea7b21381ea5fe77b492a3d65b29` |
| Writeback comparison | `8f041b0b4d7d3db1ea047474c424946fd636c0ca82d15827c0a6194c5617bed6` |
| Strict process cuts (pre-flush / post-ack) | `3f1c4fec3b7407b03d8d3e0a79e3e11c9903612a6a374f440df84954e94378a1` / `50e99f160722734a1e31061e96079f18c3676c2b596e026eaf653999f7840162` |
| Writeback process cuts (pre-flush / post-ack) | `45a0955cb291e8bea286036ff5fc7adc35e02885a417e2e3e19cc272cdf02346` / `ecb2bcd3f72ff102d9fa7dde13bda1c8e44bd62a5e4c6c6f8b90686d85f9c744` |
| Strict near-full | `b55c69c9e882334acda4ed1a2e0ff775b9e67cd3ed3b178fee46849a331207f8` |
| Writeback near-full | `87fd104d73c94db63ca8afaf7d9c003b31119291a4b39bddf3dbd6b0378c1ee7` |

## Overlap the three named dependency barriers

On a complete, settled direct raw 2+1 Pool, the funded named checkpoint
can flush the three members together after staging its immutable records.
Pool joins every started member before exact readback. A failed barrier
requires reopen; retrying the flush does not certify the staged records.
Selector repair, span changes, and error cleanup still run in order. With
no available worker the flushes run inline. The root and receipt barriers,
verification, format and capacity policy are unchanged.

VM104 ran the same `writes.py --raidz1 --split` workload: 192 serial 4 KiB
`O_DIRECT` overwrites and `fsync`s through the mounted ublk owner per
trial. Stock and candidate used `--active-worker-limit 2`. The control
was `d9b62d3c76`; the candidate added only the barrier scheduling change.
Both used the same optimized CLI build settings on Linux `7.0.0-44-generic`
with OpenZFS `2.4.1`. Each profile tested all
six permutations of stock TideFS, candidate TideFS, and the OpenZFS
RAIDZ1 zvol on three preallocated 128 MiB ext4 loop members. All 36 trials
reopened and verified all 8 MiB, including holes and a separate guard.

| Profile / arm | Trial IOPS | Trial p95 (ms) | Median MiB/s | Median p95 (ms) | Max deviation IOPS / p95 |
| --- | --- | --- | ---: | ---: | ---: |
| Strict / stock | 74.85 / 76.79 / 75.41 / 77.65 / 78.10 / 77.75 | 14.204 / 13.928 / 13.983 / 13.775 / 13.494 / 13.970 | 0.302 | 13.949 | 3.07% / 3.26% |
| Strict / overlap | 77.19 / 80.66 / 79.82 / 77.87 / 79.26 / 80.29 | 13.807 / 13.360 / 13.157 / 13.432 / 13.291 / 13.150 | 0.311 | 13.325 | 2.96% / 3.62% |
| Strict / RAIDZ1 | 1409.95 / 1442.93 / 1475.02 / 1429.43 / 1421.82 / 1458.31 | 0.993 / 0.960 / 0.950 / 0.959 / 0.975 / 0.956 | 5.610 | 0.959 | 2.70% / 3.50% |
| Writeback / stock | 78.58 / 76.11 / 75.00 / 75.71 / 76.23 / 79.16 | 13.255 / 14.115 / 14.140 / 14.131 / 13.986 / 13.711 | 0.298 | 14.050 | 3.92% / 5.66% |
| Writeback / overlap | 80.54 / 81.40 / 82.22 / 77.69 / 83.21 / 79.66 | 13.202 / 13.500 / 13.106 / 13.254 / 12.930 / 13.202 | 0.316 | 13.202 | 4.05% / 2.26% |
| Writeback / RAIDZ1 | 1348.61 / 1389.76 / 1485.99 / 1396.44 / 1509.55 / 1413.58 | 0.856 / 0.982 / 0.869 / 0.974 / 0.713 / 0.763 | 5.488 | 0.862 | 7.44% / 17.27% |

Through drain and export, median stock/overlap/RAIDZ1 IOPS were
74.77/76.97/1132.41 (Strict) and 73.77/78.04/1085.34 (Writeback).
Both TideFS arms counted 6,384 loop flushes and 26,296,320 member write
bytes through export in every run; only the timing changed. RAIDZ1
counted 600 loop flushes and 6.46–6.64 MB. This is a small latency fix,
not an OpenZFS performance pass. Writeback exceeded the 5% noise limit in
stock p95 and RAIDZ1 throughput and p95. The slowest RAIDZ1 trial still
beat every TideFS trial on both metrics.

On the exact candidate binary, each mounted profile passed a process
kill before any of the three overlapping dependency barriers ran and a
kill after the named `fsync` acknowledged. In a separate run, member 2
returned `EIO` with both siblings already in the barrier. Both siblings
finished before the caller saw the error, and the live owner refused an
exact retry. Cold read-only and writable imports recovered the prior
acknowledged volume after the first cut and after `EIO`, and the new
volume after acknowledgement. Each run also scrubbed the retained
snapshot and converted and reopened a 4 MiB FUSE file grant. The raw
members were byte-identical across read-only import.
Both profiles also passed the pre-flush and after-acknowledgement cuts
with `--active-worker-limit 0`.

Separately, both near-full profiles retained the prior 240,910,336-byte
initial fill and synced seven 256 KiB discards. The eighth discard
returned `ENOSPC` before sync, at offset 2,097,152. Both cold imports
verified the whole 256 MiB volume, the converted grant and the retained
snapshot. The required three-round refill gate still fails.

[ErasureDependencyBarrier](../../proofs/local-root/ErasureDependencyBarrier.v)
checks the abstract join and selection conditions, including an inline
failure that skips later members. It does not prove that the Rust worker
or media I/O implements the model. The injected failure and owner kills
are not hardware failures or power cuts.

| VM104 artifact | SHA-256 |
| --- | --- |
| Optimized stock CLI | `05a09724be47b483f559320f32d4ebd5e671334995e74286c990bc1d44b47f1b` |
| Optimized overlap CLI | `3c3600bc51ee617e90deb2d078df125724cdb7c63cc6c419d7697146fc13c24e` |
| Strict comparison | `d75bff7eb0749dd918014d006e8c028c06246da7c425549879c157b49b2704b7` |
| Writeback comparison | `fa492d8aaa5054aa16d6a1998cce0bd14d152b79336f1f37dc0376b7cbc5bd52` |
| Parallel process cuts and injected I/O errors | `bb6e9a20892a85ef888f1c42f455a8238b00a82a8874db67164fb3626b19592e` |
| Zero-worker process cuts | `c9b4832d1e99deb3de2bcf9457a3986c1b6994ddb2bc0acf26a7c91488d0ed45` |
| Strict near-full | `a8bc6cbaa9cfe0878583d5acadd87b3fb9310809831fdeff6aaa9cd693f20db6` |
| Writeback near-full | `da1b75b32599fe317367821b88b891fd5084a5811e5ce3adb4b99afca40a9952` |

After integrating the independent background mountpoint change, VM104
rebuilt all 2,703 runtime paths and repeated all six parallel recovery
cases successfully. Final optimized CLI SHA-256:
`02ec03506bb4a31361532f97efb591f48d93782567b7bc36706e1482aebbac17`.
The final recovery log SHA-256 is
`a786931c441e988d1520be1087ffc0b455d53fff2b1faa4556656f7294cb45e1`.

## Overlap the three prepared selector activations

The complete direct raw 2+1 roster still stages its receipts, crosses its
existing prepare barriers, and reads back the exact roster before any
normal selector changes. After those checks, Pool can run the three
independent selections together. The local selector order, flush count,
all-member verification, fence on failure, and wire format are unchanged.
Without worker permits the calls run inline; genesis, repair and recovery
are still serial.

VM104 used the same `writes.py --raidz1 --split` carrier as above: 192
serial 4 KiB `O_DIRECT` overwrites and `fsync`s per trial, three 128 MiB ext4
loop members, OpenZFS 2.4.1 with cache flushes enabled, and a TideFS worker
limit of 2. Each run tested all six permutations of the three arms per
profile. `5c0cd0d188` was the matched control; the matched candidate
changed only selector scheduling. Every trial reopened the exact full
8 MiB volume, including holes and a separate guard. The two TideFS arms
both did 6,384 member flushes and wrote 26,296,320 member bytes through
export in each run, versus 600 flushes and about 6.5 MB for RAIDZ1.

| VM104 run / profile | Stock MiB/s | Overlap MiB/s | RAIDZ1 MiB/s | Stock / overlap / RAIDZ1 p95 (ms) |
| --- | ---: | ---: | ---: | --- |
| Matched / Strict | 0.312 | 0.358 | 5.821 | 13.293 / 11.992 / 0.927 |
| Matched / Writeback | 0.309 | 0.356 | 5.569 | 13.299 / 12.043 / 0.958 |
| Repeat / Strict | 0.326 | 0.361 | 5.901 | 13.025 / 12.098 / 0.823 |
| Repeat / Writeback | 0.320 | 0.362 | 5.900 | 13.038 / 12.122 / 0.817 |

Both Strict and Writeback passed four owner and I/O cases: stop before
any normal write (old root); stop after member 2's first normal `fdatasync`
while the other normal writes are held (new root); inject `EIO` on member
2, refuse the live retry and reopen exactly (new root); and stop after
acknowledgement (new root). Each case checked read-only member hashes, the
whole named volume, the retained snapshot, and exact conversion of a 4 MiB
FUSE file grant. Both zero-worker cases also passed. Stock failed the
instrumented overlap check with only member 0 reaching the rendezvous;
that negative check is not a stock recovery failure.

The [Rocq model](../../proofs/local-root/ErasureCanonicalSelection.v)
checks the abstract selection conditions given exact prepared members
and a valid normal choice. It does not prove Rust or media conformance;
the owner stops and injected errors are not power-loss tests. This fixes
one latency cost, not the OpenZFS performance target or the near-full
three-round refill gate.

The receiving build on `ed22d588b0` also passed all eight recovery cases
and both zero-worker cells. It repeated all 36 timing trials against the
original stock binary and RAIDZ1: 0.308/0.357/5.605 MiB/s (Strict) and
0.307/0.355/5.473 MiB/s (Writeback), in stock/overlap/RAIDZ1 order.
This last run checks the receiving CLI, not an isolated comparison of
its intervening CLI changes. Subsequent independent native kernel
changes are outside this Linux ublk/FUSE build and test.

| VM104 artifact | SHA-256 |
| --- | --- |
| Matched stock CLI | `8346f4eb15e01af1d2d0b3746d4fe08976cfa46ea0b94d00263db9b4ec3a167f` |
| Matched overlap CLI | `2dc36bfac333e7169b69435cbc4893fa0d3ef598d51f0a6a1c8180359ebd521a` |
| Receiving CLI | `c0ad966021d5027410002f844f80e134ad3e07799a854914b757c41ed8ac0fd6` |
| Receiving recovery cuts | `3525eda76d258243b916781bb4f8501b279a008d8a6f153180e5d0425acd069a` |
| Receiving zero-worker checks | `d52413a4e2dbca8a5f2121cc2ab46ec15e9884e5be46bcff99cbe4b9008a0157` |
| Receiving Strict timing | `e8901b0f140a6ec15952e3504ee857c88ada339b1b0dab7c133d73f4b7147443` |
| Receiving Writeback timing | `4f9003dd77e4f6768802ad9d5cf13453b7efdbf30c479de01c7a68dd035fda9e` |
