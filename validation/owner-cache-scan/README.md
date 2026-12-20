# Buffered scan pressure on a warm file set

This workload measures how a live TideFS Pool serves a warm set
before and after cold scans. The same application requests on OpenZFS
and CephFS/FUSE give reference points, not an equal-cache comparison.

## Run the workload

Use a disposable Linux guest with 4 KiB pages, `/dev/fuse`, Python 3,
and no other filesystem workload. Run the carriers one at a time.
For TideFS and OpenZFS, use a root mount namespace with a fresh private
`/run` tmpfs and an empty `/run/tidefs`, as in the
[mounted RAM tests](../mounted-ram-admission/README.md#verify-on-linux-fuse).
Use a scratch directory outside `/run`. Do not run against active
Pools or an existing CephFS directory.

```sh
python3 -B validation/owner-cache-scan/run.py tidefs SCRATCH 127 381 381 127 --cli TIDEFSCTL
python3 -B validation/owner-cache-scan/run.py zfs SCRATCH 127 381 381 127
```

For CephFS, mount a disposable filesystem with `ceph-fuse` and a
private client admin socket. Run `seed-ceph MOUNT/scan` once with
this script. Unmount and start a fresh FUSE client for each trial.
Run `ceph MOUNT/scan SOCKET TRIAL SCAN_FILES` with the same four scan
lengths. The script calls the client's `perf dump` through that socket.
It does not provision, reconfigure, or tear down a Ceph cluster.

Each trial uses 127 hot files and an unrelated scan of 127 or 381
files. All files contain 128 KiB of deterministic bytes. The reader
keeps the file descriptors open, requests random access advice and
drops each file's clean kernel pages with `POSIX_FADV_DONTNEED` before
`pread`. It checks every reply. After one fill pass and two warm passes,
it scans the cold files once, revisits the hot set, and repeats the hot
read. Per-read latency excludes the advice call and byte comparison.
Elapsed phase time includes both. Page-drop advice does not purge the
filesystem's own cache or establish equivalent lower-layer residency.

For TideFS, add `--verify-protection` to require zero fills and
evictions during the scan and 127 hits on return. This mode then
revisits the last 127 scan files in shuffled order on the same live
mount. It checks that they replace the warm set, that their next pass
hits, and that the charged bytes stay the same.

## Original comparison on Linux 6.8.0-147

Two trials per scan length on each carrier, in fixed carrier order.
Values are medians of the two per-trial percentiles for the return to
the warm set. All reads returned the expected bytes.

| Carrier | Return after 127 files, p50 / p95 | Return after 381 files, p50 / p95 | Return counters per trial, short / long |
| --- | ---: | ---: | --- |
| TideFS `tidefs/tidefs@d2d23983` | 1.33 / 2.04 ms | 3.28 / 8.36 ms | 127 / 0 owner hits |
| OpenZFS 2.2.2 | 0.92 / 3.58 ms | 1.12 / 1.58 ms | 127 / 127 demand-data ARC hits |
| CephFS/FUSE 19.2.3 | 2.20 / 4.93 ms | 2.40 / 4.11 ms | 0 / 0 client object reads |

- TideFS retained 15.89 MiB including tables under a 16 MiB dataset
  limit and 32 MiB Pool limit. In each long scan, it bypassed 127 fills,
  then retained 254 cold files and recorded 254 evictions. Every hot
  file missed on return and hit on the following pass.
- OpenZFS used a single file-backed Pool with compression and atime
  disabled and BLAKE3 checksums. The host ARC target was about 751 MiB;
  its measured size after the long scan was about 91 MiB. This scan
  did not fill the ARC. The demand-data counters cover the host ARC.
- CephFS used a loopback cluster with one monitor, manager, metadata
  server, and file-backed BlueStore OSD, with replication set to one.
  The client used the default object-cache configuration. The Squid
  documentation lists a 200 MiB `client_oc_size` default. The Objecter
  counted one read operation per scanned file and none on return.
  These are client operations, not hit ratios or physical disk reads.

The long scan exposes a TideFS admission problem under its mounted
budget. These samples do not establish which cache would retain more
at equal memory, describe a high-availability deployment, or rank the
filesystems across workloads.

## Rotate the four mounted carriers

Use the [disposable CephFS reference launcher](../local-read-progress/fixed-ceph-reference.sh)
in a private mount and network namespace. The guest must have no other
imported ZFS Pools. Create a private `/run` as above, then pass absolute
paths to the TideFS binary and scratch directory:

```sh
bash validation/local-read-progress/fixed-ceph-reference.sh TIDEFSCTL SCRATCH 4 --owner-cache-scan
```

The fixture alternates short and long scans in each round and rotates
carrier order for each length. It imports fresh TideFS and OpenZFS mounts
and starts a fresh CephFS mount for each trial. The trial mounts serve
ordinary buffered reads. The CephFS clients mount one disposable
filesystem read-only; the other two mounts use writable imports. It
checks the same bytes and page-drop advice as the original comparison.
It checks all 508 files through each carrier again after a read-only
reimport or remount. The two CephFS carriers share the server and its
caches. No trial forces equivalent lower-layer page residency.

Four rounds checked 28,448 timed reads and 2,032 file comparisons after
reimport or remount. The Linux `7.0.0-44-generic` guest had nine vCPUs
and about 23.5 GiB RAM. It ran `tidefs/tidefs@0c4f748185`, OpenZFS
userspace `2.2.2-0ubuntu9.5` with module `2.4.1-1ubuntu5.1`, CephFS/FUSE
`19.2.3`, and the CephFS client from that kernel. OpenZFS used a single
file-backed Pool with 128 KiB records, BLAKE3, and no compression. CephFS
used one local file-backed OSD with replication set to one.

Values are medians of four per-trial `pread` percentiles, in ms. The
scan columns cover cold files. The return columns cover the original
warm set after each scan.

| Carrier | Scan 127, p50 / p95 | Scan 381, p50 / p95 | Return after 127, p50 / p95 | Return after 381, p50 / p95 |
| --- | ---: | ---: | ---: | ---: |
| TideFS | 1.58 / 5.75 | 1.74 / 15.97 | 0.66 / 6.87 | 0.79 / 6.66 |
| OpenZFS | 1.31 / 8.02 | 1.57 / 30.95 | 0.52 / 0.72 | 0.53 / 0.67 |
| CephFS/FUSE | 5.76 / 63.95 | 10.08 / 92.96 | 1.35 / 3.10 | 1.45 / 9.57 |
| CephFS/kernel | 5.38 / 59.50 | 4.99 / 63.04 | 3.80 / 34.27 | 4.20 / 30.47 |

TideFS retained all 127 warm files through each scan at a fixed
16,657,680-byte charge, with no scan fills or evictions. OpenZFS also
counted 127 demand-data ARC hits per return. Its ARC target was about
751 MiB, and the host ARC held 97.6–99.9 MiB after the long scans.
The CephFS/FUSE client reported a 200 MiB `client_oc_size` and no object
read operations on return. Those counters are client requests, not
physical reads. The kernel CephFS arm reports application timing only.

OpenZFS led return p50 and p95 at both lengths. TideFS had lower return
p50 than both CephFS clients, and lower p95 than both after the long
scan. CephFS/FUSE had lower return p95 than TideFS after the short scan.
These are application results on this guest with different cache
budgets and storage stacks. They do not prove a general lead or a
memory-normalized advantage.


## Compare one and four warm readers

Run this fixture in the [private mount namespace](#run-the-workload)
on a disposable guest with no imported ZFS Pool. It makes both members
on the same scratch filesystem and rotates the two carriers and reader
counts. It imports each Pool afresh, warms 124 distinct 128 KiB files,
and times four passes. Each reader owns a disjoint set of files. Both
carriers use BLAKE3 checksums and disable atime.

```sh
python3 -B validation/owner-cache-scan/concurrent_warm.py TIDEFSCTL SCRATCH
python3 -B validation/owner-cache-scan/concurrent_warm.py TIDEFSCTL SCRATCH --rounds 8
```

The fixture checks every byte and counts one TideFS owner hit or one
OpenZFS ARC demand-data hit per timed read. Neither cache recorded a
demand miss. TideFS kept 16,264,464 charged bytes with no fills or
evictions during timing. The guest-wide ARC occupied 46.7 to 48.4 MB
before the timed passes, including unrelated resident state. This is
a warm-hit comparison, not a comparison at equal memory limits.

The two batches ran on a nine-vCPU KVM guest on Linux `7.0.0-44-generic`,
using TideFS `tidefs/tidefs@0c4f748185`, OpenZFS kernel module
`2.4.1-1ubuntu5.1`, and tools `2.2.2-0ubuntu9.5`. They checked 23,808
timed reads and 496 file comparisons after read-only reimport. The
first batch ran before the fixture collected guest CPU steal time.

The table shows medians across trials. Per-read latency excludes
page-drop advice and byte comparison. Throughput includes both, from
the common start until the last reader finishes. CPU steal is the
median percentage of guest-wide CPU ticks over each timed batch,
including worker startup and shutdown.

| Batch | Carrier | Readers | MiB/s | `pread` p50 / p95 | CPU steal |
| --- | --- | ---: | ---: | ---: | ---: |
| First | TideFS | 1 | 20.8 | 0.732 / 29.113 ms | not sampled |
| First | OpenZFS | 1 | 248.7 | 0.212 / 0.298 ms | not sampled |
| First | TideFS | 4 | 57.2 | 1.542 / 30.733 ms | not sampled |
| First | OpenZFS | 4 | 42.0 | 0.645 / 17.957 ms | not sampled |
| Repeat | TideFS | 1 | 44.2 | 0.645 / 8.352 ms | 36.0% |
| Repeat | OpenZFS | 1 | 350.3 | 0.175 / 0.246 ms | 18.5% |
| Repeat | TideFS | 4 | 99.4 | 1.155 / 8.848 ms | 38.6% |
| Repeat | OpenZFS | 4 | 80.0 | 0.604 / 17.016 ms | 34.0% |

Individual throughput and p95 results follow in trial order (MiB/s
and ms). The spread is larger than the performance acceptance margin.

| Batch | Carrier and readers | Throughput by trial | p95 by trial |
| --- | --- | --- | --- |
| First | TideFS, 1 | 97.8, 15.4, 15.1, 26.2 | 0.88, 38.20, 38.25, 20.03 |
| First | OpenZFS, 1 | 326.9, 280.5, 216.8, 161.3 | 0.22, 0.29, 0.31, 0.38 |
| First | TideFS, 4 | 48.6, 65.8, 42.3, 166.9 | 28.06, 33.40, 43.73, 3.84 |
| First | OpenZFS, 4 | 74.5, 24.1, 59.8, 23.4 | 16.38, 10.97, 19.54, 86.88 |
| Repeat | TideFS, 1 | 47.8, 45.9, 25.8, 54.9, 72.7, 34.2, 28.5, 42.5 | 5.60, 5.17, 20.70, 5.65, 2.22, 11.05, 15.82, 14.15 |
| Repeat | OpenZFS, 1 | 350.4, 406.2, 263.3, 350.2, 366.0, 400.6, 321.1, 202.8 | 0.25, 0.21, 0.35, 0.29, 0.23, 0.20, 0.29, 0.24 |
| Repeat | TideFS, 4 | 103.8, 90.6, 178.9, 61.6, 77.5, 124.6, 95.0, 115.5 | 9.66, 8.03, 6.77, 21.13, 9.84, 5.79, 15.28, 7.89 |
| Repeat | OpenZFS, 4 | 145.7, 80.8, 47.8, 173.3, 67.1, 215.1, 79.2, 64.7 | 7.24, 22.81, 46.68, 13.74, 20.29, 2.05, 13.39, 39.04 |

OpenZFS led at one reader in both batches. TideFS had higher median
throughput at four readers, but its p95 lead did not repeat across
batches. CPU steal differed even between the two one-reader workloads.
These guest-wide counters do not identify which tasks lost time or how
much of the gap came from the filesystem. Do not use the four-reader
result as a performance gate or generalize it to CephFS.


### Check vCPU placement for one warm reader

Use `--cpu-placement READER:OWNER` to compare unpinned runs with a
reader pinned to one guest CPU and the TideFS owner on another. The
owner inherits its mask at mount. The OpenZFS arm pins the same reader
and leaves the kernel threads alone. This mode measures one reader in
all four arms and records steal ticks on both selected guest CPUs.

```sh
python3 -B validation/owner-cache-scan/concurrent_warm.py TIDEFSCTL SCRATCH \
    --cpu-placement 3:6 --rounds 4 --passes 4
```

Four rotated rounds compared `tidefs/tidefs@57c4089cdd` and the OpenZFS
versions listed above, on the same nine-vCPU Linux guest. All 7,936
timed reads hit the intended cache and returned exact bytes. All 248
files matched after read-only reimport. The values are medians across
four trials; the selected-CPU columns also show the per-trial range.

| Carrier | Placement | MiB/s | p50 / p95 (ms) | CPU 3 steal | CPU 6 steal |
| --- | --- | ---: | ---: | ---: | ---: |
| TideFS | Unpinned | 12.1 | 2.984 / 35.276 | 39.6% (25.6–42.1%) | 40.1% (38.0–44.9%) |
| TideFS | Pinned | 12.1 | 1.921 / 35.879 | 40.3% (38.1–44.9%) | 39.0% (37.9–58.9%) |
| OpenZFS | Unpinned | 158.5 | 0.303 / 0.659 | 30.0% (0.0–42.5%) | 25.5% (0.0–58.7%) |
| OpenZFS | Pinned | 99.9 | 0.305 / 0.898 | 32.2% (0.0–68.8%) | 16.7% (0.0–46.8%) |

TideFS throughput and p95 did not improve with pinning in this batch.
The selected CPUs still lost time to the host. These counters do not
assign that time to particular tasks, and a quieter host would be
needed to isolate the filesystem cost. OpenZFS led both arms; neither
arm qualifies the performance target.

### Compare mapping advice on fixed reads

Run `python3 -B validation/owner-cache-scan/mapped_read_advice.py TIDEFSCTL SCRATCH`
in the [private mount namespace](#run-the-workload). Start without other
FUSE mounts. The fixture warms the TideFS owner cache with 16 exact reads
of 128 KiB files on a local read-only import. It drops clean Linux pages
before each first mapping pass, then repeats the same access through new
mappings without dropping pages. Four rounds rotate default advice and
`MADV_RANDOM` for two patterns: one interior page per file, or every
page in file order. The sparse pair uses the same offsets in each round.

The fixture matches FUSE `READ` requests to successful replies by
connection and request ID, including any readahead submitted off the
faulting thread. It checks every requested 4 KiB page byte for byte and
matches reply counts and payload bytes against owner hits. A first pass
starts with cold Linux pages, not cold storage or an empty owner cache.

Two runs on Linux `7.0.0-44-generic` used the release runtime from
`tidefs/tidefs@29868f8430`. Both produced the same request and byte counts.
The table reports each first pass. The sparse byte range reflects the
four different sets of interior offsets.

| Access pattern | Mapping advice | Requested KiB | FUSE `READ` replies | Reply payload KiB |
| --- | --- | ---: | ---: | ---: |
| Sparse | Default | 64 | 16 | 1,716–1,872 |
| Sparse | `MADV_RANDOM` | 64 | 16 | 64 |
| Sequential | Default | 2,048 | 16 | 2,048 |
| Sequential | `MADV_RANDOM` | 2,048 | 512 | 2,048 |

Across both runs, 16,896 mapped page slices matched, and all 32 file
checks after reimport returned exact contents. No measured pass missed,
filled, evicted, or invalidated an owner entry. The owner charge stayed
at 2,098,608 bytes. The paired warm passes issued no FUSE payload reads.

For this sparse pattern, `MADV_RANDOM` removed extra traffic between
the kernel and the owner without changing the request count. For this
sequential pattern, it made Linux request each page separately without
saving payload bytes. Keep the default: this test measures one local
read-only layout and does not qualify a mount-wide readahead change,
storage I/O savings, or a throughput claim against OpenZFS or CephFS.

### Compare a complete-file hit branch

At `tidefs/tidefs@b9d979d2bd`, the shared range path checks packed-window
layouts even for complete copies. The trial selected `(0, bytes, 0, true)`
for a complete entry immediately after the generation check. It kept the
same slice bounds, EOF clamp, copy, accounting, and second-chance rule.
All 138 read-cache tests passed. The trial did not change the runtime.

The component test compiled both revisions of `read_cache.rs` together
with Rust 1.88 at optimization level 3. It called `ReadCache::probe`
through the same mutex on each side and copied into preallocated reply
storage. Each pair reused the same inode order and hash seed. Each batch
ran 65,536 hits. The test alternated which build ran first per workload,
rotated the workloads, and ran all 48 pairs on each of two pinned guest
vCPUs. The test used thread CPU time, checked hit counts and byte counts,
and verified the last copy in each batch. It did not issue mounted reads,
read the dispatch clock per hit, or test contention.

The table gives the median of paired CPU-time changes. Negative values
favor the trial. A longer pilot used a different arm order and does not
contribute to these results.

| Guest vCPU | Resident files | Read size | Median paired CPU change | Trial faster |
| --- | ---: | ---: | ---: | ---: |
| 4 | 32 | 4 KiB | +1.88% | 5 / 12 |
| 4 | 32 | 8 KiB | −1.60% | 8 / 12 |
| 4 | 1,024 | 4 KiB | +29.41% | 5 / 12 |
| 4 | 1,024 | 8 KiB | −15.01% | 8 / 12 |
| 6 | 32 | 4 KiB | −0.77% | 6 / 12 |
| 6 | 32 | 8 KiB | −0.46% | 7 / 12 |
| 6 | 1,024 | 4 KiB | −8.36% | 6 / 12 |
| 6 | 1,024 | 8 KiB | +10.82% | 6 / 12 |

The trial won 51 of 96 pairs, but all four workloads had wide spreads.
Three medians changed sign across vCPUs, and the one that did not showed
less than 2% improvement. The result does not establish a repeatable CPU
benefit or a regression. Keep the existing branch and the mounted
carrier as the performance gate for future changes.

### Locate owner CPU work on warm cache hits

On Linux `7.0.0-44-generic`, a PID-filtered `bpftrace` profile of the
release build `tidefs/tidefs@768fa7c883` sampled the live FUSE owner at
499 Hz. Six 20-second windows ran in this order: idle, 4 KiB, 128 KiB,
128 KiB, 4 KiB, idle. The same read-only Pool retained 32 complete
files. The reader discarded the requested Linux pages before each read
and checked every byte. The owner counted 23,373 hits with no miss,
fill, eviction, or invalidation. The final read-only import verified
all 32 files and the member digest was unchanged.

The table combines the two windows per size. User samples are a
single instruction frame. Kernel samples count kernel work in the
owner's tasks, not work in the reader or unrelated kernel workers.
The copy instruction is a subset of user samples: translate the
instruction address through the owner's process maps, then disassemble
libc at offset `0xba918` (`rep movsb`). The idle control did not sample
that instruction.

| Read size | Hits | Kernel samples | User samples | Samples at copy instruction |
| --- | ---: | ---: | ---: | ---: |
| Idle | 0 | 255 | 43 | 0 |
| 4 KiB | 17,526 | 776 | 316 | 120 (11% of all samples) |
| 128 KiB | 5,847 | 1,113 | 2,106 | 1,920 (60% of all samples) |

Only 20 active samples named the governor backpressure or FUSE
admission functions. That count excludes inlined work and kernel
waits. The copy instruction dominated samples at 128 KiB, but the
single-frame profile cannot identify its caller. Guest CPU steal was
33.9–38.4% across the windows. This identifies a place to investigate,
not the wall-time gain from removing a copy. The runtime is unchanged.

| Evidence | SHA-256 |
| --- | --- |
| Release CLI | `b4f4dca4e5729dc905de18680c7c6364192627a4509057716b2176673d92062a` |
| Diagnostic runner | `8b56d54b7520ce2995bf57f1857eb57fbfbaa227143b4bf490a1100cb663e201` |
| Mounted read checks | `c277b25f6e5ec6f6ce7829da42df23397c412ec8f84360a6b43a562549830286` |

### Attribute warm-hit copies to the FUSE reply

On the same Linux guest and release binary, entry and return probes on
`Request::copy_for_reply` recorded the slice length and whether the
result borrowed the receive buffer or owned an allocation. A 499 Hz
owner CPU probe counted the identified libc copy instruction and
checked whether the sampled thread was inside that reply routine.
The probes used the disassembled ABI of this exact binary.

The run alternated idle, 4 KiB, 128 KiB, 128 KiB, 4 KiB, and idle,
with 12 seconds per window. It dropped clean Linux pages before each
read, checked every byte, and matched one reply copy of the exact size
to each owner hit. No active window missed, filled, evicted, or
invalidated an entry. Reimport verified all 32 files and the member
digest was unchanged.

| Read size | Hits | Copies into receive space | Copies into a new allocation | Samples at the copy instruction |
| --- | ---: | ---: | ---: | ---: |
| Idle | 0 | 0 | 0 | 0 |
| 4 KiB | 8,336 | 8,336 | 0 | 82 |
| 128 KiB | 4,939 | 4,939 | 0 | 889 |

All 971 samples at that instruction fell inside `Request::copy_for_reply`.
The trace identifies a copy from cache storage into existing FUSE reply
space. It does not measure the cost of sending the buffer to the kernel
or predict the performance of a replacement. The probes add work to
every traced reply and guest CPU steal ranged from 34.2% to 38.0%.

| Evidence | SHA-256 |
| --- | --- |
| Diagnostic runner | `c15db031cd5f0ebee56b380d6c9a919e2d09b638e979f88637f1db63ae8a741e` |
| Mounted read checks | `572f74d680c3d981e5c3fd8d934c51bf1ba3a87dcc43d3e28358e8a3d1243def` |

### Verify the direct whole-file reply on a mount

A private candidate loans the original cache allocation to the
synchronous FUSE reply on a 128 KiB whole-file hit at offset zero.
It uses the existing local read-only, no-atime eligibility rule. The
cache lock is not held during the send. The payload remains charged
until the send returns, even if the cache removes its index first.

A PID-scoped probe counted calls to `Request::copy_for_reply` in the
release and candidate. The same read-only Pool served 64 exact owner
hits at each size on each build. It reported no misses, fills, or
evictions during the measured reads. The final import checked all 32
files and the member digest was unchanged.

| Read size | Release copies | Candidate copies |
| --- | ---: | ---: |
| 4 KiB | 64 | 64 |
| 128 KiB | 64 | 0 |

The probe confirms that the selected path avoids the userspace reply
copy. It does not measure copies in the kernel.

With probes off, the same read-only Pool ran four copy and four loan
arms in this order: copy, loan, loan, copy, loan, copy, copy, loan.
Each arm ran 1,024 reads at each size, with size order reversed in
alternating pairs. All 16,384 reads hit the owner cache and returned
exact bytes, with no fills, evictions, or invalidations during those
reads. The final import checked all 32 files and the member digest was
unchanged. Two focused tests also checked that the reply holds the
original allocation without holding the cache lock and retains its
charge through invalidation or clear until the reply drops it.

The table gives medians across the four runs per arm and size. Owner
CPU and elapsed time cover the full batch. The p95 column takes the
median of each run's application read p95, which excludes page discard.

| Size | Arm | Owner CPU per batch | Elapsed per batch | Read p95 |
| --- | --- | ---: | ---: | ---: |
| 4 KiB | Copy | 1.83 s | 9.16 s | 37.84 ms |
| 4 KiB | Loan | 1.85 s | 8.59 s | 35.41 ms |
| 128 KiB | Copy | 4.81 s | 18.87 s | 50.15 ms |
| 128 KiB | Loan | 6.38 s | 21.25 s | 56.19 ms |

The loan used more owner CPU on 128 KiB hits in three of four pairs.
Both elapsed time and p95 crossed over. The 4 KiB control did not
use the loan and also varied across pairs. With 35.9–39.7% guest CPU
steal, this does not isolate a regression or show a repeatable gain.
Keep the copy path in the released runtime. This trial does not
qualify against OpenZFS or Ceph.

| Evidence | SHA-256 |
| --- | --- |
| Candidate CLI | `0ed6c7a0f05132df5a266693ef493a31be4bd90000b9fe7dc08b7cba8218c597` |
| Trace and mounted read checks | `8463e0918b4b49108e5491e98d005542c9464b252e45931727dd61abb82cfd0f` |
| Uninstrumented comparison | `d6856fa7f5c9861a812f6138070eded3877b928cd61d21474a136455c7041440` |
| Focused tests | `9013411e02cf442a1132ce6268c76c8df6db0680793f77ce2ef8748a4ce1b991` |

#### Repeat the whole-file reply with less host contention

We ran the same uninstrumented comparison twice with the same copy and
loan binaries while the test host's idle CPU burner was paused. Each
run checked 16,384 reads against the expected bytes and owner hit
counters, verified 32 files after read-only reimport, and confirmed
that the member digest and retained charge did not change. Guest CPU
steal across measured batches was 0.56% and 0.78%. Per-batch peaks
were 5.17% and 2.40%.

The table gives medians across the four batches for each path and width
in each run. Each batch contains 1,024 reads.

| Width and path | Owner CPU per batch, first / repeat (ms) | Elapsed per batch, first / repeat (ms) | Read p95, first / repeat (µs) |
| --- | ---: | ---: | ---: |
| 4 KiB, copy build | 58 / 46 | 178 / 139 | 204 / 154 |
| 4 KiB, loan build (still copies) | 42 / 36 | 140 / 136 | 156 / 147 |
| 128 KiB, copy | 394 / 299 | 986 / 735 | 868 / 644 |
| 128 KiB, loan | 495 / 395 | 1,104 / 886 | 1,011 / 834 |

At 128 KiB the loan raised read p95 in all eight pairs and raised owner
CPU and batch elapsed time in seven. The unchanged 4 KiB path still
varied between builds. Keep the copy path. The comparison measures the
complete loan path, not how much each of its steps costs.

| Evidence | SHA-256 |
| --- | --- |
| First run | `b8277854f0750fb0f6c88aecda11b1bd910f51742fd70da93f9e1f2c33489a77` |
| Repeat | `d775c74968804906be772b237a2d8727ef41e156290a59ea78c4d6662441372b` |

### Measure task CPU on warm cache hits

Use `--task-cpu` to compare 4 KiB and 128 KiB hits on the same set of
128 KiB files. Warm the complete files before each timed batch. The
fixture alternates both the carrier and read-size order. Each arm uses
one unpinned reader and checks the returned bytes and cache-hit counts.

```sh
python3 -B validation/owner-cache-scan/concurrent_warm.py TIDEFSCTL SCRATCH \
    --task-cpu --rounds 4 --passes 4
```

The fixture samples the reader's thread CPU clock and, for TideFS, the
owner's process CPU clock around the batch. The reader clock includes
page-drop advice and byte checks. The owner clock counts its whole
process, including work outside the read callback. Neither clock
assigns work by other tasks, including OpenZFS kernel threads. The
TideFS probe counter measures elapsed time and is not a CPU counter.

The Linux guest and binaries match the CPU placement comparison above.
All 7,936 timed reads returned exact bytes from the intended cache,
and all 248 files matched after read-only reimport. The table shows
medians of per-batch averages in microseconds per read. Parentheses
show the range of the four CPU samples.

| Carrier | Width | Reader CPU | Owner CPU | TideFS probe elapsed | Batch elapsed |
| --- | ---: | ---: | ---: | ---: | ---: |
| TideFS | 4 KiB | 330 (115–410) | 541 (330–1387) | 15 | 2640 |
| TideFS | 128 KiB | 1326 (585–2852) | 920 (506–3783) | 401 | 5528 |
| OpenZFS | 4 KiB | 85 (23–614) | — | — | 85 |
| OpenZFS | 128 KiB | 869 (590–1995) | — | — | 869 |

The task clocks reported more CPU time at 128 KiB, but the per-trial
ranges are wide. Batch means include outliers; they do not represent
a typical syscall. TideFS lost 30.6–40.1% of guest-wide ticks to steal
across these batches. Do not subtract these clocks from request latency,
use the OpenZFS reader clock as total filesystem CPU, or attribute the
read-size difference to a particular copy or lock. A profiler or a
controlled comparison that changes one step is needed for attribution.

## Locate time on a confirmed warm hit

On a disposable Linux guest, use the same private `/run` as above and
make tracefs available at `/sys/kernel/tracing`. The fixture creates its
own trace instance, enables two FUSE events, and removes the instance at
exit. It leaves the global trace settings alone.

```sh
python3 -B validation/owner-cache-scan/warm_timing.py TIDEFSCTL SCRATCH --rounds 6
```

Each trial warms a fresh writable import and reads 381 cold files once.
It times the next 127 warm reads with tracing off or on, alternating the
order by round. It checks every read, requires all 127 timed reads to
hit the owner cache, and checks that the scan neither fills nor evicts.
The cache charge must stay unchanged. For traced reads, it matches one
successful FUSE `READ` send/end pair to each `pread` using connection,
request ID, and the monotonic timestamps. It rejects missing pairs,
trace loss, short replies, and mismatched intervals.

Six rounds on `tidefs/tidefs@0c4f748185` and Linux `7.0.0-44-generic`
checked 1,524 timed warm reads, with 762 traced. All 508 files matched
after read-only reimport. The warm cache charge was 16,657,680 bytes.
Times below are medians of the six per-trial percentiles.

| Interval | p50 | p95 |
| --- | ---: | ---: |
| Application `pread`, untraced | 668 µs | 8705 µs |
| Application `pread`, traced | 667 µs | 2002 µs |
| FUSE request send to end | 392 µs | 925 µs |
| Time in `pread` outside that request interval | 285 µs | 559 µs |

The `hit_probe_ns` counter times from the read dispatcher through handle
resolution, the cache lock and lookup, and copying the data into the
reply buffer. It stops before the daemon sends the reply. The counter
averaged 233 µs per hit without tracing and 196 µs with tracing. In the
traced trials, the probe accounted for 12.5% of summed `pread` time, the
FUSE request interval accounted for 51.2% including the probe, and the
time outside the FUSE interval accounted for 48.8%.

The application median was close with and without tracing, but the
per-trial p95 varied from 0.71 to 24.63 ms across the two arms. That
variation does not establish a tracing cost or a tail-latency change.
The request interval includes queueing and daemon work. The rest can
include kernel work and scheduling. This trace does not divide those
costs or measure the owner probe's own p95.


### Separate warm read delivery from daemon processing

Run `python3 -B validation/owner-cache-scan/warm_read_delivery.py TIDEFSCTL SCRATCH`
in the [private mount namespace](#run-the-workload) with tracefs available.
The fixture alternates traced and untraced passes on 32 warm 128 KiB
files. It drops Linux pages for the owner-hit pass and leaves them in
place for the kernel-hit control. The trace matches the FUSE request and
reply by connection and request ID. It requires one daemon `read` of the
request's length and one `writev` on a FUSE descriptor from the reply
thread in that interval. The kernel-hit control must issue no FUSE reads.

Two six-round batches on Linux `7.0.0-44-generic` used the build tested
for `tidefs/tidefs@596efe42de`. Across both batches, 768 reads hit the
owner, 768 hit Linux pages, and 384 owner hits matched the traced
boundaries. Each batch verified all 32 files after read-only reimport.
There were no owner-cache misses, fills, or evictions during timing.

Times are medians of the six round percentiles in each batch, in µs.
The share columns divide summed stage time by summed traced owner-hit
`pread` time in the same batch. Do not add percentiles across stages.

| Traced owner-hit interval | First p50 / p95 | Repeat p50 / p95 | First / repeat share |
| --- | ---: | ---: | ---: |
| `pread` start to FUSE send | 82 / 116 | 84 / 195 | 8.1% / 9.0% |
| FUSE send to daemon receive | 134 / 897 | 151 / 252 | 28.0% / 16.4% |
| Daemon receive to reply submission | 183 / 224 | 178 / 325 | 23.7% / 17.7% |
| Reply submission to FUSE completion | 37 / 54 | 36 / 56 | 2.6% / 3.3% |
| FUSE completion to `pread` return | 204 / 779 | 165 / 283 | 37.5% / 53.5% |

Traced owner-hit `pread` p50 was 648 and 653 µs; untraced p50 was
640 and 663 µs. The untraced Linux-page control was 163 and 240 µs.
The traced owner-hit passes lost 5–37% of guest-wide CPU ticks to steal.
The intervals include scheduling and do not identify how much kernel
CPU, daemon CPU, or host scheduling each used. About 76–82% of summed
traced read time fell outside the daemon receive-to-reply interval.
This points away from cache lookup as the first target for closing the
warm-read gap. It does not show a speedup or qualify an OpenZFS or Ceph
comparison.

#### Attribute the slowest warm hits with less host contention

Run the same fixture with `--files 112 --rounds 8`. For each traced
owner-hit pass, the fixture ranks the 112 exact reads by application
elapsed time and reports the stages of the six slowest. It also counts
how often each stage was the largest interval on those same reads.
This compares stages from the same requests, not independent p95s.

Two batches on Linux `7.0.0-44-generic` used the release build at
`tidefs/tidefs@a3507f9e2a`. They verified 3,584 owner hits, 3,584 Linux
page hits, and all 112 files after read-only reimport in each batch.
The trace matched 1,792 owner hits. Observed guest steal was zero in
both traced owner arms and 0–1.9% across their untraced controls.

| Application p95 (median of eight passes) | First | Repeat |
| --- | ---: | ---: |
| Owner hit, untraced | 470 µs | 475 µs |
| Owner hit, traced | 462 µs | 503 µs |
| Linux page hit, untraced | 299 µs | 249 µs |

| Stage | Share of summed time for the slowest reads, first / repeat |
| --- | ---: |
| `pread` start to FUSE send | 21.8% / 25.6% |
| FUSE send to daemon receive | 13.9% / 10.7% |
| Daemon receive to reply submission | 44.1% / 44.9% |
| Reply submission to FUSE completion | 6.2% / 5.6% |
| FUSE completion to `pread` return | 14.0% / 13.2% |

Daemon receive-to-reply was the largest single interval on 45 of 48
slow reads in the first batch and 44 of 48 in the repeat. Across all
traced owner hits, the probe counter averaged 173 and 165 µs per hit.
It includes handle resolution, the cache lock and lookup, and copying
the data. The counter does not identify which step was slow on a given
read. The next comparison should isolate one cost in that interval
before changing cache policy. This is not a trace-overhead estimate or
a new comparison against OpenZFS or CephFS.

| JSONL evidence | SHA-256 |
| --- | --- |
| First batch | `b98d220bfc6ece20d9759917f42abf064db52ed6ff49ac37c35d2fcda9601873` |
| Repeat | `84faebd782270071a2697a0691d478449edc2937d1b26e4ae03340d4ae84d06c` |

#### Compare 4 KiB and 128 KiB hits on the same files

Run the same fixture with `--files 112 --rounds 8 --compare-widths`.
Each round warms the same set of 128 KiB whole files, then checks
the first 4 KiB or the full 128 KiB. The fixture alternates width
order and trace order. Page-drop advice covers the requested range.
The traced arms match exact reply lengths for owner hits and require
zero FUSE reads for Linux page hits. Timed passes must preserve the
cache charge, with no owner-cache misses, fills, or evictions.

On Linux `7.0.0-44-generic`, two batches with the release build at
`tidefs/tidefs@a3507f9e2a` verified 7,168 owner hits and 7,168 Linux
page hits across both widths. The trace matched 3,584 owner hits.
Each batch verified 112 files after read-only reimport. Guest steal
was zero in the traced owner arms and at most 1.8% in the untraced
owner arms.

Times are medians of eight per-pass percentiles in each batch, in µs.
The probe row is a mean over all traced owner hits, not a percentile.

| Interval | 4 KiB first / repeat | 128 KiB first / repeat |
| --- | ---: | ---: |
| Owner hit `pread` p95, untraced | 115 / 109 | 519 / 458 |
| Owner hit `pread` p95, traced | 119 / 108 | 517 / 455 |
| Linux page hit `pread` p95, untraced | 6.7 / 7.4 | 256 / 256 |
| Daemon receive to reply p50 | 12 / 12 | 166 / 167 |
| Daemon receive to reply p95 | 20 / 16 | 246 / 223 |
| Owner probe mean | 8.4 / 8.1 | 172 / 166 |

Both untraced application p95 and traced daemon p95 rose at 128 KiB
in all 16 pairs. Daemon processing was the largest single interval on
93 of 96 slow 128 KiB hits and 3 of 96 slow 4 KiB hits. Most slow
4 KiB hits spent their longest interval waiting for the daemon to
receive the request or for `pread` to return after FUSE completion.
The Linux page-hit control had a width cost too. Do not subtract its
p95 from the owner-hit p95 or attribute the daemon difference to a
single copy: the probe includes handle resolution, cache lock and
lookup, and reply preparation. This trial changes no runtime behavior.

| JSONL evidence | SHA-256 |
| --- | --- |
| First batch | `0905a5bc6abf5a2f9265f8c0b9ad32c8eb6d153a5ec34651ef9e80472964edab` |
| Repeat | `f0564efe7089b5c3d53b70d1fc2c6de88ce91e966414b1015bde8787c89562d2` |

#### Separate scratch copying from lookup on warm hits

On Linux `7.0.0-44-generic`, a private release build based on
`tidefs/tidefs@8abdd2bfcf` split the existing owner-hit timer into six
intervals. It also checked whether `Request::copy_for_reply` used the
request's existing scratch buffer or allocated an owned fallback.
The paired width fixture ran the uninstrumented build first, then two
instrumented runs, then the uninstrumented build again. Each run had
eight rounds and verified all 112 files after read-only reimport.

The four runs verified 14,336 owner hits and 14,336 Linux page hits.
All 7,168 instrumented owner hits used scratch. The six intervals
sum to the existing probe timer. These are means per instrumented hit,
in µs, for the two runs with kernel tracing off:

| Probe interval | 4 KiB first / repeat | 128 KiB first / repeat |
| --- | ---: | ---: |
| Resolve the handle | 1.37 / 1.29 | 1.88 / 1.68 |
| Plan the read | 0.91 / 1.17 | 0.99 / 0.96 |
| Acquire the cache lock | 0.76 / 0.74 | 0.84 / 0.76 |
| Look up the range | 0.99 / 0.94 | 1.20 / 1.05 |
| Copy into reply scratch | 8.07 / 7.08 | 177.54 / 165.68 |
| Account for the hit | 0.81 / 0.78 | 1.18 / 1.10 |

Copying into scratch accounted for about 97% of measured 128 KiB
probe time, including in the traced arms. The uninstrumented 128 KiB
probe averaged 176 and 173 µs without tracing. Its application p95
was 460 and 477 µs, compared with 521 and 482 µs with the diagnostic
build. Guest steal ranged from zero to 2% in the untraced owner arms.
Treat the breakdown as attribution, not an overhead correction or a
per-request tail estimate. It does not show why the copy took that
long, or qualify another reply path. No probes ship in the runtime.

| JSONL evidence | SHA-256 |
| --- | --- |
| Uninstrumented, first | `d61cf6cc8117332c1874a85470e44228750b6110816bb403aa196ba5e7656436` |
| Uninstrumented, repeat | `3303d58250d3c291639b8a5c1fb6106f151c948d31655b982194078da357a519` |
| Instrumented, first | `b1cda0161c7ba38c54ead73668b404018467a9c2724d090dc975aacf2fbd1409` |
| Instrumented, repeat | `f97bca0bd9b7a7a2e5cce18d5cb609d68811107c7080e7b56910fb28fdf41a97` |

#### Check copy routines outside the mount

Neither explicit `rep movsb` nor 32 KiB `memcpy` chunks consistently
beat the guest's glibc `memcpy` for 128 KiB copies. Keep the mounted
copy unchanged.

Run the standalone control from this directory on x86-64 Linux:

```bash
work=$(mktemp -d)
cc -std=gnu11 -Wall -Wextra -Werror -O3 -fno-builtin-memcpy \
  scratch-copy.c -o "$work/scratch-copy"
"$work/scratch-copy" >"$work/scratch-copy.csv"
```

The control reuses one destination and reads from either one source
or 112 sources. It varies the offsets within a page to model the FUSE
scratch buffer after the request frame. It does not use actual mount
buffers. Each round rotates the routine order. Each timed row averages
1,792 copies; the fixture checks bytes and boundary sentinels outside
the timed loop.

On the Linux `7.0.0-44-generic` Xeon E5-2680 v2 guest with glibc 2.39,
two six-round runs on different guest vCPUs saw at most 0.09% guest
steal. For 128 KiB across 112 sources, glibc took a median **17.8 and
12.0 µs** of thread CPU per copy. Relative to the matching glibc row,
the median `rep movsb` CPU change was **−1.6% and +3.8%**; chunks
changed CPU by **+1.7% and +0.2%**. Each comparison used 72 matched
pairs per run. These standalone times were much lower than the
mounted copy interval above. They do not explain that difference or
predict mounted latency. Neither candidate went to a mounted trial.

| CSV evidence | SHA-256 |
| --- | --- |
| Guest vCPU 4 | `0a9770449c5158802e3c670c34db8d42f77d0f7a9a3b882d83f67ff8d22c0f85` |
| Guest vCPU 6 | `e121a5a7f20e6b704dee68b9c5ceaaca1a6933da763fcdc308db7843b01206e2` |

#### Compare elapsed and CPU time for the mounted copy

In two release diagnostic runs, the CPU time charged to the FUSE
thread accounted for nearly all the elapsed time around the 128 KiB
reply copy. Time waiting to run does not explain the gap between the
mounted interval and the standalone control.

The diagnostic build brackets the unchanged `Request::copy_for_reply`
call with both clocks, then repeats the clock reads without a copy.
The CPU bracket encloses the elapsed bracket. The following values
are means in µs over 896 hits per width and run, with kernel tracing
off. The measured replies all borrow existing receive scratch.

| Interval | 4 KiB first / repeat | 128 KiB first / repeat |
| --- | ---: | ---: |
| Copy elapsed | 7.87 / 7.19 | 182.13 / 168.88 |
| Copy thread CPU | 9.99 / 9.43 | 185.12 / 171.98 |
| Empty elapsed | 0.69 / 0.73 | 0.72 / 0.74 |
| Empty thread CPU | 2.28 / 2.42 | 2.53 / 2.46 |

The 128 KiB means differ by less than 1% after subtracting their
respective empty means. They are separate clocks; the small residual
does not estimate wait time or show how much copy time goes to memory
stalls. The trial does not identify the cause of the slower mounted
copy or establish a per-request tail result.

On Linux `7.0.0-44-generic`, four runs alternated control, diagnostic,
diagnostic, control, using release builds based on
`tidefs/tidefs@8abdd2bfcf`. The untraced 128 KiB application p95
(median of per-pass values) was 461 and 513 µs in the control and
493 and 530 µs in the diagnostic build. Guest steal peaked at 1.6%
in the untraced controls and was zero in the untraced diagnostic
owner arms. Across the four runs, the fixture verified 14,336 owner
hits, 14,336 Linux page hits, and all 112 files on each read-only
reimport. No probes or runtime changes ship.

| JSONL evidence | SHA-256 |
| --- | --- |
| Control, first | `973b8c739dc7441e5d6df22b5a7f84f8724004132b1582c08bf6e99209c162f7` |
| Control, repeat | `0cac52924505edfe278127f83130132931ae4517989b257739c042004b94127f` |
| Diagnostic, first | `087c2d5e5cab8e3000249e7fd84c6d2822e25fb4d9741e89898d59e8b7bb6e86` |
| Diagnostic, repeat | `3ab33d253c4cd4de1eef173421555d767e44efa9006e126d0b841aee89679416` |

#### Repeat the copy on the same mounted buffers

An immediate second 128 KiB copy into the same FUSE scratch took
8–9 µs, versus 169–188 µs for the first. Both copies used the same
compiled `memcpy` call, source, destination, and length. The diagnostic
sent only one reply. The result shows that touching the buffers changes
the cost of the next copy; it does not distinguish source from destination
or identify the hardware mechanism.

On Linux `7.0.0-44-generic`, the four release diagnostic runs used one
copy, two copies, two copies, then one copy, based on
`tidefs/tidefs@8abdd2bfcf`. The table shows elapsed means in µs
across 896 hits per width and run, with kernel tracing off:

| Interval | 4 KiB first / repeat run | 128 KiB first / repeat run |
| --- | ---: | ---: |
| Copy in one-copy control | 8.52 / 7.53 | 174.93 / 169.06 |
| First in two-copy build | 10.22 / 7.54 | 187.73 / 168.68 |
| Second in two-copy build | 0.90 / 0.91 | 8.96 / 8.33 |
| Empty clock bracket (two-copy build) | 0.75 / 0.77 | 0.79 / 0.71 |

The second 128 KiB copy was faster by both clocks in all 16 untraced
passes; the diagnostic guest recorded no steal in those arms. Adding
the second copy did not improve application p95: the one-copy control
had 489 and 498 µs, versus 601 and 508 µs with two copies. These are
medians of per-pass values, not measurements of the copy tail.

The fixture checked 14,336 owner hits and 14,336 Linux page hits over
the four runs. It matched one FUSE reply per traced owner hit, required
zero FUSE reads for traced page hits, and checked all 112 files after
each reimport. The second copy stays out of runtime.

| JSONL evidence | SHA-256 |
| --- | --- |
| One copy, first | `65bdc91c469cada26c57cf9f0f836e949422312030120af605d45ab0c556b4ad` |
| One copy, repeat | `081d6d59b5471f4b3e50de7248ae8c7ef9b448f181da8a0d6930f9f0178277bc` |
| Two copies, first | `5ab8fdb83b67f8f8f035d929c3b256647a7e104af4e35139d57989854b50580c` |
| Two copies, repeat | `3d0f6685211ccd984f2b3c53e21f99f98c39c0f9b54c30fbb86c5b5baa2f17b9` |

#### Separate source reads from scratch writes

Reading the source before the copy made the 128 KiB copy much shorter,
but it did not consistently reduce total time. Writing to scratch
first left most of the copy cost in place. Keep both touches out of
the shipped path.

A single private release diagnostic based on `tidefs/tidefs@8abdd2bfcf`
ran four modes in order and then in reverse. Each mode sent one reply
using the same copy call and resident source. The diagnostic read one
source byte, wrote one scratch byte, or did both at 64-byte strides
and at the end of the range. The copy overwrote every scratch byte
before reply. The no-touch mode measured the same timing boundaries.

Results below are for 128 KiB with tracing off on Linux `7.0.0-44-generic`.
Times are in µs. Stage means include all 896 hits per run. Application
p95 is the median of eight per-pass values.

| Mode | Touch mean, first / repeat | Copy mean | Combined mean | `pread` p95 |
| --- | ---: | ---: | ---: | ---: |
| No touch | 0.9 / 0.7 | 287 / 216 | 288 / 217 | 685 / 581 |
| Source only | 214 / 234 | 10.0 / 10.6 | 224 / 244 | 615 / 662 |
| Scratch only | 8.3 / 7.9 | 247 / 213 | 255 / 221 | 635 / 576 |
| Source then scratch | 229 / 217 | 9.7 / 9.4 | 239 / 226 | 659 / 599 |

No mode improved both combined time and application p95 in both
runs. Guest steal peaked at 4.8% in the untraced arms. The no-touch
baseline shifted between runs, so use the result to identify the
source-side cost, not to rank small p95 differences. The runs checked
28,672 owner hits and 28,672 Linux page hits, with no fills or
evictions in the timed passes. Each run checked all 112 files after
read-only reimport. This trial changes no runtime behavior.

| JSONL evidence | First SHA-256 | Repeat SHA-256 |
| --- | --- | --- |
| No touch | `16d97cb2266c014bb754460919b17f017efc9ccbef38f568fc7ccd22953211ff` | `5a5de78b2c1e6e2b4a6c2ad7f3bbc0ec3d9e687f821b5ae807d13b44564578ac` |
| Source only | `faaff2d1fae8d734418ab85767d230c5684b4144f4524572958fea9b6a23a8fc` | `d7894876cde407aea881e5c468060d6ff86d6e68cff6d6840dfb42a14362b416` |
| Scratch only | `3fda977b287c06eed75403330f43f9677f9e7fd25b962a3ecac38bbb3507d518` | `c5cdc69872af540e893265d4ed02463853e98db9194f5f45f75e95f8c0068379` |
| Both | `6770f50b39840eaeb2a4db9bf5cfe91e89bb54909cfbdf445025286f4079cdc4` | `a330bcfe58d010af497a3d0f097adc87a00f59fbc876d63b3f560f1596da04a4` |

#### Overlap source prefetch with copying

Keep the stock reply copy. A tiled copy with source hints used less
owner CPU than stock in both runs, but it increased application p95
in the repeat. Tiling without hints also failed to improve p95 twice.

A single private release build based on `tidefs/tidefs@8abdd2bfcf`
compared the stock copy, a copy in 4 KiB tiles, and the same tiled
copy with hints for every 64-byte stride in the next source tile.
Only 128 KiB borrowed-scratch replies took the tiled path. Smaller
replies kept the stock copy. The trial ran the three modes in order,
then in reverse, on x86-64 Linux `7.0.0-44-generic`.

The table shows untraced 128 KiB results in µs. Application p95 is
the median of eight per-pass values. The owner CPU clock measures
the whole owner process during each pass, divided by its 112 hits.

| Mode | `pread` p95, first / repeat | Owner CPU per hit | Owner probe mean |
| --- | ---: | ---: | ---: |
| Stock | 733 / 589 | 387 / 339 | 276 / 232 |
| Tiled | 582 / 655 | 276 / 342 | 207 / 236 |
| Tiled with hints | 652 / 675 | 320 / 314 | 229 / 227 |

The hinted mode also failed to beat the unhinted tiled mode on p95
in either run. The stock p95 shifted between runs even with no
reported guest steal in the untraced 128 KiB arms. The fixture checked
21,504 owner hits and 21,504 Linux page hits, with no fills or evictions
in the timed passes, and verified all 112 files after each read-only
reimport. The 4 KiB control used the same copy in every mode. This
trial changes no runtime behavior.

| JSONL evidence | First SHA-256 | Repeat SHA-256 |
| --- | --- | --- |
| Stock | `dfadfc399501cf5bedc56efe96c33c0253dd9382ef2ac73c8e1b0a7223fe72f0` | `f49c1e3081723219dea6d3c968a34ecf3fa2e2e801a6e79efe558393d2fa683f` |
| Tiled | `16f8b1321717e6e3954e0a21be645adaa7aa3b950f015c22342ba3448464cece` | `2c9be38254e6a9c5c88554b46c2b9f1f6eb71acd74beb20846306fd8f212cce5` |
| Tiled with hints | `4a62f55cf88bcb4d36838a1b3c2066516b8e05677ab372a5ee7c4fe58e12a0a4` | `27bf3c439c73da946505426a1ff61a9ffb57c469c56dbe0c3c8b69c4f534fa24` |

### Distinguish scheduler delay from blocked time

Add `--schedule` to the warm timing command to trace `sched_switch`
and `sched_wakeup` in the fixture's trace instance. The fixture tracks
the reader and the daemon threads present when capture starts. It
attributes daemon time to the thread that ends each matched FUSE
request. A reply from an untracked thread fails the trial. A thread's
state before its first decisive event stays unknown.

Six more paired rounds checked 1,524 exact warm hits and 508 files
after read-only reimport, on the same TideFS build and kernel. The
median application p50 was 657 µs without tracing and 632 µs with
tracing. The median of the per-trial p95s was 3.55 ms without tracing
and 0.78 ms with tracing. This variation does not establish a tracing
effect.

The table divides summed intervals across the 762 traced reads.
`Running` means the task was scheduled on a CPU. `Runnable` means it
could run but was off CPU. `Blocked` runs from a blocking switch-out
until wakeup. Each row uses its own denominator. Do not add rows:
the reader and reply thread can be in different states at the same time.

| Task and interval | Running | Runnable | Blocked | Unknown |
| --- | ---: | ---: | ---: | ---: |
| Reader inside the FUSE interval | 6.4% | 0.0% | 93.6% | 0.0% |
| Reader outside the FUSE interval | 32.8% | 1.7% | 65.5% | 0.0% |
| Reply thread inside the FUSE interval | 53.6% | 2.3% | 44.0% | 0.2% |

The reader spent 1.0% of total sampled `pread` time waiting while
runnable. The reply thread spent 2.3% of the FUSE request interval
in that state. Its blocked interval may include waiting for the request.
The trace does not identify what woke the reader, count CPU work by
threads other than the final reply thread, or measure host vCPU
scheduling. The low guest runnable share does not explain the larger
blocked intervals.


## Compare owner cache admission with and without page-drop advice

Use the same disposable guest and tracefs setup as the warm timing
fixture. The comparison rotates four cases. It exports the Pool before
switching the host RAM policy in its private `/run`.

```sh
python3 -B validation/owner-cache-scan/cache_treatment.py TIDEFSCTL SCRATCH --rounds 4
```

Each trial imports the same writable Pool afresh, reads the 127 hot
files three times, scans 381 cold files once, and times the return to
the hot set. In the page-drop cases, the reader advises Linux to drop
the file's clean pages before each read. The other cases omit this
advice in all phases. The fixture checks the owner admission and bytes
and matches FUSE requests to return reads. It counts owner activity
and charged bytes between phases.

Four rounds on `tidefs/tidefs@0c4f748185` and Linux `7.0.0-44-generic`
checked 2,032 timed return reads and 508 files after read-only reimport.
Times are medians of four per-trial percentiles. FUSE request counts
cover all four return passes in each case.

| Owner cache | Page-drop advice | Return FUSE requests | Application p50 / p95 | FUSE interval p50 / p95 |
| --- | --- | ---: | ---: | ---: |
| Reserved | Yes | 508 | 1.99 / 22.34 ms | 0.46 / 6.17 ms |
| Bypassed | Yes | 508 | 1.84 / 27.78 ms | 1.36 / 20.11 ms |
| Reserved | No | 0 | 0.24 / 1.84 ms | None |
| Bypassed | No | 0 | 0.30 / 2.20 ms | None |

With page-drop advice, all 508 reserved return reads hit the owner and
all cold fills bypassed. Reserving the cache shortened the median
FUSE interval in three of four rounds. Application p50 varied across
rounds and the reserved aggregate p50 was higher than the bypassed
p50. This run does not establish an end-to-end speedup. Host RAM
admission also changes other cache budgets, so it does not isolate a
single copy or lookup. The comparison does not control lower-layer
page residency or measure cold-media latency.

Without page-drop advice, neither case sent a FUSE read on return.
The reserved owner saw the first warm pass fill 127 files and no owner
hits on the next two passes. It made 381 fills and evictions during
the cold scan. Its charge stayed at 16,657,680 bytes, so charged bytes
alone did not reveal the turnover. This trial did not drop the Linux
pages after the scan to test whether those evictions would affect a
later read.


### Drop Linux pages only after the scan

Add `--post-scan-drop` to the same mounted fixture to compare what the
reserved owner cache retains after a scan. The four cases combine two
warmup and scan treatments with two return targets. One treatment
keeps Linux pages through warmup and the scan. The other gives page-drop
advice throughout. Both give page-drop advice for the two timed return
passes. Each trial starts from a fresh import and returns to either the
original 127 files or the last 127 scan files. Testing the targets on
separate imports prevents one return pass from changing the other's
cache state.

Four rounds on `tidefs/tidefs@0c4f748185` and Linux `7.0.0-44-generic`
checked 4,064 timed reads, each matched to a successful FUSE request.
All 508 files matched after read-only reimport. The visible owner
charge stayed at 16,657,680 bytes in all cases. With Linux pages left
in place during warmup, the owner saw no hits on the two repeat passes
and replaced 381 entries during the scan. With page-drop advice during
warmup, the owner saw 254 hits before the scan and bypassed all 381
cold fills.

The table shows owner hit counts per trial and the medians of four
per-trial timing percentiles for the first return. Application p95s
varied, so use the counts to distinguish residency from latency noise.

| Page-drop advice before return | Return target | First / repeat owner hits | First `pread` p50 / p95 | First FUSE p50 / p95 |
| --- | --- | ---: | ---: | ---: |
| No | Original | 0 / 127 | 1.55 / 3.77 ms | 1.31 / 1.78 ms |
| No | Tail | 127 / 127 | 0.69 / 7.88 ms | 0.44 / 5.09 ms |
| Yes | Original | 127 / 127 | 0.81 / 18.48 ms | 0.44 / 5.65 ms |
| Yes | Tail | 0 / 127 | 1.59 / 7.80 ms | 1.33 / 1.81 ms |

The first return to a missing set made 127 fills and 127 evictions.
That pass restored the original files after Linux had served repeat
warmup reads. In the control, it admitted the returning scan tail
instead. The result shows the cost of the missing reuse signal and the
value of the entries that replaced the original set. It does not show
that preserving first-touch entries would improve both workloads.


### Compare same-size buffer recycling

Use `--baseline BASELINE` with `--post-scan-drop` to compare two TideFS
builds on the same Pool. For each workload, the fixture alternates which
binary imports the Pool first. It times the scan and both return passes.

The prototype at `tidefs/tidefs@8b63c4eb` reused a removed complete-file
allocation for an equal-size, locally funded fill. The control was
`tidefs/tidefs@0c4f748185`. Both builds ran four rounds on Linux
`7.0.0-44-generic`. The fixture matched 8,128 timed reads to FUSE replies
and verified all 508 files after read-only reimport. Each pair had the
same cache activity apart from the timing and reuse counters, and the
same 16,657,680-byte charge. The prototype recycled 4,064 allocations
across the scans and first returns.

Values are medians of four per-trial `pread` percentiles, in ms. The
first return column excludes the repeat pass. Each cell shows
control → prototype.

| Drop during warmup and scan | Return target | Scan p50 / p95 | First return p50 / p95 |
| --- | --- | ---: | ---: |
| No | Original | 1.51 / 1.84 → 1.52 / 2.67 | 1.52 / 1.90 → 1.51 / 6.64 |
| No | Tail | 1.53 / 10.97 → 1.51 / 2.43 | 0.64 / 0.84 → 0.62 / 0.74 |
| Yes | Original | 1.49 / 3.04 → 1.50 / 8.60 | 0.62 / 0.75 → 0.62 / 0.95 |
| Yes | Tail | 1.50 / 2.63 → 1.49 / 2.00 | 1.50 / 1.60 → 1.51 / 1.63 |

The prototype passed the byte and charge checks but did not show a
consistent latency gain. For the original set warmed with Linux pages
in place, the first return p50 stayed near 1.51 ms and p95 rose from
1.90 to 6.64 ms. This comparison does not isolate an allocator cost
from other variance on the guest. Keep the runtime prototype off
`master`; the fixture remains available for more comparisons.


### Measure refill victim pricing

Time the existing planner before spending budget or evicting an entry.
The diagnostic build at `tidefs/tidefs@9cc94eea` added counters around
`refill_victim_bytes` and `fill_shape`. The planner predicts the bytes
the clock would remove. It does not prepare tables, grant budget, or
execute the eviction. The fill timer includes the planner, copy, and
fill bookkeeping. Neither timer measures time waiting for the cache
lock or performing the underlying filesystem read.

Use the diagnostic build and `tidefs/tidefs@0c4f748185` as the control.
Run each command in its own [private mount namespace](#run-the-workload)
with a fresh `/run/tidefs`. Both commands alternate which build runs
first for each workload. The diagnostic counters appear in the JSON
rows when the build provides them.

```sh
python3 -B validation/owner-cache-scan/mixed-byte.py CONTROL SCRATCH --candidate DIAGNOSTIC --unequal-tail
python3 -B validation/owner-cache-scan/cache_treatment.py DIAGNOSTIC SCRATCH --baseline CONTROL --post-scan-drop
```

Four paired rounds on Linux `7.0.0-44-generic` checked 35,976 timed reads,
including 8,128 traced uniform return reads, and 1,076 file comparisons
after read-only reimport. The builds agreed on hit, fill, and eviction
counts and charged bytes in every pair. The weighted fixture also
matched the residency breakdown. No new timing code runs on `master`.

This table includes phases that searched for victims. Mean planner time
uses the total number of calls. Each share divides the summed planner
time by the corresponding summed time in the diagnostic build.

| Workload and phase | Victim searches | Mean planner time | Share of fill time | Share of `pread` time |
| --- | ---: | ---: | ---: | ---: |
| Uniform, Linux pages kept through scan, original target: scan | 1,524 | 1.29 µs | 1.67% | 0.028% |
| Uniform, Linux pages kept through scan, original target: return | 508 | 3.13 µs | 1.24% | 0.060% |
| Uniform, Linux pages kept through scan, tail target: scan | 1,524 | 1.36 µs | 0.40% | 0.017% |
| Uniform, page-drop advice throughout, tail target: return | 508 | 1.47 µs | 2.08% | 0.029% |
| Equal-size mixed set: scan | 120 | 2.06 µs | 3.96% | 0.027% |
| Equal-size mixed set: scan return | 503 | 1.35 µs | 2.02% | 0.030% |
| Unequal-size tail: scan return | 508 | 1.30 µs | 1.99% | 0.081% |

The planner did not run on the measured all-hit returns or on the
scans that bypassed every fill. Removing all measured planner time
would save less than 0.1% of summed application read time in these
phases, even if nothing else changed. The clocks and counters can add
time, and the paired application timings varied. This measurement is
not a latency bound for a larger or more fragmented cache. It gives
no reason to change victim order or add planner state for this load.


## Check long-scan protection and reuse

On the same Linux guest and with the same Pool and dataset limits, run
TideFS at `tidefs/tidefs@f6b943115` without `--verify-protection`, then
run the build that requires exact reuse with that option. Each build
runs two short and two long trials in short, long, long, short order.

| Scan length | Warm hits on return, before → after | Return p50, before → after | Return p95, before → after |
| --- | ---: | ---: | ---: |
| 127 | 127 → 127 | 0.84 → 0.65 ms | 1.35 → 4.34 ms |
| 381 | 0 → 127 | 1.84 → 0.78 ms | 3.83 → 1.08 ms |

Hits are counts per trial. Latencies are medians of the two per-trial
percentiles. The two candidate short-scan return p95s were 0.86 and
7.83 ms, so the short-scan timing does not establish a steady change.

In each long trial, the candidate bypassed all 381 cold fills instead
of admitting 254 after the first 127. Its return pass needed no fills
or evictions. On the same mount, all 127 reused scan-tail files then
entered with 127 evictions and hit on the following pass. Pool and
mount counters agreed. Both builds retained 16,657,680 charged bytes.
This comparison isolates the TideFS policy change. It does not rerun
OpenZFS or CephFS or establish a cross-filesystem performance ranking.


## Interleave a scan with warm reads

Run `python3 -B validation/owner-cache-scan/interleaved.py TIDEFSCTL SCRATCH`
in the [same private mount namespace](#run-the-workload). The fixture
opens two writable Pools with separate cache reservations. It fills
and warms 127 complete 128 KiB copies in the first Pool. Then it revisits
all 127 files after each of nine batches. The idle control runs no
scan. The other cases read 127 new 128 KiB files per batch, either in
the hot Pool or in the second Pool. Only one reader runs at a time.
Each read uses random access advice and drops that file's clean kernel
pages before `pread`, which the fixture times on its own.

One six-round run on Linux `7.0.0-44-generic` used
`tidefs/tidefs@6b0ee7b8c3`. The fixture checked 20,574 timed hot reads,
13,716 scan reads, and 2,286 hot files after read-only reimport. Every
timed hot read hit the owner cache. The hot Pool kept 16,657,680 charged
bytes in every batch. In each same-Pool trial, the owner bypassed 1,143
cold fills and evicted no files. The peer Pool recorded 1,143 fills and
1,016 evictions per trial without changing the hot Pool's sampled
counters or charge during its scan batches. The fixture also checked
that each Pool's activity and residency agreed with its mounted dataset.

Each cell gives the median of 27 per-batch `pread` p50 and p95 values,
in milliseconds, for each half of the run. The fixture measures
alternating batches, not simultaneous
read throughput or tail latency under concurrent load. They do not rank
TideFS against OpenZFS or CephFS for this workload.

| Scan placement | Rounds 1–3 p50 / p95 | Rounds 4–6 p50 / p95 |
| --- | ---: | ---: |
| No scan | 0.68 / 4.88 | 0.68 / 7.73 |
| Same Pool | 0.64 / 6.40 | 0.66 / 5.88 |
| Other Pool | 0.65 / 3.68 | 0.66 / 9.88 |


## Read during a simultaneous scan

Run `python3 -B validation/owner-cache-scan/simultaneous.py TIDEFSCTL SCRATCH`
in the [same private mount namespace](#run-the-workload). The workload
mounts two disposable writable Pools. In each trial it warms 127 complete
128 KiB copies in the first Pool, then runs 27 passes over those files.
A separate reader scans 1,143 distinct 128 KiB files on the same Pool or
the other Pool. The no-scan control skips that reader. The fixture records
`pread` intervals to count overlap, with kernel page-drop advice outside
the timed interval. A third worker samples both Pools in all three cases.

Six rotated rounds at `tidefs/tidefs@2f1f8adf99` on Linux
`7.0.0-44-generic` checked 61,722 timed warm reads, 13,716 scan reads,
and 2,413 files after read-only reimport. The warm Pool held 16,657,680
charged bytes in every trial, with no fills or evictions during the
measured reads. In one same-Pool trial, the owner logged two more hit
callbacks than warm reads and served 36,864 fewer hit bytes than the
application read. The fixture reports the counts and bytes separately
because an application read is not necessarily one owner probe.

The same-Pool scan bypassed all 1,143 cold fills per trial. When the
scan ran on the other Pool, that Pool admitted 1,143 fills and evicted
1,016 copies per trial without evicting any warm copies. Warm reads
with measured scan overlap totaled 11,055 in the same-Pool case and
12,499 in the other-Pool case.

The latency table gives medians of the three per-trial percentiles in
each half of the run. The overlapping subset includes only warm reads
whose `pread` interval intersected a cold `pread`. Timings include
status polling and scheduling on this guest. The split shows run
variation; this is not a service-level latency bound or a comparison
against another filesystem.

| Scan placement | All warm p50 / p95, rounds 1–3 | All warm p50 / p95, rounds 4–6 | Overlap p50 / p95, rounds 1–3 | Overlap p50 / p95, rounds 4–6 |
| --- | ---: | ---: | ---: | ---: |
| No scan | 1.10 / 23.06 ms | 0.75 / 3.45 ms | N/A | N/A |
| Same Pool | 1.14 / 22.56 ms | 0.92 / 6.70 ms | 1.62 / 33.09 ms | 1.34 / 10.07 ms |
| Other Pool | 1.12 / 15.33 ms | 0.86 / 3.53 ms | 1.27 / 21.59 ms | 0.89 / 4.03 ms |

The status table counts only CLI calls whose intervals overlapped either
reader. It separates `owner_busy` replies from successful status replies
that did not have a complete read-cache sample. On complete samples the
fixture checked Pool and dataset activity and residency for agreement.
The latency includes the CLI process and is not the time spent inside the
read-cache sampler.

| Scan placement | Pool queried | Complete / busy / incomplete | Status median / p95 |
| --- | --- | ---: | ---: |
| No scan | Warm | 81 / 8 / 11 | 373 / 1269 ms |
| No scan | Other | 84 / 14 / 0 | 261 / 1065 ms |
| Same Pool | Warm | 77 / 37 / 9 | 355 / 1077 ms |
| Same Pool | Other | 107 / 14 / 0 | 288 / 1036 ms |
| Other Pool | Warm | 109 / 8 / 10 | 269 / 850 ms |
| Other Pool | Other | 87 / 34 / 2 | 247 / 687 ms |


### Watch either Pool during a cross-Pool scan

Run the comparison in the [private mount namespace](#run-the-workload):

```sh
python3 -B validation/owner-cache-scan/cross_pool_watch.py TIDEFSCTL SCRATCH
python3 -B validation/owner-cache-scan/cross_pool_watch.py TIDEFSCTL SCRATCH --reverse
```

Two writable FUSE Pools run in separate owner processes with one host
cache reservation each. In each round, compare the warm reader alone
with three arms that run the same concurrent scan: no watch, a persistent
20 ms activity-only watch on the warm Pool, and the same watch on the
scanning Pool. Rotate the four arms and reverse the starting order for
the second run. Seed each image once per run and reimport both Pools for
each arm. The watch starts before the measured reads; the control arms
make no status calls during them.

Each arm reads 127 warm 128 KiB files 27 times. The scanning reader
reads 1,143 distinct 128 KiB files once. Check returned bytes in both
readers and recheck all files after a fresh read-only import. Time
`pread` without page-drop advice or file open, and record overlap with
cold `pread` separately. Report partial cache samples and skipped polls
separately. The watch reports activity and admission; one-shot cache-only
status before and after each arm checks byte charges and residency.

Two four-round runs on Linux `7.0.0-44-generic` used the release CLI
with the runtime of `tidefs/tidefs@5fd770b8f9`. Guest CPU steal was
0.20% and 0.17%. The runs verified 109,728 warm reads and 27,432 scan
reads, with 75,814 warm `pread` intervals overlapping a cold `pread`.
The warm owner recorded one hit per read and the exact sum of hit bytes.
It retained 16,657,680 charged bytes without filling or evicting any
copies during the measured reads. The scanning owner recorded 1,143
fills and 1,016 evictions per scan. Each run verified all 1,270 files
after a read-only reimport.

Each cell gives the median ratio across four paired rounds. A ratio
above 1 means slower warm reads. The scan raised warm p95 in all eight
rounds without changing warm residency. The added watch cost varied
between runs, even though both watches produced about 49–50 rows per
second. These timings do not isolate the cause of the scan slowdown or
establish a safe polling interval.

| Workload versus control | Warm p95, first / reverse | Warm p99, first / reverse |
| --- | ---: | ---: |
| Scan with no watch versus warm reader alone | 1.16 / 1.12 | 1.12 / 1.17 |
| Watch warm Pool versus scan with no watch | 1.02 / 1.00 | 1.06 / 1.11 |
| Watch scanning Pool versus scan with no watch | 1.13 / 0.99 | 1.34 / 1.04 |

The warm watch withheld cache activity in 190 of 1,016 rows. The scan
watch withheld it in 44 of 1,034 rows. The emitted rows reported no
skipped polls for either owner contention or a full listener queue.
This test did not change cache or sampling policy.

| Evidence | SHA-256 |
| --- | --- |
| Release CLI | `8ce58426893878c8c795bd3d05ab18ea7f9ab40819cce5805e812104a6dc420c` |
| First run | `8f387b73a9f1abc18f44e109a97bc081bef518083407ac6554bc0ecaafd4e7ce` |
| Reverse run | `2e92a6c7e9e028503f100ca2e613df6b87e72f4c1c9494b6fa9afa13fa43cc52` |

### Retry a busy activity sample once

Run the [cross-Pool watch comparison](#watch-either-pool-during-a-cross-pool-scan)
against a stock owner and a trial owner from the same base. The trial
releases the registry and table locks, requests a 50 µs sleep in the
status thread, then attempts a fresh activity-only observation. This
happens only when all missing live read samples were busy and retirement
was complete. The trial replaces the whole report only if it recovers
read activity without losing complete GETATTR activity. It adds no
foreground counter writes. Full and cache-only status do not retry.

The paired runs used the runtime of `tidefs/tidefs@5fd770b8f9` on Linux
`7.0.0-44-generic`. Run stock, trial, trial with reversed arm order, and
stock with reversed arm order. Each run has four rounds. All four runs
kept the warm owner at 16,657,680 charged bytes and matched 219,456 warm
reads to the exact owner hit counts and bytes. The fixture checked 54,864
scan reads and reopened all 1,270 files per run after read-only reimport.
Guest CPU steal was 0.17–0.20%.

| Watch target | Incomplete stock rows | Incomplete trial rows | Warm p95 ratio, first / reverse | Warm p99 ratio, first / reverse |
| --- | ---: | ---: | ---: | ---: |
| Warm Pool | 211/1,008 | 40/1,040 | 1.09 / 1.03 | 1.24 / 0.94 |
| Scanning Pool | 48/1,026 | 4/1,047 | 1.02 / 0.97 | 1.05 / 1.05 |

Ratios are medians of the four paired trial-to-stock ratios for each
run. Without a watch, the warm p95 ratios were 0.98/1.02 for the warm
reader alone and 0.98/0.92 with the concurrent scan. With a watch on
the warm Pool, its p95 rose in five of eight paired rounds. The retry
improved coverage in all eight, but did not meet the foreground latency
criterion. Keep the existing single observation; the timing data does
not identify the cause of the higher p95.

| Evidence | SHA-256 |
| --- | --- |
| Stock release CLI | `8ce58426893878c8c795bd3d05ab18ea7f9ab40819cce5805e812104a6dc420c` |
| Trial release CLI | `3927901d7ff0f4d727f43d0d1d58056b87d744544bfff288793ed49d35df4916` |
| Stock, first run | `8c5405c50650dc18bc0e5d20d9e380dc9a7c9c6b4bfe401308faeda920be9d6c` |
| Trial, first run | `f64ca368f4906a5164c3b38755d6e01bbfbed8ff540647f93519c2c138ae3076` |
| Trial, reverse run | `f6c41603228e460451d29cc49c703c0f7d2586c81ea4ee3fab362a37f1ce1ea9` |
| Stock, reverse run | `4e6149721f8b37aac77a0ad25f1bf6503d11b89b23571d8bb90691d362476301` |

### Locate warm-read delay during a cross-Pool scan

Run the workload in the [private mount namespace](#run-the-workload):

```sh
python3 -B validation/owner-cache-scan/cross_pool_delay.py TIDEFSCTL SCRATCH
python3 -B validation/owner-cache-scan/cross_pool_delay.py TIDEFSCTL SCRATCH --reverse
```

Keep both watches off. Compare the warm reader alone with the same
reader during a cold scan on a separate writable FUSE owner. Run both
workloads with and without tracing, rotate the four arms, and reverse
their order in the second run. Join the warm `pread` to its FUSE
request, daemon receive, and reply submission. Trace the reader and
the thread that completes the request. The fixture rejects dropped
events and ambiguous replies rather than guessing which request ran.

Two four-round runs on Linux `7.0.0-44-generic` used the release CLI
with the runtime of `tidefs/tidefs@5fd770b8f9`. The fixture verified
109,728 warm reads and 18,288 cold reads. It matched every warm read to
the expected owner's hit count and bytes, and joined 54,864 warm FUSE
requests. Of those, 24,920 overlapped a cold `pread`. The warm owner
retained 16,657,680 charged bytes without filling or evicting any
copies during the measured reads. Each run checked 1,270 files after
read-only reimport. Guest CPU steal was 0.15% in each run.

The table gives the median of four per-round p95s in µs. Cells list
first run / reverse run. Do not add percentiles from separate stages.

| Interval | Warm reader alone | Cold scan on another Pool |
| --- | ---: | ---: |
| Untraced warm `pread`, all reads | 539 / 546 | 592 / 615 |
| Traced warm `pread`, all reads | 590 / 541 | 686 / 629 |
| Traced warm `pread`, overlapping reads | N/A | 683 / 633 |
| FUSE send to daemon receive | 96 / 104 | 69 / 67 (overlap) |
| Daemon receive to reply submission | 295 / 275 | 343 / 320 (overlap) |
| FUSE completion to `pread` return | 78 / 74 | 150 / 141 (overlap) |

The median paired untraced `pread` p95 rose 11% and 12%, higher in
seven of eight rounds. The traced p95 rose 24% and 16%, so use the
untraced readings for the size of the slowdown. Unlike the same-owner
scan, FUSE send-to-receive did not grow. The reply thread spent an
average of 227 / 217 µs scheduled on a CPU inside the FUSE interval
without the scan, and 272 / 251 µs on overlapping reads. It averaged
about 8 µs ready but off CPU in both conditions. This trace does not
identify the cause of the extra time on CPU or trace member I/O. It
does not justify a scheduling or cache policy change.

| Evidence | SHA-256 |
| --- | --- |
| Release CLI | `8ce58426893878c8c795bd3d05ab18ea7f9ab40819cce5805e812104a6dc420c` |
| First run | `ca0b6cda8b05c65fdbf9a625030046a7501efc201919696d992f981471aeb9b6` |
| Reverse run | `247ac519d66e5f8e385f8963edfde56d0ac5983b27935cf2439df8359b9fb01f` |

### Compare the cross-Pool scan with tmpfs

In the [private mount namespace](#run-the-workload), use a directory
on tmpfs for `SCRATCH`. Keep tracing and watches off:

```sh
python3 -B validation/owner-cache-scan/cross_pool_delay.py TIDEFSCTL SCRATCH --tmpfs-rate 64
python3 -B validation/owner-cache-scan/cross_pool_delay.py TIDEFSCTL SCRATCH --tmpfs-rate 64 --reverse
```

Compare a warm reader alone, a separate TideFS scan, a paced tmpfs
scan, and an unpaced tmpfs scan. Both tmpfs arms read the same 1,143
files at 128 KiB per file as the TideFS arm, with the same advice and
exact byte checks. The benchmark mounts the second TideFS owner in
all four arms but leaves its payload cache empty outside the TideFS
scan arm. The scanner runs in a thread of the same Python process as
the warm reader in all three scan arms.

Two four-round runs used the same release CLI and kernel as the
[FUSE stage comparison](#locate-warm-read-delay-during-a-cross-pool-scan).
They checked 109,728 warm reads and 27,432 scan reads. The warm owner
reported an exact hit count and byte total, and kept all 16,657,680
charged bytes without filling or evicting any copies. Each run also
verified 1,270 TideFS files after read-only reimport. Guest CPU steal
was 0.16% and 0.22%.

The p95 columns list medians of four per-round values in µs. The
ratios compare each arm with idle in the same round before taking
the median. Cells list first run / reverse run.

| Background | Scan range, MiB/s | Warm `pread` p95, all reads | Warm `pread` p95, during scan window | Paired p95 ratio to idle |
| --- | ---: | ---: | ---: | ---: |
| None | N/A | 542 / 664 | N/A | N/A |
| TideFS | 52–58 / 45–59 | 651 / 727 | 652 / 733 | 1.27 / 1.21 |
| Paced tmpfs | 64 / 64 | 723 / 987 | 733 / 1,075 | 1.34 / 1.54 |
| Unpaced tmpfs | 112–161 / 76–159 | 911 / 1,122 | 1,124 / 1,354 | 1.68 / 1.65 |

The paced tmpfs scan raised p95 in every round. A second TideFS owner
does not have to serve reads to reproduce the slowdown in this
benchmark. Pacing matches the order of magnitude of the scan rate,
not the time spent in each read or in the kernel. The warm reader and
scanner also share the Python interpreter, so the results do not
separate interpreter contention from contention elsewhere on the
host. They do not measure an intrinsic tmpfs or TideFS overhead.

| Evidence | SHA-256 |
| --- | --- |
| First run | `04e1662f5987e109709a223116324933e53b856bbe9998b833ab73aca6928fc5` |
| Reverse run | `c4e5841e34471e8a449e5be0622fa09f2a6d093eb157158adfc3d4f09fa5e3ac` |

### Run the cross-Pool scanner in a separate process

Add `--compare-processes` to both [tmpfs comparison commands](#compare-the-cross-pool-scan-with-tmpfs).
The fixture replaces the burst arm with separate-process TideFS and
paced tmpfs arms. It rotates all five arms and reverses the order in
the second run. The separate scanner generates its expected data
before it reaches the common start barrier, then writes its timings
after the warm reader finishes. All scanner arms use the same read
size, file sequence, advice, and byte checks.

Two five-round runs used the same release CLI and kernel as the
[FUSE stage comparison](#locate-warm-read-delay-during-a-cross-pool-scan).
The fixture checked 171,450 warm reads and 45,720 scan reads. Every
warm read hit the owner cache, which retained 16,657,680 charged
bytes without a fill or eviction during the measured reads. Each run
verified 1,270 TideFS files after read-only reimport. Guest CPU steal
was 0.33% and 0.31%.

The p95 values are medians of five per-round p95s in µs. Ratios compare
with idle in the same round before taking the median. Cells list
first run / reverse run.

| Background | Scan range, MiB/s | Warm `pread` p95 | Paired p95 ratio to idle |
| --- | ---: | ---: | ---: |
| None | N/A | 673 / 790 | N/A |
| TideFS thread | 45–51 / 36–49 | 778 / 1,001 | 1.24 / 1.08 |
| TideFS process | 48–52 / 40–53 | 871 / 784 | 1.30 / 0.99 |
| Paced tmpfs thread | 58–64 / 64 | 1,156 / 1,125 | 1.56 / 1.48 |
| Paced tmpfs process | 64 / 64 | 796 / 845 | 1.25 / 1.07 |

For paced tmpfs, moving the scanner out of the reader's interpreter
reduced median paired p95 by 20% and 28% versus the threaded scan.
The separate-process tmpfs scan still raised p95 versus idle in seven
of 10 rounds. The separate-process TideFS result ranged from 30% above
idle in the first run to 1% below in the reverse run. These results
show that the shared-interpreter fixture magnifies the tmpfs effect,
but they do not isolate a host resource or establish a repeatable
separate-process TideFS penalty.

| Evidence | SHA-256 |
| --- | --- |
| First run | `5935c11acf4fc335d4677097dfb14cae373dc71912460c223601c275eaae6661` |
| Reverse run | `51b5189b644c4aab8170fbe12a589a79ed780435c5c2dad1154ca8f63524d4be` |

### Check refill pricing at the byte limit

Run the byte-limit fixture in the [private mount namespace](#run-the-workload):

```sh
python3 -B validation/owner-cache-scan/refill_pricing.py TIDEFSCTL SCRATCH
python3 -B validation/owner-cache-scan/refill_pricing.py TIDEFSCTL SCRATCH --reverse
```

The trial remembers the first eligible entry at each warmer level
while pricing zero-chance victims. If that entry alone meets both
the byte and slot limits, the planner can skip the next queue walk.
Otherwise it walks the original queue at that level. Funding and
the mutating eviction pass stay unchanged.

Two six-round comparisons ran on Linux `7.0.0-44-generic`. The second
comparison reversed both the build order and the workload order. The
stock release used the runtime of `tidefs/tidefs@5fd770b8f9`; the trial
changed only refill pricing. The four runs checked 1,560 refills,
103,656 warm hits, and 1,584 evictions. The fixture checked the bytes,
matched exact cache charges and activity between builds, and tested
that the last fill hit and a known victim missed. It verified all
415 files after a fresh read-only import in each run. Guest CPU steal
stayed below 0.22%.

The table gives median trial-to-stock ratios paired by round. Each
round measures 32 refills per single-victim workload and one refill
in the two-victim control.

| Workload | `pread` p50, first / reverse | `pread` p95, first / reverse |
| --- | ---: | ---: |
| Zero-chance residents | 1.03 / 0.99 | 1.07 / 0.90 |
| One-chance residents | 1.04 / 0.93 | 0.61 / 1.15 |
| Two victims for one refill | 1.00 / 0.97 | N/A |

The single-victim p95 improvement did not repeat in the reversed run.
Keep the existing planner. These are elapsed mounted-read times, not
measurements of time spent inside the pricing function.

| Evidence | First SHA-256 | Reverse SHA-256 |
| --- | --- | --- |
| Stock | `b12c10f099ffbbb8e6ee0f2106f27b0c9098d345bc25aa492e8935d21f5a4762` | `ffad8857b472b43314d293f995d5bc0d0f0bd9ff45b07749af636e6f58631106` |
| Trial | `2215644d68867257cb954a48a9e3b6174b0906b1823a84395c2fe08e33769cf8` | `ce648391c8b5e8705070d03df7863f779e1a4adbacd55fc82e73f66d414201ee` |

### Compare foreground reads during a scan

OpenZFS served the warm reader faster than TideFS in both runs, even
though TideFS served every warm read from the owner cache and evicted
nothing during the scan. TideFS led both CephFS clients in these runs.
This comparison measures concurrent work, not the return after a scan.

Use the [same private mount and network setup](#rotate-the-four-mounted-carriers):

```sh
bash validation/local-read-progress/fixed-ceph-reference.sh TIDEFSCTL SCRATCH 4 --owner-cache-overlap
```

Each trial warms 127 complete 128 KiB files, then checks nine timed
passes through that set. A second reader scans 381 different files on
the same mount, or stays out of the idle control. Readers keep file
descriptors open and request clean Linux page discard before each
`pread`. Overlap requires intersecting `pread` intervals. No cache
status query runs during the timed passes. Per-read latency excludes
the advice and byte check. Foreground throughput includes both, but
ends with the warm reader, not the scanner. The fixture rotates the
carrier order for each workload and alternates the order of the two
workloads across four rounds.

Two runs on Linux `6.8.0-147-generic` used TideFS
`tidefs/tidefs@3fcfb242d7`, OpenZFS userspace and module `2.2.2-0ubuntu9.5`,
and Ceph `19.2.3-0ubuntu0.24.04.3` with both client mounts. The runs
checked 73,152 timed warm reads, 12,192 scan reads, and 4,064 file
comparisons after reimport or remount. A separate smoke run through
`--owner-cache-scan` checked 7,112 reads and another 2,032 files. The
first setup attempt timed out before it produced samples and is not
part of either comparison.

The table gives medians of the four per-trial results in each run.
Each cell lists run 1 / run 2. Overlap p95 includes only warm reads
that intersected a cold `pread`; this subset covers a different share
of each carrier's warm pass.

| Carrier | Warm MiB/s, idle | Warm MiB/s, scan | Warm p95 ms, idle | Warm p95 ms, scan | Warm overlap p95 ms |
| --- | ---: | ---: | ---: | ---: | ---: |
| TideFS | 65.57 / 95.37 | 71.78 / 86.53 | 2.07 / 1.35 | 2.31 / 2.02 | 2.79 / 2.33 |
| OpenZFS | 109.49 / 139.61 | 89.60 / 113.23 | 0.87 / 0.79 | 1.42 / 1.16 | 1.45 / 1.21 |
| CephFS kernel | 35.43 / 47.18 | 26.66 / 51.66 | 4.96 / 3.94 | 6.54 / 3.24 | 7.47 / 3.77 |
| CephFS/FUSE | 45.04 / 43.33 | 40.45 / 58.40 | 3.54 / 3.33 | 3.61 / 2.41 | 3.82 / 2.46 |

Across eight scan trials, 3,283 warm reads overlapped on TideFS, 7,339
on OpenZFS, 3,224 on kernel CephFS, and 6,871 on CephFS/FUSE. TideFS
held 16,657,680 charged bytes. Each scan trial recorded 1,143 owner
hits serving all warm bytes, 381 misses and bypasses, and no fills or
evictions. OpenZFS recorded 1,143 ARC demand-data hits and 381 misses
in each scan trial, with roughly 88–90 MiB of guest-wide ARC at the end.
CephFS/FUSE issued 381 client read operations during each scan trial
and none in the idle trials. Its configured client object-cache limit
was 200 MiB. The fixture did not sample kernel CephFS cache counters.

Guest CPU steal varied from 0% to 27% across timed samples. The
CephFS clients shared one loopback server and its caches. The test
neither matches memory budgets nor forces equal lower-layer residency.
Use it to separate warm-copy retention from foreground read time,
not to infer a physical-I/O count or a production performance ranking.


### Repeat the four-carrier scan on Linux 7.0

OpenZFS led warm throughput and overlapping warm-read p95 in both
runs. CephFS/FUSE had lower overlap p95 than TideFS but a lower scan
rate. TideFS served every warm read from the owner cache.

Use the [same workload and private setup](#compare-foreground-reads-during-a-scan).
Run `--owner-cache-overlap` for four rounds, then repeat with
`--owner-cache-overlap-reverse` to reverse the starting workload and
carrier list. The guest used Linux `7.0.0-44-generic`, the TideFS
release build at `tidefs/tidefs@2734b7a13d`, OpenZFS userspace
`2.2.2-0ubuntu9.5` and module `2.4.1-1ubuntu5.1`, and Ceph packages
`19.2.3-0ubuntu0.24.04.3`. The kernel CephFS client used the guest
kernel's module. An initial pilot timed out during CephFS/FUSE mount
readiness and contributes no measurements. The original sequential
scan smoke also passed and verified 2,032 files.

Each cell gives run 1 / run 2, using the median of four trial results.
Overlap p95 includes only warm calls that intersected a cold `pread`;
those calls account for different shares of the warm pass by carrier.

| Carrier | Warm MiB/s, idle | Warm MiB/s, scan | Scan MiB/s | Warm p95 ms, idle | Warm p95 ms, scan | Warm overlap p95 ms |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| TideFS | 168.62 / 157.15 | 96.63 / 122.91 | 62.43 / 74.42 | 0.75 / 0.70 | 1.89 / 1.46 | 2.14 / 1.64 |
| OpenZFS | 250.85 / 268.99 | 179.46 / 151.02 | 69.89 / 57.39 | 0.40 / 0.35 | 0.78 / 0.88 | 0.82 / 0.90 |
| CephFS kernel | 78.18 / 76.02 | 84.25 / 68.72 | 64.77 / 55.02 | 1.90 / 1.96 | 1.78 / 2.19 | 1.99 / 2.51 |
| CephFS/FUSE | 96.41 / 106.87 | 102.52 / 90.63 | 43.92 / 39.72 | 1.50 / 1.21 | 1.29 / 1.48 | 1.33 / 1.52 |

The two runs checked 73,152 warm reads, 12,192 scan reads and 4,064
files after read-only reimport or remount. In each TideFS scan trial,
all 1,143 warm reads hit the owner, and all 381 cold reads bypassed
admission. The cache retained 16,657,680 charged bytes without a fill
or eviction during the timed scan. OpenZFS counted 1,143 ARC demand-data
hits and 381 misses per scan trial. Its guest-wide ARC ended those
trials at 88–90 MiB. CephFS/FUSE used a 200 MiB configured client
object-cache limit and sent 381 read operations per scan trial, none
at idle. The kernel CephFS client had no cache counters in this test.

All mounts ran in one 9-vCPU guest. TideFS and OpenZFS used disposable
file-backed members; the CephFS clients shared a loopback server and
one file-backed OSD. Cache budgets and lower-layer residence were not
matched. Guest-wide CPU steal peaked at 13.58% in run 1 and 1.16% in
run 2. The repeat sets a local warm-latency target; it does not rank
production deployments or estimate physical I/O. It also does not
isolate the kernel's effect from the older run's build and host load.


### Repeat the scan with less host contention

On December 18, 2026, we ran the same four-carrier fixture with the
idle CPU burner paused. We reversed the starting carrier and workload
order for the repeat using `--owner-cache-overlap-reverse`. We used
TideFS `tidefs/tidefs@768fa7c883`, Linux `7.0.0-44-generic`, OpenZFS
tools `2.2.2-0ubuntu9.5` with module `2.4.1-1ubuntu5.1`, and Ceph
`19.2.3-0ubuntu0.24.04.3`. Each run checked 36,576 warm reads, 6,096
scan reads, and 2,032 files after reimport or remount. An earlier pilot
timed out and contributed no samples. Aggregate guest CPU steal in the
measured batches was 1.08% and 0.77%; batch peaks were 2.90% and 2.36%.

Each value is the median across four trials. The table shows forward
and reverse results for the same-mount scan.

| Carrier | Warm MiB/s | Warm p95 (ms) | Warm overlap p95 (ms) | Scan MiB/s |
| --- | ---: | ---: | ---: | ---: |
| TideFS | 97.4 / 100.6 | 1.66 / 1.69 | 1.86 / 1.87 | 64.0 / 63.4 |
| OpenZFS | 138.3 / 128.5 | 0.94 / 0.98 | 0.97 / 1.01 | 53.9 / 50.0 |
| CephFS kernel | 58.9 / 57.0 | 2.67 / 2.69 | 2.96 / 3.01 | 45.8 / 43.6 |
| CephFS/FUSE | 69.2 / 71.6 | 2.03 / 1.94 | 2.10 / 1.99 | 29.6 / 30.6 |

In each scan trial, TideFS recorded 1,143 owner hits and 381 scan
bypasses, with no fills or evictions and 16,657,680 retained bytes.
OpenZFS counted 1,143 demand-data ARC hits and 381 misses; its guest-wide
ARC held 90–92 MiB at the end of those trials. The CephFS/FUSE client
had a 200 MiB object-cache limit and sent 381 read operations. We did
not collect comparable kernel CephFS cache counters.

OpenZFS led on warm read latency and TideFS led on scan throughput in
both runs. The warm p95 includes all warm reads. The overlap p95 covers
only reads that coincided with a scan `pread`; that share differed by
carrier. Cache budgets and lower-layer residency differed. This local
test does not measure storage or network throughput and changed no
runtime policy.

| Evidence | SHA-256 |
| --- | --- |
| Forward run | `f80614770956011ef525c96154fe6ea36d3b53ac529a87c593d8d6dc326195f2` |
| Reverse run | `c9cb4788f8085949fbc21b399605f2314a8b401f82afcbf825028981a0e3ca2d` |

### Compare CephFS/FUSE at two object-cache limits

Run the same overlapping scan with the default 200 MiB CephFS/FUSE
object cache and a 16 MiB object cache, using fresh client mounts on
the same loopback cluster. The fixture checks the effective setting
through the client admin socket. Repeat with `--owner-cache-ceph-budget-reverse`
to reverse the starting workload and carrier order.

```sh
validation/local-read-progress/fixed-ceph-reference.sh TIDEFSCTL SCRATCH 3 --owner-cache-ceph-budget
```

On December 19, 2026, we ran three trials per order with the host's
idle CPU burner paused. We used the runtime from `tidefs/tidefs@513ff69d6a` with the cache-counter change
from `tidefs/tidefs@8fae9d8858`, Linux `7.0.0-44-generic`, OpenZFS module `2.4.1-1ubuntu5.1` with tools
`2.2.2-0ubuntu9.5`, and Ceph `19.2.3-0ubuntu0.24.04.3`. Both orders
combined checked 68,580 warm reads, 11,430 scan reads, and 5,080 files
after read-only reimport or remount. A pilot that timed out during
verification contributed no samples. Aggregate guest CPU steal was
1.85% and 0.89%; the highest trial values were 8.88% and 3.36%.

The table gives the median of three trials per order (forward / reverse).
Warm p95 includes all warm reads while running the concurrent workload.

| Carrier | Warm p95 (ms) | Warm MiB/s | Scan MiB/s |
| --- | ---: | ---: | ---: |
| TideFS (16 MiB dataset limit) | 1.91 / 1.92 | 90.80 / 98.40 | 56.78 / 56.24 |
| OpenZFS (default ARC) | 1.17 / 1.26 | 110.85 / 111.00 | 42.18 / 40.76 |
| Kernel CephFS | 2.92 / 2.80 | 56.36 / 58.61 | 46.51 / 45.61 |
| CephFS/FUSE (200 MiB) | 2.53 / 2.21 | 65.03 / 69.53 | 28.82 / 31.10 |
| CephFS/FUSE (16 MiB) | 4.44 / 4.44 | 42.77 / 49.80 | 31.34 / 28.84 |

Both CephFS/FUSE settings sent zero object reads at idle. With the
scan, the 16 MiB client sent 887–899 read operations per trial against
381 with the 200 MiB setting. TideFS recorded 1,143 warm owner hits and
381 scan bypasses in each trial without a fill or eviction. OpenZFS
kept the lower warm p95 with 90–92 MiB in its guest-wide ARC at the end
of each scan. TideFS processed the scan faster in both orders.

The 16 MiB settings cover different memory: the CephFS/FUSE setting
limits cached client object data, while TideFS charges resident copies
and their tables. OpenZFS and kernel CephFS stayed at their defaults.
The workloads used file-backed members and one loopback OSD. This is
not a total-memory, physical-I/O, or distributed performance comparison.

| Evidence | SHA-256 |
| --- | --- |
| Forward run | `2ca3a7f378a3700987be68796b920d4c106ebd2032ff63af29490a53a2216800` |
| Reverse run | `4b6bff41cbd4670bc7fc57b4de0c9776087b4cd3be64fcc29e95eda81f953d89` |

### Offer warm and scan reads at a fixed pace

Use the [same five mounted arms](#compare-cephfsfuse-at-two-object-cache-limits)
and the same files, with 300 warm reads/s and 100 scan reads/s. The
warm reader and scanner run in separate processes, with no interpreter
lock shared between them. Each process offers 128 KiB reads against a
common monotonic clock. It issues one read at a time and keeps late
reads in order rather than dropping them. Repeat with
`--owner-cache-ceph-budget-paced-reverse`.

```sh
validation/local-read-progress/fixed-ceph-reference.sh TIDEFSCTL SCRATCH 3 --owner-cache-ceph-budget-paced
```

On December 19, 2026, we reused the previous comparison's builds and
settings. We ran three trials in each order with the host's idle CPU
burner paused. Guest CPU steal was below 0.8% in each measured trial.
Across both orders, 68,580 warm reads and 11,430 scan reads returned
exact bytes, and all 5,080 file checks matched after reimport or remount.

Each cell is the median of three trials per order (forward / reverse).
The scheduled p95 measures from the planned issue time to `pread`
completion, including delay before entering the syscall. The scan was
rate-limited, so these runs do not rank maximum scan throughput.

| Carrier | Warm `pread` p95 at idle (ms) | Warm `pread` p95 during scan (ms) | Scheduled warm p95 during scan (ms) |
| --- | ---: | ---: | ---: |
| TideFS (16 MiB dataset limit) | 0.48 / 0.55 | 1.19 / 1.27 | 1.39 / 1.50 |
| OpenZFS (default ARC) | 0.26 / 0.26 | 0.45 / 0.40 | 0.59 / 0.54 |
| Kernel CephFS | 1.35 / 1.39 | 1.86 / 1.87 | 2.06 / 2.03 |
| CephFS/FUSE (200 MiB) | 1.03 / 1.02 | 1.10 / 1.08 | 1.26 / 1.29 |
| CephFS/FUSE (16 MiB) | 0.98 / 0.95 | 2.56 / 2.54 | 4.87 / 2.87 |

TideFS served all 1,143 warm reads per scan trial as owner-cache hits
and bypassed all 381 scan fills. Despite that, both OpenZFS and
CephFS/FUSE at 200 MiB had lower p95 during the scan. TideFS completed
8–21 warm reads per scan trial after the next scheduled slot, compared
with 0–4 for OpenZFS and 26–85 for CephFS/FUSE at 16 MiB. The smaller
CephFS/FUSE cache sent 1,520 OSD read operations per scan trial versus
381 with the default object cache. The settings still do not match
total memory, and the OSD counts do not measure physical device reads.

| Evidence | SHA-256 |
| --- | --- |
| Forward run | `d7441ba6607406808c5d491a5c263ea1002a8eae76faae022054c4beb31bb9a2` |
| Reverse run | `d1bbf6174d53d403a1126add707d0236d20d773501d71d74d9765f1f4bb0130e` |

### Switch between two working sets on the same mount

Use the [same five mounted arms](#compare-cephfsfuse-at-two-object-cache-limits).
Each mount starts with two untimed passes over set A. Measure one more
pass over A, then three passes each over B, A, and B. The two sets have
either 63 or 127 whole 128 KiB files each, in a repeatable shuffled
order. TideFS's 16 MiB dataset cache can hold both smaller sets or one
larger set. The smaller case is a control for the cost of switching
without eviction. There is no concurrent scan in this workload.

```sh
validation/local-read-progress/fixed-ceph-reference.sh TIDEFSCTL SCRATCH 5 --owner-cache-workset-switch
validation/local-read-progress/fixed-ceph-reference.sh TIDEFSCTL SCRATCH 5 --owner-cache-workset-switch-reverse
```

The reader keeps file descriptors open and requests `POSIX_FADV_RANDOM`
on each. In each pass it offers 300 reads/s, one operation in flight,
and requests page discard immediately before each `pread`. Read times
exclude the advice syscall; scheduled completion includes it and any
late issue. The program takes counter snapshots between passes, outside
the measured intervals. The fresh client does not make the backing
cache or Ceph OSD cold. Cache limits and counters refer to different
layers, so compare latency under this workload, not equal memory or
physical I/O.

On December 19, 2026, we ran five trials in each order. The TideFS
binary used `tidefs/tidefs@9ad6aa0168` with the miss-byte counter from
`tidefs/tidefs@c9b6aa3be8`. The reference guest used Linux
`7.0.0-44-generic`, OpenZFS module `2.4.1-1ubuntu5.1` with tools
`2.2.2-0ubuntu9.5`, and Ceph `19.2.3-0ubuntu0.24.04.3`. The host's
idle CPU burner was paused, and guest CPU steal stayed below 1.1%
per trial. We checked 95,000 scheduled reads, 19,000 priming reads,
and 5,080 files after read-only reimport or remount. A separate pilot
with the burner running did not contribute to the timings.

For 127 files per set, the table gives the median of five scheduled
p95 values per order (forward / reverse, milliseconds).

| Carrier | Initial A | First B | Second B | Third B | First return to A | First return to B |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| TideFS (16 MiB dataset limit) | 0.83 / 0.77 | 1.49 / 1.70 | 1.72 / 1.90 | 0.82 / 0.71 | 1.35 / 1.79 | 1.60 / 1.52 |
| OpenZFS (default ARC) | 0.50 / 0.44 | 1.42 / 1.29 | 0.56 / 0.56 | 0.47 / 0.47 | 0.73 / 0.73 | 0.78 / 0.73 |
| Kernel CephFS | 1.58 / 1.63 | 1.85 / 1.80 | 2.00 / 1.84 | 1.68 / 1.84 | 1.95 / 1.83 | 1.67 / 1.72 |
| CephFS/FUSE (200 MiB) | 1.21 / 1.19 | 2.51 / 7.73 | 1.98 / 1.71 | 1.36 / 1.22 | 1.23 / 1.18 | 1.42 / 2.34 |
| CephFS/FUSE (16 MiB) | 1.34 / 1.23 | 3.70 / 3.01 | 1.26 / 1.26 | 1.22 / 1.50 | 2.62 / 2.73 | 2.83 / 2.80 |

With 63 files per set, TideFS missed on the first pass over B and
hit on every later pass, with no eviction. Its first-B scheduled
p95 was 4.13 / 5.20 ms against 1.22 / 1.24 ms on OpenZFS. With 127
files per set, TideFS bypassed all 127 admissions on the first pass
of each B epoch, then missed and filled on the second pass. On return
to A it refilled on the first pass. Across the ten larger TideFS
trials, each had 635 misses, 381 fills and evictions, and a constant
charge of 16,657,680 bytes. The two bypassed passes accounted for
31.75 MiB of requested miss bytes per trial, not device reads.

OpenZFS reported one demand-data miss per B file on its first pass and
none later; its guest-wide ARC held about 40–61 MiB during the larger
trials. The default CephFS/FUSE client sent one object read per file
on that same pass and none later. The 16 MiB client sent that count
on the first pass of every switch but not the second. The next
admission test needs both a faster return to hits and a one-pass scan
control. This comparison does not establish an overall advantage over
OpenZFS or CephFS.

| Evidence | SHA-256 |
| --- | --- |
| Forward run | `eaf270e6cfe70ee3090a49db56c08bd5d7226c9433bfe73331247e3d457ed6f6` |
| Reverse run | `2b3fc79206859075b463831c2d3b384fcb9214bdbb1e4cd3b65c40a776a34663` |

#### Check which cache serves the working-set reads

Run the same workload with `--owner-cache-workset-switch-pages` and
`--owner-cache-workset-switch-pages-reverse` instead of the two flags
above. Use a fresh mount for each discard and keep run. Only the discard
run requests `POSIX_FADV_DONTNEED`. Both runs use `POSIX_FADV_RANDOM`
on the open file descriptor. This mode reports counts, not latency.

`mincore` samples the 32 Linux file pages of each 128 KiB read before
advice, just before `pread`, and after it. The fixture unmaps each probe
without accessing its data. After each run it checks the probe with a
separate file: all 32 pages become resident after reading them through
an `mmap`, including on OpenZFS. `mincore` does not report ARC, owner
cache, or Ceph object-cache residency.

With discard advice, none of the 19,000 probed reads found a resident
Linux file page just before `pread`. Each TideFS read reached the owner.
Without discard, TideFS and each CephFS client had all 32 file pages
resident before every measured read except the first pass over B. TideFS
recorded no owner probes for those resident reads. OpenZFS's buffered
`pread` did not populate Linux file pages in either mode, and its ARC
recorded demand reads in both.

For 127 files per set, TideFS owner misses totaled 635 with discard
and 127 without it. The 16 MiB CephFS/FUSE client sent 381 and 127 object
reads, respectively. Neither number counts device reads. This is why the
discard results describe a working set that reaches each filesystem's
read path, not an ordinary warm buffered application. The two modes
do not equate total memory use across the carriers.

Both orders reproduced the page counts. One no-probe discard run
reproduced the TideFS cache activity, OpenZFS demand-data misses, and
CephFS/FUSE object read counts per pass. Across the three runs, all
47,500 measured reads, 9,500 priming reads, and 7,620 file checks after
read-only reimport or remount matched.

| Evidence | SHA-256 |
| --- | --- |
| Discard first | `044f78acd38f9641746d725b566cb0d34ca65960181f753ff7ed716ba6c55031` |
| Keep first | `9c9981e134b89cc6537856f36976b707e5a5b082f0e8473ef789b21dbd6a9864` |
| Unprobed discard | `ea8fe4c2d7384f2c97d181dde1ae1f2da3bf032f53f52c0896573b713477b723` |

#### Replay the return after reader-only reclaim

Run this variant as root in the same private mount and network
namespaces on a disposable Linux guest. The guest must already have
cgroup v2 with the memory controller enabled at the root and support
`memory.reclaim` with a `swappiness` key. Use these flags with the same
launcher and one round per order:

```sh
validation/local-read-progress/fixed-ceph-reference.sh TIDEFSCTL SCRATCH 1 --owner-cache-workset-switch-reclaim
validation/local-read-progress/fixed-ceph-reference.sh TIDEFSCTL SCRATCH 1 --owner-cache-workset-switch-reclaim-reverse
```

Both arms keep the same buffered reads and page probes. Neither arm
uses per-file discard advice during the working-set passes. Move the
reader into a fresh cgroup only for the priming and measured reads.
Run status commands outside that cgroup, as well as all filesystem
owners and servers. Immediately before returning to A, request 8 MiB
of proactive reclaim with `swappiness=0` in one arm and skip that
request in the other. Record pages still resident in each file set
and file bytes charged to the cgroup before and after the boundary.
Record `EAGAIN` as a short reclaim without retrying. No memory limit
or system-wide reclaim setting changes.

Both orders used the same reference guest and TideFS build described
above. With no reclaim, TideFS and each CephFS client found every file
in A fully resident on the first return. TideFS recorded no owner
probes for that pass. The reclaim runs removed 1,991–2,016 of A's
2,016 pages in the small case; they also removed 60–90 pages from B.
In the large case reclaim removed 2,048–2,053 of A's 4,064 pages and
left B intact. These ranges cover TideFS and all three CephFS clients.

| Counter on the first return to A | 63 files: control → reclaim | 127 files: control → reclaim |
| --- | ---: | ---: |
| TideFS owner hits / misses | 0 / 0 → 63 / 0 | 0 / 0 → 0 / 65 |
| OpenZFS ARC data hits / misses | 63 / 0 → 63 / 0 | 127 / 0 → 127 / 0 |
| CephFS/FUSE, 200 MiB target: object reads | 0 → 0 | 0 → 0 |
| CephFS/FUSE, 16 MiB target: object reads | 0 → 0 | 0 → 65 |

Both orders gave the same counters in the table. On the larger return,
TideFS missed on 8,400,896 requested bytes and installed 64 fills,
evicting 64 entries. On the next pass Linux again served A without an
owner probe. We did not collect a comparable below-page-cache counter
for kernel CephFS. For OpenZFS, the reader cgroup reported zero file
bytes and the reclaim request came back short. This did not force ARC
to give up 8 MiB. The counters cover different layers and do not
measure physical reads, equal memory use, or a latency winner.

Across 40 fresh mounts, all 38,000 measured reads, 7,600 priming reads,
and 5,080 file checks after read-only reimport or remount matched.

| Evidence | SHA-256 |
| --- | --- |
| No reclaim first | `1cc77f676999e822f05bf03f8b9a2ec83488616435e53e07e68caeace95544eb` |
| Reclaim first | `3edbf10af33bfce00d2fcb71c3eb9dd9a4f7fbd4e7fa4d0d4e42092c6c9a37b8` |

#### Switch working sets under a reader memory threshold

This replay tests owner-cache reuse when the reader loses Linux file
pages during buffered reads. It changes no cache policy. Use the same
private namespaces and disposable guest as the [reader-only reclaim
replay](#replay-the-return-after-reader-only-reclaim), with the cgroup v2
memory controller enabled at the root:

```sh
validation/local-read-progress/fixed-ceph-reference.sh TIDEFSCTL SCRATCH 1 --owner-cache-workset-switch-memory-high
validation/local-read-progress/fixed-ceph-reference.sh TIDEFSCTL SCRATCH 1 --owner-cache-workset-switch-memory-high-reverse
```

Start a fresh reader cgroup before priming. In one arm, leave
`memory.high` at `max`; in the other, set it to 12 MiB for 63 files per
set and 24 MiB for 127. There is no `memory.max` change. Only the reader
joins the cgroup, and only during priming and measured reads. Status
commands, filesystem owners, and servers stay outside. Use regular
buffered `pread` without file advice or a `memory.reclaim` request.
Record cgroup memory, high events and reclaim counters, `mincore` file
pages, and the filesystem counters. A separate mapped file checks that
the observer can see resident pages. The replay does not collect timing.

Both orders ran on Linux `7.0.0-44-generic`, with the TideFS FUSE
owner from `52f8d053c1`, OpenZFS tools 2.2.2 and module 2.4.1,
and CephFS/FUSE 19.2.3 and kernel CephFS on the same private Ceph
cluster as above. With no threshold, TideFS and the CephFS clients
kept both sets' file pages after the first pass over B. TideFS saw
no owner reads on return to either set. With the threshold, the
reader cgroup recorded both high events and reclaimed pages on each
TideFS and CephFS mount. On TideFS, A lost 1,123 of 2,016 pages in
both small runs, and 2,283–2,286 of 4,064 pages in the large runs,
before the first return to A.

| Return passes only (all three A and all three B passes) | 63 files per set | 127 files per set |
| --- | ---: | ---: |
| TideFS owner hits / misses | 128 / 0 in both orders | 149 / 76; 24 / 254 |
| OpenZFS ARC demand-data misses | 0 in both orders | 0 in both orders |
| CephFS/FUSE, 200 MiB target: object reads | 0 in both orders | 0 in both orders |
| CephFS/FUSE, 16 MiB target: object reads | 0 in both orders | 255; 138 |

On the first return to A at 127 files, TideFS had no owner hits and
75 or 127 misses. The first pass over B had filled 127 entries with
no scan bypasses in both orders. The later return to B had 0 or 127
misses. Keep the two orders separate when judging a change: similar
page loss before returning to A did not produce identical demand.
OpenZFS buffered `pread` left the Linux file-page cache empty and
registered no reader high events. This replay does not pressure the
ARC. Kernel CephFS showed file-page loss; this replay has no matching
request counter below those pages. The counters cover different
layers and do not compare latency, physical reads, or total memory.

Across 40 fresh mounts, all 38,000 measured reads, 7,600 priming reads,
and 5,080 file checks after read-only reimport or remount matched.

| Evidence | SHA-256 |
| --- | --- |
| Unlimited first | `b6acc8f05b41f150919c6ca606145147cd851cb5a41592141dfd9167955499b0` |
| Memory threshold first | `0ae24ac5e61ed3e9f68c1178e14ecd1ed77c00066d515c9b59eae995c2e5718d` |

#### Replay the same owner requests on two TideFS builds

Use this fixture to compare cache policy at the TideFS FUSE owner
without relying on Linux to reclaim the same file pages twice. Run as
root on a disposable Linux guest with BTF and `bpftrace`, in the same
private mount and network namespaces as above. The trace uses kernel
FUSE request fields; the verified setup used Linux `7.0.0-44-generic`
and `bpftrace` 0.20.2. Use synthetic scratch data only.

```sh
python3 -B validation/owner-cache-scan/owner_demand.py STOCK SCRATCH capture --rounds 2 > capture.jsonl
python3 -B validation/owner-cache-scan/owner_demand.py STOCK SCRATCH stock-replay --replay capture.jsonl --expect-stock > stock.jsonl
python3 -B validation/owner-cache-scan/owner_demand.py TRIAL SCRATCH trial-replay --replay capture.jsonl > trial.jsonl
```

Pass an existing scratch directory and fresh output directories. Capture
uses the same 63- and 127-file sets and reader thresholds as the
[buffered pressure replay](#switch-working-sets-under-a-reader-memory-threshold).
The probe records the file index, offset, and length of reads that reach
FUSE, not file contents. The fixture checks the request count against
both FUSE send events and the owner's hit and miss deltas. Replay discards
Linux file pages to submit just those requests, in the same order and
phases. It verifies the actual request ranges and returned bytes.
`--expect-stock` also requires the recorded activity counters and charged
bytes to match on every phase. This is a cache-work comparison; do not
use it to compare latency or application page-cache behavior.

The stock build at `52f8d053c1` checked 9,120 capture reads across eight
mounts. All 2,330 requests that reached FUSE, including six partial-file
ranges, replayed with identical counters and charged bytes per phase.
Both runs checked all 508 files after read-only reimport. Under pressure,
the 127-file traces had 254 and 136 misses across the returns to A and B.
The 63-file traces had no return misses. Judge each trace and both returns
when comparing a policy, and run a separate one-pass scan control.

#### Check a permanent switch as well as a one-pass scan

After replaying a capture, use synthetic controls to check whether a
replacement policy turns a switch to B into a stream of repeat misses.
Run both builds on fresh mounts in the same private environment:

```sh
python3 -B validation/owner-cache-scan/owner_controls.py > controls.jsonl
python3 -B validation/owner-cache-scan/owner_demand.py STOCK SCRATCH stock-controls --replay controls.jsonl > stock-controls.jsonl
python3 -B validation/owner-cache-scan/owner_demand.py TRIAL SCRATCH trial-controls --replay controls.jsonl > trial-controls.jsonl
```

Run the trial first on the repeat, and generate the controls with
`--reverse` to reverse the mount order. Do not pass `--expect-stock` for
these generated requests: they do not contain recorded stock counters.
The replay still checks actual FUSE ranges, counters, and returned bytes.

The controls use 128 KiB dense files. Two arms read A once and B three
times, first in order, then with a shuffled order and a different first
B reread. Two arms scan B once before returning to A twice, after either
one or three owner passes over A. The 63-file switch checks the case in
which both sets fit. Compare the first B reread (`B2`) even if `B3` hits.

A trial that sometimes chose a different cold victim to preserve the
oldest 32 files reduced the two captured A/B returns from 254 to 238
and 136 to 74 owner misses, under the same 16 MiB dataset limit.
In both permanent-switch controls, the first B reread went from zero
to 32 misses (4 MiB of additional requested bytes). The next reread hit
throughout. The cold-scan control moved 32 misses from the first A
return to the second, saving none. Both builds bypassed all 127 fills
in the warm scan, and the 63-file switch still fit. The trial did not
ship. These counts do not measure latency or device I/O.

#### Check an idle sibling that starts reading

Before sharing the mounted Pool's unused data-cache budget, check that a
late reader can still fill its own cache when the first reader's copies
are hot. Run both builds on a disposable Linux guest with absolute paths
to `TIDEFSCTL` and an existing `SCRATCH` directory. Use memory-backed
scratch for this cache-layer comparison.

```sh
unshare --mount --propagation private --net bash -ec '
    mount -t tmpfs -o mode=0755,size=16m tmpfs /run
    mkdir /run/tidefs
    exec python3 -B validation/owner-cache-scan/sibling_capacity.py "$@"
' sh TIDEFSCTL SCRATCH
```

The fixture mounts both datasets before reading. It reads 254 dense
128 KiB files from the root three times, reads 127 same-size child files
twice, then returns to the root. Before each read it discards Linux file
pages, requires `mincore` to find none resident, and checks the returned
bytes. The live Pool report must show one owner probe per read on the
intended dataset and keep the total data-cache charge within 32 MiB.
The fixture checks all 381 files again after read-only reimport.

The private capacity reference allowed each dataset's data-cache
admissions up to the Pool limit while leaving the Pool cap, host slot,
and inode budget unchanged. It did not reclaim a hot root copy for a
child fill. On Linux 7.0.0-44, the root's return went from 254 owner
misses to zero, but the child's first reread went from zero misses to
126. The reference retained 33,315,344 charged bytes for the root and
131,260 for the child after the child's reread. Stock retained
16,657,680 for each.

On the two captured 127-file A/B replays above, the reference reduced
return misses from 254 and 136 to zero in both. Each build replayed all
1,061 owner read ranges, including five partial reads, and stock matched
the captured counters and charges. The reference retained 33,315,344
charged bytes on both returns, about twice the stock charge for that
dataset. These are owner-cache counts, not latency or device I/O.

The wider per-dataset budget did not ship. A sharing policy needs to
recover the child's protected capacity without relying on the borrower
to stop reading or its entries to cool down.

### Compare repeated zero-file reads across mounted filesystems

Use the release build before compact zero retention and the build with
it on a disposable Linux guest. `BEFORE`, `COMPACT`, and the existing
`SCRATCH` directory must be absolute paths. Use memory-backed scratch
for this cache-layer comparison, not for measuring device I/O.

```sh
unshare --mount --propagation private --net bash -ec '
    mount -t tmpfs -o mode=0755,size=16m tmpfs /run
    mkdir /run/tidefs
    exec bash validation/local-read-progress/fixed-ceph-reference.sh \
        "$1" "$2" 2 --owner-cache-zero-files "$3"
' sh BEFORE SCRATCH COMPACT
```

Each arm starts from a fresh read-only mount. Read 127 dense files of
128 KiB three times, read 16 same-size arrivals three times, then read
the shuffled dense files and the arrivals once each. Seed four kinds of
arrival on every filesystem: holes made by extending the file length,
explicit writes of zeros, dense nonzero writes, and writes whose only
nonzero byte is last. Run the entire matrix in both carrier, advice,
and arrival-kind orders.

With discard advice the fixture requires `mincore` to report zero
resident Linux file pages before each read. For TideFS it also requires
one owner probe per read. The keep arm uses ordinary buffered `pread`
without file advice. `mincore` does not fault the file, and the fixture
checks the observer by faulting a separate file after the counters are
sampled. Each arm logs `st_blocks` and `SEEK_DATA` for the arrivals;
neither describes the charge in a carrier cache.

The Linux `7.0.0-44-generic` run used `tidefs/tidefs@6f8981df2c` and
its compact zero change from `tidefs/tidefs@a103c6dcd7`. OpenZFS used
module `2.4.1-1ubuntu5.1` with `2.2.2-0ubuntu9.5` tools, default ARC
limits, 128 KiB records, `compression=off` and `primarycache=all`.
CephFS `19.2.3` used an isolated loopback cluster with one OSD. The
FUSE client reports its actual 200 or 16 MiB object-cache target. A
fresh CephFS mount does not invalidate the OSD cache. Neither these
targets nor TideFS's 16 MiB dataset limit match memory footprints to
OpenZFS or to one another.

Both orders produced the same counts after priming. With Linux file
pages discarded, the table lists the sum across the three arrival passes
and both returns. Each row uses that carrier's own counter.

| Carrier and counter | Holes | Written zeros | Dense | Last-byte nonzero |
| --- | ---: | ---: | ---: | ---: |
| TideFS before, owner misses | 81 | 81 | 81 | 81 |
| TideFS compact, owner misses | 16 | 16 | 81 | 81 |
| OpenZFS, demand ARC data misses | 0 | 16 | 16 | 16 |
| CephFS/FUSE 200 MiB, objecter reads | 16 | 16 | 16 | 16 |
| CephFS/FUSE 16 MiB, objecter reads | 16 | 77 | 77 | 77 |

Compact TideFS avoided the 16 second-pass misses on the zero files and
all 49 misses on the dense return without changing either nonzero
control. It kept 2 MiB of logical zeros with 1,024 extra bytes of table
charge, no per-file zero payload, and no loss of dense payload. OpenZFS
recorded no demand data misses for holes and none on either return for
any workload. The 16 MiB CephFS/FUSE client sent 45 reads on the dense
return and 16 on the arrival return for each write-seeded workload,
but none on either return after holes. Kernel CephFS has no comparable
request counter in this test, so it has no row in the table.

With ordinary buffered reads, the first pass over each set populated
all of its Linux file pages on TideFS and both CephFS carriers. Those
pages stayed resident on return. Neither TideFS build recorded an
owner probe on either return, and neither CephFS/FUSE client sent an
objecter read. Buffered OpenZFS reads left the Linux file pages empty
with or without advice; the separate mmap control still faulted all
32 pages. The ARC demand data counts did not change between arms.

`SEEK_DATA` returned `ENXIO` for both holes and written zeros on TideFS,
even though `st_blocks` reported 0 for holes and 256 for written zeros.
OpenZFS reported `ENXIO` only for holes. Both CephFS carriers reported
`st_blocks=256` and a data offset of 0 for all four creation methods.
These observations do not establish on-disk extents or cache charge.

Across 96 workload mounts, all 54,912 sweep reads, 1,536 short reads, and
1,536 EOF checks passed. Another 12 read-only remounts passed 2,304
whole-file checks. The TideFS member stayed byte-identical across its
arms. The run did not compare latency, physical I/O, or performance at
an equal memory footprint.

| Evidence | SHA-256 |
| --- | --- |
| Both orders, JSONL | `fdec303b13eff01d874a5f5f305de1632333b612504f971316ea0538d8c1e0eb` |

### Compare the same and sibling FUSE receivers during a scan

Moving the scan to the sibling mount lowered overlapping warm-read
p95 in all eight pairs. The scan ran slower in six pairs. Both layouts
kept the same amount of cache data resident, so the latency gain did
not come from retaining more files.

Run the comparison as root on a disposable Linux guest with room for
a 256 MiB file-backed member. Use an existing absolute scratch path:

```sh
unshare --mount --propagation private --net bash -ec '
    ulimit -n 4096
    mount -t tmpfs -o mode=0755,size=4m tmpfs /run
    mkdir /run/tidefs
    exec python3 -B validation/owner-cache-scan/sibling_scan.py "$@"
' sh TIDEFSCTL SCRATCH --rounds 4
```

Repeat with `--reverse`. Each pair freshly imports the same writable
Pool for each layout. Both mounts use `noatime` and keep 127 warm
128 KiB files each. Each dataset also holds 381 distinct scan files of
the same size. Keep the warm reader on the same mount for both arms,
and alternate root and child across pairs. Open the same descriptors,
give discard advice before each checked `pread`, and sample status
outside the timed interval. No transfer is held.

Two four-pair runs used Linux `7.0.0-44-generic` and the release build
from `tidefs/tidefs@ffc5d4ab3e`. Each row shows the median of four
batch results. Overlap p95 includes only warm `pread` calls concurrent
with a scan `pread`; the number of such calls differs by layout.
Throughput spans the first `pread` through the last return for each
reader, including advice and byte checks between calls.

| Run | Scan mount | All warm p95 (ms) | Overlap p95 (ms) | Warm MiB/s | Scan MiB/s |
| --- | --- | ---: | ---: | ---: | ---: |
| First | Same | 1.335 | 1.453 | 125.4 | 77.5 |
| First | Sibling | 0.811 | 0.843 | 142.4 | 71.1 |
| Repeat | Same | 1.424 | 1.675 | 121.8 | 74.4 |
| Repeat | Sibling | 0.770 | 0.814 | 144.4 | 73.1 |

Each arm recorded 1,143 warm owner hits and 381 scan misses and
bypasses on the expected datasets. No timed read filled the cache,
evicted an entry, received a sibling grant, or used the fixed worker
lane. Retained charge stayed at 33,315,360 bytes per Pool and
16,657,680 bytes per dataset. All 24,384 timed reads and 2,032 file
checks after read-only reimport matched the expected bytes. Aggregate
guest CPU steal was 0.12% and 0.10% in the measured runs. Two pilots
contributed no timings.

This compares two layouts of one writable TideFS Pool, not different
cache budgets or filesystems. It measures a lower warm tail alongside
a scan-throughput cost in this workload, not a general mount-layout
recommendation or physical storage rate.

| Evidence | SHA-256 |
| --- | --- |
| First run | `5e7fabd655dd118b6e9c43afe34e44a9efe2f26c2be01ed5f3d41bcfc5679ea2` |
| Reversed order | `3893cef40930284be38edf3321d2ee88e3d1c3670be195fa56d4a3ecba7b429e` |


### Compare warm reads on one Pool owner and two

Run both orders in the [private mount namespace](#run-the-workload):

```sh
python3 -B validation/owner-cache-scan/shared_owner_warm.py TIDEFSCTL SCRATCH
python3 -B validation/owner-cache-scan/shared_owner_warm.py TIDEFSCTL SCRATCH --reverse
```

Each arm leaves the same two writable Pools and four FUSE mounts open.
One reader uses a Pool root. The other uses a child of either that same
Pool or the other Pool. Each reader has its own process and reads the
same 32 complete files in both arms. Clean Linux pages are discarded
before each timed `pread`. Owner status is sampled outside timing.

Two orderings of four rounds on Linux `7.0.0-44-generic` used the same
`tidefs/tidefs@ffc5d4ab3e` release build. All 65,536 timed reads hit the
intended owner cache and returned exact bytes. Of those, 64,867 `pread`
intervals intersected another reader's `pread`. No timed batch changed
cache charges or caused a miss, refill, or eviction. All 256 checks
after reimport matched. Aggregate guest CPU steal ranged from 0% to
2.55% across arms.

The table gives medians of four trial p95s and aggregate read rates for
each ordering. Read rates include page-discard advice between calls.

| Request | `pread` p95, shared / separate (µs) | Reads/s, shared / separate |
| --- | ---: | ---: |
| 4 KiB, first | 126 / 114 | 17,950 / 19,233 |
| 4 KiB, reverse | 102 / 102 | 20,731 / 20,976 |
| 128 KiB, first | 1,350 / 1,340 | 1,375 / 1,420 |
| 128 KiB, reverse | 911 / 899 | 1,965 / 1,967 |

Separate owners lowered p95 in only four of eight pairs at each
request size. The 4 KiB difference in the first ordering did not
repeat. Splitting ownership is not supported as a warm-hit optimization
on this workload. The comparison does not address the cost of a cold
read, a write, or cache budget contention. It makes no comparison with
OpenZFS or CephFS.

| Evidence | SHA-256 |
| --- | --- |
| First order | `6e218de1503c50db27cb4629ea7f973c5c8c81b6ce6ddff93d045ee1de5d646d` |
| Reverse order | `01205bfa2a6ecf2619c1395efc3df576c0a839e4ae1393515a686d5c66c301e6` |

### Compare warm page advice during a paced scan

Keeping Linux pages removed the warm TideFS payload-cache reads in this
workload. TideFS held the same charged owner copy in both arms. OpenZFS
continued to report ARC demand-data hits in both.

Use the [private mount and network setup](#rotate-the-four-mounted-carriers):

```sh
bash validation/local-read-progress/fixed-ceph-reference.sh TIDEFSCTL SCRATCH 4 --owner-cache-warm-advice
bash validation/local-read-progress/fixed-ceph-reference.sh TIDEFSCTL SCRATCH 4 --owner-cache-warm-advice-reverse
```

Prime the same 127 files of 128 KiB with three passes and page discard
advice before each trial. This gives both arms the same owner-cache
starting state. Then read those files nine times while a second reader
scans 381 different files on the same mount. Both readers hold their
descriptors. The cold reader always requests page discard; only the
timed warm reader's discard advice changes. Warm reads target one start
every 2 ms with one request in flight. If a reader falls behind, the
fixture also measures time from each scheduled start to completion. The
overlap p95 uses `pread` intervals that intersect a cold `pread`; it
excludes advice and schedule delay. Scan rate includes advice and byte
checks. Warm throughput is not a result of this paced workload.

The tables give medians of four trials for each order, listed as first /
reverse. The guest used Linux `7.0.0-44-generic`, TideFS
`tidefs/tidefs@08455c9134`, OpenZFS tools `2.2.2-0ubuntu9.5` and module
`2.4.1-1ubuntu5.1`, and Ceph `19.2.3-0ubuntu0.24.04.3`.

| Carrier | Warm overlap p95 ms, discard | Warm overlap p95 ms, keep | Scan MiB/s, discard | Scan MiB/s, keep |
| --- | ---: | ---: | ---: | ---: |
| TideFS | 2.75 / 2.66 | 0.98 / 0.87 | 50.23 / 49.74 | 58.78 / 69.03 |
| OpenZFS | 1.42 / 1.29 | 1.50 / 0.93 | 49.72 / 60.07 | 45.61 / 81.57 |
| Kernel CephFS | 4.49 / 4.44 | 1.15 / 0.73 | 34.35 / 38.00 | 29.15 / 49.90 |
| CephFS/FUSE | 3.32 / 2.72 | 1.53 / 1.75 | 19.94 / 22.65 | 23.84 / 24.00 |

| Carrier | Scheduled warm p95 ms, discard | Scheduled warm p95 ms, keep |
| --- | ---: | ---: |
| TideFS | 124.32 / 119.47 | 1.98 / 1.01 |
| OpenZFS | 4.74 / 1.60 | 8.09 / 3.16 |
| Kernel CephFS | 888.03 / 584.26 | 10.69 / 15.60 |
| CephFS/FUSE | 650.90 / 532.07 | 9.88 / 32.40 |

Each TideFS trial held 16,657,680 charged bytes and made 381 scan misses
and bypasses without filling or evicting any entry during timing. Warm
owner hits went from 1,143 with discard advice to zero without it.
OpenZFS counted 1,143 ARC demand-data hits and 381 misses in both arms.
CephFS/FUSE issued 381 client read operations in both arms. The fixture
does not sample equivalent counters for kernel CephFS.

The two runs checked 73,152 warm reads, 24,384 scan reads, and 4,064
files after reimport or remount. A pilot timed out before producing any
samples. Guest-wide CPU steal peaked at 9.62% and 30.35%. The references
use different cache budgets and backing topology, and the overlap
subsets differ. Use this comparison to distinguish the owner path from
the retained-page path. It does not establish a cross-carrier ranking
or tell how long Linux retains the warm set under memory pressure.

| Evidence | SHA-256 |
| --- | --- |
| TideFS CLI | `fd9ea3cabe267b2b59b183ac4530a4eb7ca19779437d88a08e18dc24f76d2e3a` |
| First order | `39cf8a35ba8b848505f6bbddaef36af729bf70dec5f4af4a95643a683c282bb7` |
| Reverse order | `b5a31bd16366339e5095b078c6455dbaf0fd064c5d282e6b316ac26398d2856c` |


### Locate the delay on an overlapping warm hit

Overlapping reads spend most of their time waiting for the TideFS
daemon to receive the FUSE request. The owner cache serves every warm
read, and the scan does not evict the warm files.

Use the [private mount namespace](#run-the-workload) on a Linux guest
with the FUSE send and end events in tracefs. Run both orders:

```sh
python3 -B validation/owner-cache-scan/warm_scan_delivery.py TIDEFSCTL SCRATCH --rounds 4
python3 -B validation/owner-cache-scan/warm_scan_delivery.py TIDEFSCTL SCRATCH --rounds 4 --reverse
```

Each arm starts with a fresh writable import and the same 127 warm
128 KiB copies. The scan arm also reads 381 different files once.
The fixture alternates traced and untraced arms. It samples cache status
before and after timing, and drops clean Linux pages before each `pread`.
Overlap requires intersecting `pread` intervals. The trace joins the
warm send and completion by connection and request ID, then matches
the inline reply write and the preceding receive on that thread.
Matching only by receive length between send and completion is
ambiguous when the daemon handles a cold request first. The initial
pilot exposed that ambiguity and does not contribute timing samples.

Two four-round runs on Linux `7.0.0-44-generic` used the same
`tidefs/tidefs@8c8a96b5f4` release binary. The fixture checked 36,576
warm reads, 6,096 scan reads, and 1,016 files after read-only reimport.
Every warm read hit the owner cache. Each scan arm recorded 381 misses
and 381 bypasses, without a fill or eviction. The cache held 16,657,680
charged bytes. The timing trace joined 18,288 warm reads, of which
3,251 overlapped the scan. The original delivery fixture also passed
its owner-hit and Linux-page-hit controls.

The table gives medians of the four per-trial p95s in µs. Each cell
lists run 1 / run 2. Percentiles from separate intervals do not add up.

| Traced interval | Idle warm reader | Warm reads overlapping the scan |
| --- | ---: | ---: |
| Application `pread` | 398 / 479 | 1,170 / 1,316 |
| FUSE send to daemon receive | 58 / 84 | 684 / 716 |
| Daemon receive to reply submission | 197 / 226 | 314 / 382 |
| Reply submission to FUSE completion | 27 / 30 | 36 / 38 |
| FUSE completion to `pread` return | 61 / 64 | 151 / 161 |

FUSE send to daemon receive accounted for 52.0% and 51.2% of summed
traced overlap time, compared with 11.8% and 11.5% at idle. Untraced
`pread` p95 was 452 / 473 µs at idle and 1,153 / 1,234 µs on
overlapping reads. Guest-wide CPU steal was at most 1.4% in any arm.
These intervals do not distinguish time behind other requests from
scheduler delay. This is a TideFS-only trace on a different kernel
from the [four-carrier comparison](#compare-foreground-reads-during-a-scan).
It does not explain the entire gap to OpenZFS or test a runtime change.


### Shift when the scan starts without changing its rate

Delaying the scanner by 1 ms lowered warm `pread` p95 in every paired
trial on this TideFS mount. The trace showed the largest change before
the daemon received the warm request. Cache hits and residency stayed
the same.

Use the [private mount namespace](#run-the-workload) and the tracefs
events required by the [warm delivery trace](#locate-the-delay-on-an-overlapping-warm-hit).
Run once in each order:

```sh
python3 -B validation/owner-cache-scan/warm_scan_delivery.py TIDEFSCTL SCRATCH --scan-phase --rounds 4
python3 -B validation/owner-cache-scan/warm_scan_delivery.py TIDEFSCTL SCRATCH --scan-phase --rounds 4 --reverse
```

The reader and scanner use separate processes and offer 300 warm and
100 cold reads/s. In the aligned arm, each cold slot coincides with
every third warm slot. In the shifted arm, each cold slot starts 1 ms
later. For each phase, run with and without tracing. Keep late reads
in order and measure both `pread` time and time from the scheduled slot.

On Linux `7.0.0-44-generic`, we used the same frozen TideFS build as
the [five-carrier comparison](#compare-cephfsfuse-at-two-object-cache-limits).
Across both orders, 54,864 warm reads, 12,192 scan reads, and 1,016
file checks after read-only reimport matched byte-for-byte. Each scan
arm kept 16,657,680 charged bytes, served 1,143 warm hits, and bypassed
381 scan fills. No reads were deferred to fixed-read workers. Guest
CPU steal peaked at 0.68% in the forward order and 5.71% in reverse.

Each cell is the median of four trial p95s (forward / reverse).

| Measure (ms) | Idle | Aligned scan | Shifted scan |
| --- | ---: | ---: | ---: |
| Warm `pread`, untraced | 0.69 / 0.99 | 1.47 / 1.73 | 1.02 / 1.15 |
| Warm scheduled completion, untraced | 0.90 / 1.29 | 1.98 / 2.86 | 1.78 / 2.48 |
| FUSE send to daemon receive, traced | 0.083 / 0.094 | 0.989 / 0.979 | 0.090 / 0.106 |
| Daemon receive to reply, traced | 0.421 / 0.500 | 0.430 / 0.438 | 0.333 / 0.437 |

Among untraced arms, the shift reduced the number of warm `pread`s
that overlapped a cold `pread` from 386–438 per trial to 38–88. Warm
syscall p95 fell in all eight untraced pairs; scheduled p95 fell in
five of eight. In the aligned trace, send-to-receive accounted for
69–73% of summed time in the slowest 5% of warm reads. Even with the
shift, the slowest reads still spent 66–69% of their time in that
interval. The trace does not say how much of that wait was cold work
versus scheduler delay. Shifting the scanner controls this experiment;
it is not a scheduling recommendation or a runtime change.

| Evidence | SHA-256 |
| --- | --- |
| Forward run | `c02ed1e872c1a54c4557c03020eb57247492ac6d348c4b949dfb40578514981c` |
| Reverse run | `d01ff47b4cc8b537dabd6c1214cdd4e38b26fe26802f53ae3777db53889f2d6f` |

### Split the wait by cold dispatch and scheduler state

On this writable mount, the same dispatcher is usually still serving
a cold read while the warm FUSE request waits. In two runs, the cold
read interval covered 94.8% and 95.6% of the summed send-to-receive
wait for overlapping warm reads. The dispatcher was running for most
of that time.

Run the [same workload](#locate-the-delay-on-an-overlapping-warm-hit)
with `--dispatch`, once in each order. The trace now matches the two
readers' FUSE requests by connection and request ID and requires one
inline reply thread. For each overlapping warm `pread`, split the time
from FUSE send to daemon receive at the cold request's receive and
completion. Classify each part using the dispatcher's scheduler events.
`Runnable` means ready but off CPU. `Blocked` does not identify what
blocked the thread. `Running` does not separate userspace from kernel
work or account for time the hypervisor stole from that vCPU.

Two four-round runs on Linux `7.0.0-44-generic` used the release build
of `tidefs/tidefs@294c7473f3`. The fixture checked 36,576 warm reads,
6,096 scan reads, and 1,016 files after read-only reimport. All warm
bytes came from owner-cache hits. Each scan arm bypassed 381 fills
without an eviction. The cache stayed at 16,657,680 charged bytes.
The trace matched 3,425 overlapping warm reads; 3,036 also intersected
a cold dispatch during their send-to-receive wait. An earlier pilot
timed out and the interrupted owner refused clean export. No results
from that run entered the comparison. The original delivery fixture
and the scan fixture without `--dispatch` also passed.

Each cell gives run 1 / run 2 as a percentage of summed send-to-receive
time on overlapping warm reads. These percentages do not cover the
rest of `pread`. Values below 0.05% appear as zero.

| Part of the wait | Running | Runnable | Blocked | Unknown |
| --- | ---: | ---: | ---: | ---: |
| Inside a cold dispatch | 90.8 / 95.6 | 0.0 / 0.0 | 4.0 / 0.0 | 0.0 / 0.0 |
| Outside a cold dispatch | 4.0 / 3.5 | 0.3 / 0.2 | 0.9 / 0.7 | 0.1 / 0.0 |

Send-to-receive accounted for 41% and 47% of summed overlapping
`pread` time. Traced overlap p95 was 2.78 and 1.63 ms, compared with
2.73 and 1.51 ms untraced; each number is the median of four trial
p95s. Guest-wide CPU steal peaked at 1.83% across measured arms. These
are not bounds on tracing overhead. The wait attribution points to
cold work on the receiver, but does not identify the expensive stage
inside that read or predict the speedup from moving it to a worker.


### Compare the read-only worker at a fixed scan rate

On a read-only mount, the existing worker lowered warm-read latency
during a scan at the cost of higher cold-read latency. Neither arm
changed cache residency or the bytes returned by reads.

Use the [private mount namespace](#run-the-workload). Repeat with
`--reverse` to reverse the starting workload and configuration order.

```sh
python3 -B validation/owner-cache-scan/warm_scan_delivery.py TIDEFSCTL SCRATCH --paced-fixed-worker --rounds 4
```

Both arms import the same Pool read-only. The worker arm configures
three host slots and imports with `--active-worker-limit 3`; the
inline arm omits the option. The separate processes offer 300 warm
and 100 cold 128 KiB reads/s. Every third warm slot aligns with a cold
slot. The fixture keeps late reads in order and runs without tracing.

On Linux `7.0.0-44-generic`, we used the same frozen TideFS build as
the [five-carrier comparison](#compare-cephfsfuse-at-two-object-cache-limits).
Each cell is the median of four trial p95s (inline → worker).
Scheduled completion starts at the planned slot instead of syscall
entry, so it includes time the reader spent behind schedule.

| Measure (ms) | Forward | Reverse |
| --- | ---: | ---: |
| Warm `pread` at idle | 0.929 → 0.870 | 0.739 → 0.531 |
| Warm `pread` during scan | 1.424 → 1.007 | 1.255 → 0.649 |
| Warm scheduled completion during scan | 1.654 → 1.384 | 1.462 → 0.881 |
| Cold `pread` | 2.278 → 2.824 | 1.811 → 2.057 |
| Cold scheduled completion | 2.510 → 3.093 | 2.014 → 2.266 |

Warm `pread` and scheduled p95 improved in all eight scan pairs. Cold
p95 worsened in six of eight pairs on both measures. At idle,
scheduled p95 improved in four of eight pairs. The worker handled all
3,048 of its timed cold reads; the other arm reported them as inline
with the worker unconfigured. Both arms served every warm read from
the owner cache and bypassed every scan fill. Neither arm evicted a
file or changed its 16,657,680 charged bytes during measurement.

All 36,576 warm reads, 6,096 cold reads, and 1,016 file checks after
read-only reimport matched byte-for-byte. Guest CPU steal stayed below
0.73% per arm. This measures a latency trade-off at one offered rate;
it does not rank maximum scan throughput, test the writable path, or
change the default import policy.

| Evidence | SHA-256 |
| --- | --- |
| Forward run | `e277524e7355cdabe2cf2d87f94fca5c93fed21e19394e5af68c25250ced5fa5` |
| Reverse run | `ad1ad210bc11586788f715442ce2db6b1bb474edfaa1975930291102973b0d8f` |

### Keep the existing fixed-read copy

Reusing the verified member frame did not lower cold completion p95
consistently enough to change the read-only worker. The prototype
owned the original allocation through the reply and exposed only the
requested range. It applied to 128 KiB buffered requests contained in
one verified plain data frame. Other reads kept range assembly.

On Linux `7.0.0-44-generic`, we paired four trials per order using
`tidefs/tidefs@9ad6aa0168` and the same release build with the prototype.
Both imported the same Pool read-only with three host slots and
`--active-worker-limit 3`. We offered 300 warm and 100 cold reads/s
from separate processes with aligned slots. Values are medians of
four trial p95s in milliseconds (stock → prototype).

| Measure | Forward | Reverse | Pairs improved |
| --- | ---: | ---: | ---: |
| Warm `pread` | 1.156 → 0.954 | 1.474 → 1.370 | 7 of 8 |
| Cold `pread` | 3.331 → 2.648 | 3.859 → 3.525 | 5 of 8 |
| Warm scheduled completion | 1.507 → 1.337 | 1.978 → 1.891 | 3 of 8 |
| Cold scheduled completion | 3.663 → 2.988 | 4.172 → 3.881 | 4 of 8 |

Scheduled completion starts at the planned slot and includes backlog
in the reader. One prototype arm saw 13.18% guest CPU steal; the other
arms were below 1.9%. We kept that pair in the results. Removing it
would leave four cold scheduled wins in seven pairs.

The fixture checked 18,288 warm and 6,096 cold reads, plus 2,040 file
checks and 32 range checks across read-only reimports. The range checks
covered aligned reads, holes, frame crossings and EOF. Every measured
warm read hit the owner cache, and the worker handled every timed cold
read. No arm filled or evicted a warm file during the scan. Both builds
kept 16,657,680 charged bytes. This trial changes no runtime behavior.

| Evidence | SHA-256 |
| --- | --- |
| Stock build | `99f49e3e253841510882ff2c7fe0c8577e252066953d7dff2d371bc16beaa4b7` |
| Prototype build | `1843b3d35c6f26b31ec2786b1fd1c852e427c16f4c53b69e091720c97d72d5a0` |
| Forward run | `b57f8015c7efba91898fc95caebc9d741c0f35612dbb5d70e5fb7631fe1d454d` |
| Reverse run | `bf7a39398eac289b4deace90290027dc8ec453c99f23e23fa94f82bd1c18483c` |

### Locate cold time in the read-only worker

Member work and range assembly took the most time in 136 of the 160
slowest cold `pread` calls (the 20 slowest in each traced arm). Worker
admission and handoff took much less time. The trace measures wall
time and does not split time running from time waiting inside a stage.

On Linux `7.0.0-44-generic`, we used the paced fixture with three
worker slots, 300 warm and 100 cold 128 KiB reads/s, and a read-only
Pool with one tmpfs-backed file member. We paired four traced and
untraced arms per order on the same release binary
(`tidefs/tidefs@9ad6aa0168`). No product probes or runtime changes.

We matched the scanner's `pread` to FUSE send and end by request ID,
then checked one ordered set of user-space probes within that request.
The FUSE dispatcher admitted and submitted the job. A different
thread entered the worker, prepared the plan, ran `MemberReadPlan::read`,
and completed the FUSE request. All 3,048 traced cold reads matched.
None used the live fallback. Handoff starts at entry to Rayon's enqueue
function, so it includes enqueue as well as waiting for the worker.

| Interval | Forward p50 / p95 (µs) | Reverse p50 / p95 (µs) |
| --- | ---: | ---: |
| FUSE send to worker admission entry | 300 / 565 | 280 / 690 |
| Admission entry to enqueue entry | 40 / 135 | 44 / 225 |
| Enqueue entry to worker start | 85 / 192 | 89 / 239 |
| Plan preparation | 177 / 332 | 177 / 398 |
| Member work and range assembly | 862 / 1,462 | 890 / 1,658 |
| Range assembly return to FUSE request end | 43 / 98 | 44 / 144 |

Median trial cold `pread` p95 rose from 2.752 to 2.907 ms with tracing
in the forward order and from 3.639 to 3.882 ms in reverse. Cold
scheduled completion p95 rose from 3.017 to 3.168 ms and from 3.893 to
4.243 ms. These pairs show tracing can affect the measurements; they
do not bound the cost of each probe. Guest CPU steal peaked at 1.57%
and 1.40% in the measured orders. The pilot ran outside the quiet
window and does not contribute to the results.

The fixture checked 18,288 warm and 6,096 cold reads, and verified
1,016 files after read-only reimport. All warm reads hit the owner
cache and all cold reads bypassed fill and ran on the worker. The
charge stayed at 16,657,680 bytes, with no fills or evictions during
the scan. This result guides where to measure next; it does not
measure physical storage or qualify a tuning change.

| Evidence | SHA-256 |
| --- | --- |
| Stock build | `99f49e3e253841510882ff2c7fe0c8577e252066953d7dff2d371bc16beaa4b7` |
| Forward run | `52e609226715d78b8bf708dc56b53ac78cc697f8ca1fa17ad1fd02da699b1da9` |
| Reverse run | `ae54868f66253b6870b98fcd1433978ae1d9a139762effc512c93c1a1f6ce272` |

### Split member time by worker scheduler state

On the same RAM-backed workload, the guest recorded no blocking
inside member work and range assembly. It switched away from the
worker in 10 of 3,048 cold requests in that stage. All 10 remained
runnable, with at most 106 µs off CPU. In 158 of the 160 slowest cold
`pread` calls, the guest recorded no switch away from the worker in
that stage. This does not account for time the host took from a vCPU
while the guest still showed the worker running.

We used the same binary, three worker slots, and 300 warm and 100
cold 128 KiB reads/s. We paired four traced and untraced arms in each
order and excluded the pilot. We filtered scheduler switches and wakes
to the mounted owner's threads, then split each worker's elapsed time
between the entry and return probes of `MemberReadPlan::read`.

| Measure | Forward | Reverse |
| --- | ---: | ---: |
| Worker scheduled in, p50 / p95 | 759 / 1,287 µs | 746 / 1,283 µs |
| Stage time with worker scheduled in, aggregate | 99.989% | 99.982% |
| Cold `pread` p95, untraced → traced | 2.626 → 2.881 ms | 2.360 → 2.622 ms |
| Cold scheduled p95, untraced → traced | 2.920 → 3.130 ms | 2.594 → 2.870 ms |

The latency rows compare medians of the four trial p95s. One traced
reverse arm reached 54.303 ms cold scheduled p95 with 2.75% guest
CPU steal. We kept it in the summaries. The trace does not attribute
that backlog or measure a physical member.

All 24,384 timed reads matched, as did 1,016 file checks after read-only
reimport. Warm reads hit the owner cache; cold reads bypassed fill and
ran on the worker. Timed scans left the same 16,657,680-byte charge and
caused no fills or evictions.

| Evidence | SHA-256 |
| --- | --- |
| Forward run | `fc5d1a4b6abf6a9f48b3e094884399866a2dd9c9029f93f3d3840f322fc00540` |
| Reverse run | `4525db3557d03981c0d8968fcbbdf273eb961a93f5bf999052287914e27ca4ca` |

### Compare a bounded worker for writable buffered reads

The worker cut overlapping warm-read p95 by about half, but the scan
slowed in both runs. Keep the runtime prototype off `master`.

Run `warm_scan_delivery.py TIDEFSCTL SCRATCH --worker-comparison --rounds 4`
in the [private mount namespace](#run-the-workload). Repeat with
`--reverse` and reverse the build order. The option gives both builds
the same worker credits and turns off the inline-only FUSE tracer.
The scan rate covers the first scan `pread` through the last return,
including the advice and byte checks between requests. The table gives
medians of four trial results per build in each order.

Linux `7.0.0-44-generic` ran matching release builds of
`tidefs/tidefs@81cd91cc00` (inline) and `tidefs/tidefs@385081a73f`
(worker). The worker used one optional job for a clean, pinned 128 KiB
buffered read on a writable standalone `noatime` mount. It rechecked the
binding and selected view before replying and kept the existing fill
policy. No new manifest residency, worker limits or on-disk state.

| Order | Overlapping warm-read p95, inline → worker | Scan MiB/s, inline → worker |
| --- | ---: | ---: |
| Inline first | 1.595 → 0.731 ms | 75.85 → 70.29 |
| Worker first | 1.540 → 0.727 ms | 81.35 → 66.45 |

Across the four batches, the fixture checked 36,576 warm reads and
6,096 cold reads, then verified 2,032 files after read-only reimport.
Every warm read hit the owner; every timed cold read bypassed the fill.
Neither build evicted a warm file, and both held 16,657,680 charged
payload-cache bytes. The worker dispatched all 3,048 of its scan reads.
Guest CPU steal peaked at 10.26% in a measured arm. A separate pilot
used the same fixture but does not contribute to the table.

With the member read held, a warm hit finished before release with
worker credit, but not on the inline build or with zero credit. A
rollback tried during the held buffered reply refused before kernel
invalidation; it succeeded on retry after release and reopened with
exact snapshot bytes. The fixed buffered and writable direct controls
also passed. The same-file buffered overwrite and truncate did not
finish during the hold. A repeat found the writer waiting on a folio
before its FUSE WRITE and found truncate waiting in page-cache cleanup
after its FUSE SETATTR submission. Those runs do not establish that
all concurrent mutable reads revalidate correctly. This comparison
neither identifies the cost added to each cold read nor measures a
gain against another filesystem.


### Locate the extra cost of writable scan offload

Worker handoff took 54–59 µs per cold read. The worker also spent
70–73 µs more than the inline path between finishing member work and
returning from the FUSE reply write. The difference in member work
varied more between runs. This does not isolate a disk, checksum, or
lock cost.

Use the [matched scan fixture](#compare-a-bounded-worker-for-writable-buffered-reads)
on Linux `7.0.0-44-generic` with the QA-only release builds
`tidefs/tidefs@f0646c8284` (inline) and `tidefs/tidefs@d11be9f428`
(worker). Add `--stage-dir DIR` with an empty directory to record
stages, using the fixture at `tidefs/tidefs@da51bd831c`. Run both
build orders with and without stage recording. The owner buffers
stamps in memory and writes them after the mount drains. Match one
ordered record to each of the 381 distinct cold inodes in each scan.
All worker plans completed with the current view; none used the live
fallback. Both builds retained 16,657,680 charged payload-cache bytes,
and the scan caused no evictions or fills.

The table shows mean wall time per cold read in µs for each four-trial
run. In the inline build, the first row ends after the inode lookup.
In the worker build, it covers credit, the owner turn, and the pin,
ending at submission. Member work includes planning or layout load,
member access, and verification. The last row ends when the FUSE
reply write returns, not when the application `pread` returns.

| Interval | Inline first: inline / worker | Worker first: inline / worker |
| --- | ---: | ---: |
| Miss to inode lookup or worker submission | 26 / 41 | 24 / 44 |
| Submission to worker start | — / 54 | — / 59 |
| Member work | 722 / 848 | 899 / 922 |
| Member work done to reply write return | 44 / 114 | 55 / 128 |
| Total from miss to reply write return | 792 / 1,057 | 978 / 1,153 |

The two recorded comparisons matched 6,096 cold requests. Across the
recorded and disabled comparisons, both builds returned 73,152 warm
reads and 12,192 cold reads, and the fixture verified 4,064 files after
read-only reimport. The worker's scan rate fell from 87.47 to 76.99 MiB/s
and from 70.27 to 66.35 MiB/s with recording, and from 86.65 to 69.92
MiB/s and from 69.98 to 59.46 MiB/s with recording disabled. These are
medians of four trial rates. Guest-wide CPU steal peaked at 5.32%.
Recording did not reverse the scan result; the runs do not establish
an overhead bound. Keep the worker off the product path.


### Split inline cold member work

For a writable single-member mount, the compact checksum, trailer
hashes and placement hash together took as much time as or more time
than the positioned member reads. The filesystem reused the verified
compact checksum; it did not hash the chunk again for the manifest.

Use the [matched scan fixture](#compare-a-bounded-worker-for-writable-buffered-reads)
on Linux `7.0.0-44-generic`. Compare the release build at
`tidefs/tidefs@22d2b278c9` with the QA build at `tidefs/tidefs@e0bf9fad8b`
using `--worker-comparison --rounds 4`, then repeat with `--reverse`.
Both builds run inline. Add `--stage-dir DIR` on the QA build to
record the ordinary read's stages. Decode the JSONL and its adjacent
`.stages` directory with `cold_read_integrity_summary.py`. The decoder
requires one complete ordered trace per named cold inode and checks that
the timings add up.

Values are mean elapsed µs per cold read across 1,524 reads per recorded
run. The first eight rows partition the measured chunk interval. The
layout load is outside that interval.

| Stage | Run 1 | Run 2 |
| --- | ---: | ---: |
| Receipt observations, including their small-frame reads | 33.8 | 40.1 |
| Chunk header and tail positioned reads | 328.9 | 408.6 |
| Store compact checksum | 100.9 | 105.4 |
| Store trailer payload and record hashes | 201.1 | 211.1 |
| Other Store frame verification | 4.1 | 4.8 |
| Pool placement hash | 97.5 | 102.3 |
| Filesystem decode | 13.0 | 13.7 |
| Other chunk work | 28.7 | 35.0 |
| Whole chunk | 808.2 | 921.0 |
| Layout load and validation outside the chunk | 64.6 | 80.6 |
| Miss through FUSE reply write return | 961.5 | 1,083.5 |

Across the recorded runs and unrecorded controls, the fixture checked
54,864 warm reads, 9,144 cold reads and 3,048 files after read-only
reimport. All warm reads hit the owner; cold reads bypassed admission.
The cache kept 16,657,680 charged bytes without a fill or eviction.
Median scan throughput was 48.81 / 53.95 MiB/s on the baseline,
64.66 / 70.09 on the QA build with recording disabled and 68.66 / 55.87
with recording enabled. Peak guest-wide CPU steal varied from 1.18%
to 19.89% across the batches. The controls do not establish an overhead
bound or a throughput gain. The intervals include scheduling and probe
overhead; the member-read intervals do not measure physical disk time.

The trailer payload digest and full record digest bind different
inputs. The receipt digest binds the logical bytes to the selected
placement. Keep each check intact. This trace identifies work to
measure in a candidate; no runtime change landed.


### Check the cold-read hash dispatch

The scan guest selected BLAKE3's SSE4.1 backend (four lanes), not the
portable fallback. Neither the guest nor its physical host advertised
AVX2. The pinned `tidefsctl` dependency graph resolved BLAKE3 `1.5.5`
with `default` and `std`, without flags that disable SIMD. The
standalone probe linked that version and used the Store's record-wire
code as of `tidefs/tidefs@22d2b278c9`.

Set `CARGO_TARGET_DIR` to a disposable directory outside the source
tree. Build and save the two binaries separately:

```sh
probe=validation/owner-cache-scan/hash-dispatch/Cargo.toml
cargo build --release --locked --offline --manifest-path "$probe"
cp "$CARGO_TARGET_DIR/release/tidefs-qa-hash-dispatch" "$CARGO_TARGET_DIR/normal"
cargo build --release --locked --offline --manifest-path "$probe" --features portable-control
cp "$CARGO_TARGET_DIR/release/tidefs-qa-hash-dispatch" "$CARGO_TARGET_DIR/portable"
```

Run `normal`, `portable`, `portable`, then `normal` on the same core.
The portable control is outside the product's Cargo workspace and
cannot change its feature selection. Compare the printed digest
fingerprints before interpreting the timings. All four runs used
128 distinct 128 KiB inputs, with headers and footers constructed
outside the timed loops, and matched the same digest fingerprint.

On the Linux `7.0.0-44-generic` guest, the quieter run pinned the probe
to vCPU 3. Each value is the median of seven 1,024-call samples, in
µs per operation. Columns list the two batches of each build.

| Hash operation | SSE4.1 | Portable control |
| --- | ---: | ---: |
| Compact checksum | 479 / 475 | 861 / 644 |
| Compact checksum with cached seed | 435 / 583 | 765 / 854 |
| Trailer payload and record hashes | 579 / 556 | 1,310 / 1,394 |
| Pool placement hash | 485 / 411 | 666 / 812 |

Reusing the compact checksum's derived seed did not help in both
batches. The probe rotates over 16 MiB, runs on one vCPU with a
different cache access pattern, and includes scheduling time. Its
absolute times do not reproduce the mounted phase timings. This
rules out a portable dispatch for this probe, not other costs in the
mounted reader. No runtime change landed.


### Use one vectored transfer on ordinary raw reads

On Linux, ordinary strict reads from a direct bound raw member now read
an eligible 32–256 KiB indexed frame's header and tail with one bounded
`preadv`. A short or failed transfer uses the existing split reader.
A complete invalid frame returns its verification error without retrying.
The prepublication buffer, non-raw Stores, recovery, reclaim and scrub
retain their existing transport. Both placement-receipt observations,
the compact checksum, trailer hashes, placement digest, manifest
checksum and decoded chunk identity remain unchanged.

The matched release comparison used `tidefs/tidefs@a5e27263ba` as the
baseline and the complete runtime change at `tidefs/tidefs@e40dea3c9b`
as the candidate. Each run used
four trials on Linux `7.0.0-44-generic`; the second run reversed the
trial order. Values are medians of the four trial results.

| Order | Overlapping warm-read p95, baseline → candidate | Scan MiB/s, baseline → candidate | Idle warm-read p95, baseline → candidate |
| --- | ---: | ---: | ---: |
| Baseline first | 2.485 → 1.948 ms | 49.31 → 57.55 | 0.907 → 0.872 ms |
| Candidate first | 2.015 → 1.887 ms | 57.38 → 58.27 | 0.862 → 0.830 ms |

Across the four batches, the fixture checked 36,576 warm reads and
6,096 cold reads, then verified 2,032 files after read-only reimport.
Every warm read hit the owner. Every cold read bypassed admission. The
cache retained 16,657,680 charged bytes without a fill or eviction, and
no read used a worker. Guest-wide CPU steal peaked at 1.34%.

Both builds also returned the same 40 whole, partial, EOF, dense and
sparse mounted reads across writable and read-only imports. Focused raw
Store tests checked 32, 128 and 256 KiB frames; damaged header, payload,
footer and trailer bytes; truncated frames; invalid and missing receipts;
and receipt rereads. An attempted full-process syscall trace timed out
while tracing both sides of the disposable FUSE mount and contributes
no evidence. The transport's one-`preadv` property follows from the
bounded Linux implementation and focused tests, not that failed trace.

This comparison uses guest-memory-backed file members. It demonstrates
a repeatable mounted improvement for this workload, not physical-device
latency or parity with OpenZFS.


### Reuse the decoded buffer for a complete one-chunk read

Removing one allocation and copy did not improve the mounted scan in
both build orders. Keep the candidate off `master`.

On Linux `7.0.0-44-generic`, matched release builds used
`tidefs/tidefs@dac9d9db35` (baseline) and `tidefs/tidefs@cec33d4a17`
(candidate). The candidate returns the existing checked buffer when
a single data chunk at offset zero covers the manifest EOF. It does
not change receipt or checksum tests, sparse assembly, cache admission
or dispatch. Use `inline_whole_chunk.py TIDEFSCTL SCRATCH` in the
[private mount namespace](#run-the-workload) for the readback controls.
Each build checked 40 reads of five files on writable and read-only
imports, including partial reads, EOF, a short whole file, a dense
multi-chunk file and holes.

The [matched scan fixture](#compare-a-bounded-worker-for-writable-buffered-reads)
checked 36,576 warm reads and 6,096 cold reads across the four batches.
Every warm read hit the owner. Every cold read bypassed the fill, the
cache stayed at 16,657,680 charged bytes, and neither build evicted a
warm file or sent a read to a worker. The fixture verified 2,032 files
on read-only reimport. Guest-wide CPU steal peaked at 2.63%.

| Order | Overlapping warm-read p95, baseline → candidate | Scan MiB/s, baseline → candidate |
| --- | ---: | ---: |
| Baseline first | 1.711 → 1.338 ms | 75.79 → 90.96 |
| Candidate first | 1.295 → 1.335 ms | 93.71 → 89.67 |

Each entry is the median of four trial results. The order reversal does
not establish that the copy helps or hurts performance. It does rule
out a repeatable gain in these trials. No runtime change landed.


### Reject a reply for the wrong cache report

`pool status POOL --cache-activity-only --json` requires the live owner to
confirm both `cache_only` and `activity_only` with JSON booleans. A reply
that omits `activity_only` or gives it any value other than `true` is
refused without cache rows. Ordinary status and `--cache-only` do not
require that marker.

Run the [socket regression](cache_status_scope.py) as root on a disposable
Linux host. It checks the CLI's actual reply handling with an isolated
owner fixture and does not create or alter any Pool:

```sh
unshare --mount --propagation private sh -ec '
  mount -t tmpfs -o size=32m tmpfs /run
  mkdir -p /run/tidefs
  exec python3 "$1" "$2"
' sh "$PWD/validation/owner-cache-scan/cache_status_scope.py" /path/to/tidefsctl
```

### Compare cache-only and full Pool status

Use `tidefsctl pool status POOL --cache-only --json` when you need the
mounted read cache without querying Pool capacity, topology, or inode
stats. If a mount or its retirement tally is missing, use the coverage
fields to distinguish unavailable activity from zero activity. The
query includes governor charges and the buffered manifest breakdown.
See the [cache status contract](../../docs/cache-authority-model.md#read-mounted-cache-stats-without-a-pool-data-turn).

Add `--compare-status --rounds 3` to `simultaneous.py` to alternate
full and cache-only calls against the same running owner. After each
trial, the fixture checks that the two queries agree on the sampled
read-cache activity, charge, and residency fields while readers are
idle. One mounted run on Linux `7.0.0-44-generic` checked 30,861 warm
reads, 6,858 scan reads, and 2,413 files after read-only reimport. The
warm Pool kept the same charge with no fills or evictions during the
measured reads.

The table counts status calls that overlapped the readers. The elapsed
time includes starting and running the CLI. The calls alternate rather
than sampling the same instant, and this run does not establish a
latency bound. The cache-only query still returns incomplete samples
when a cache table is busy.

| Scan placement | Pool queried | Query | Complete / busy / incomplete | CLI median / p95 |
| --- | --- | --- | ---: | ---: |
| No scan | Warm | full | 20 / 2 / 1 | 217 / 522 ms |
| No scan | Warm | cache-only | 21 / 0 / 2 | 182 / 540 ms |
| No scan | Other | full | 21 / 0 / 0 | 261 / 694 ms |
| No scan | Other | cache-only | 22 / 0 / 0 | 225 / 706 ms |
| Same Pool | Warm | full | 24 / 5 / 1 | 339 / 860 ms |
| Same Pool | Warm | cache-only | 26 / 0 / 4 | 299 / 975 ms |
| Same Pool | Other | full | 26 / 3 / 0 | 222 / 659 ms |
| Same Pool | Other | cache-only | 28 / 0 / 0 | 241 / 818 ms |
| Other Pool | Warm | full | 26 / 0 / 2 | 203 / 331 ms |
| Other Pool | Warm | cache-only | 28 / 0 / 1 | 135 / 400 ms |
| Other Pool | Other | full | 17 / 9 / 0 | 163 / 371 ms |
| Other Pool | Other | cache-only | 28 / 0 / 0 | 125 / 402 ms |


### Compare warm reads with and without status polling

Run `python3 -B validation/owner-cache-scan/status_polling.py TIDEFSCTL SCRATCH`
in the [private mount namespace](#run-the-workload). The workload rotates
four arms across four rounds. Each arm warms 32 files of 128 KiB and then
checks 768 reads after dropping clean Linux pages. Each poll starts a CLI
process. The poller waits for each response and aims for 100 ms between
starts, so slower calls reduce the actual rate. The peer Pool serves no
file reads; it controls for launching the CLI and serving status on a
separate owner in the same guest.

On Linux `7.0.0-44-generic`, using the cache status build tested for
`tidefs/tidefs@d55eb404df` (built at `tidefs/tidefs@a8b2fbdb0b`), all
12,288 measured reads hit the owner cache and returned exact bytes. No
arm filled or evicted an entry during measurement. After read-only
reimport, the fixture checked all 32 files again. The table shows medians
of four arm runs for throughput and read p95, and totals for overlapping
status calls. Throughput includes page-drop advice and byte checks; the
per-read latency measures `pread` only.

| Status polling | Warm MiB/s | Warm read p95 | Complete / busy / incomplete |
| --- | ---: | ---: | ---: |
| None | 4.56 | 82.9 ms | 0 / 0 / 0 |
| Full, hot Pool | 5.22 | 64.7 ms | 87 / 13 / 15 |
| Cache-only, hot Pool | 7.67 | 46.6 ms | 89 / 0 / 14 |
| Cache-only, peer Pool | 5.05 | 62.7 ms | 117 / 0 / 0 |

Cache-only returned no busy replies in this run. The hot Pool could
still report incomplete samples while its cache was busy. Guest CPU
steal ranged from 39.7% to 45.4% per arm run. The no-polling control
varied from 3.33 to 7.52 MiB/s, and some polling arms ran faster than
that control. These timings do not establish an effect on foreground
reads or qualify a read-speed improvement. The observed status rates
were about 1 to 3 calls per second, not a sustained 10 calls per second.

### Compare cache-only polling at full owner-cache occupancy

Run `python3 -B validation/owner-cache-scan/dense_status_poll.py TIDEFSCTL SCRATCH`
in the [private mount namespace](#run-the-workload). Set the soft file
descriptor limit to at least 4,096. Allow time for setup and reimport:
each complete four-round run took about 10 minutes on the test guest.

Two writable Pools retain 32 and 1,024 whole files of 8 KiB. Each arm
reads the same 32 hot files through held descriptors after advising
Linux to drop their clean pages. Rotate the Pools and alternate polling
order across four rounds. The poller launches one cache-only CLI at a
time, aiming for 100 ms between starts but waiting for slower replies.
The control does not poll during the read batch.

Two complete runs on Linux `7.0.0-44-generic` with the release runtime
from `tidefs/tidefs@29868f8430` checked 24,576 exact owner-cache hits and
2,112 files after fresh read-only import. The cache charges stayed at
265,040 and 8,480,784 bytes. No measured batch missed, filled, evicted,
or invalidated an entry. One earlier attempt reached its harness time
limit and does not contribute to these results.

The table gives medians across the four rounds of each run and counts
status calls that overlapped the timed batch. Read p95 measures `pread`;
throughput includes discard advice and byte checks. Status time includes
CLI startup, so it does not measure hold time for the cache lock.

| Run | Resident files | Polling | Reads/s | Read p95 (ms) | Complete / busy / partial |
| --- | ---: | --- | ---: | ---: | ---: |
| First | 32 | Off | 258.0 | 11.152 | — |
| First | 32 | On | 537.9 | 6.708 | 25 / 0 / 0 |
| First | 1,024 | Off | 264.8 | 10.198 | — |
| First | 1,024 | On | 398.0 | 6.588 | 32 / 0 / 0 |
| Repeat | 32 | Off | 184.4 | 17.705 | — |
| Repeat | 32 | On | 271.0 | 9.128 | 28 / 0 / 3 |
| Repeat | 1,024 | Off | 199.7 | 15.649 | — |
| Repeat | 1,024 | On | 222.8 | 12.365 | 33 / 0 / 1 |

At full occupancy, 65 of 66 overlapping status calls returned complete
samples; the other marked its sample partial. No call returned busy.
Polling coincided with higher median throughput in both runs. Guest
CPU steal ranged from 36.5% to 49.5%, and the poller did not sustain
10 calls per second. This comparison does not isolate a causal read
speed change or justify moving residency accounting onto the read path.
To test the cost of the table walk, measure the cache-lock interval
rather than inferring it from end-to-end CLI time.

### Measure the mounted cache snapshot under its lock

Use a diagnostic build to time the read-cache snapshot independently of
CLI startup, owner response handling, and serialization. In a separate
worktree, replace the body of `DatasetReplacementHandle::read_cache_stats`
in `apps/tidefs-posix-filesystem-adapter-daemon/src/fuse_vfs_adapter.rs`
with this code. Build with `cargo build --locked --release -p tidefsctl`.
Do not install this diagnostic build for normal use.

```rust
let cache = self.page_cache.try_lock().ok()?;
let started = std::time::Instant::now();
let sample = cache.sample();
let elapsed = started.elapsed();
drop(cache);
eprintln!("tidefs-cache-sample-lock {}", elapsed.as_nanos());
Some(sample)
```

Run `python3 -B validation/owner-cache-scan/cache_sample_lock.py TIDEFSCTL SCRATCH`
in the [private mount namespace](#run-the-workload). Set the soft file
descriptor limit to at least 4,096. The fixture warms 32 and 1,024
8 KiB files on separate writable Pools. It checks the occupancy, charge,
and counters at every poll. It issues one cache-only request at a time
and alternates which Pool goes first. Each request must match one new
marker in the owner log. No foreground reader runs during polling.

Two runs on Linux `7.0.0-44-generic` used the release runtime from
`tidefs/tidefs@4ff15bc8df` with only the diagnostic edit above. Each run
checked 64 samples per occupancy and all 1,056 files after fresh
read-only import. The table reports wall time. The snapshot interval
starts after acquiring the lock and stops before releasing it. It
includes scheduling delays during the sample, but excludes logging
and the lock operations themselves.

| Run | Resident files | Snapshot p50 (µs) | Snapshot p95 (µs) | Snapshot max (µs) | Client p50 (ms) |
| --- | ---: | ---: | ---: | ---: | ---: |
| First | 32 | 17.8 | 27.5 | 2,719.9 | 130.2 |
| First | 1,024 | 154.2 | 6,652.3 | 70,673.3 | 123.1 |
| Repeat | 32 | 12.6 | 32.4 | 3,760.8 | 110.5 |
| Repeat | 1,024 | 119.9 | 1,210.6 | 6,955.3 | 111.5 |

Full occupancy raised the median snapshot cost, but it did not raise
median client time in either run. The longest full-table snapshot was
70.7 ms in the first run and 7.0 ms in the repeat. These are elapsed
intervals, not CPU time or delays measured at a reader. This result
alone does not justify adding residency accounting to every cache hit.
If the tail remains a concern, measure a reader waiting for this lock
while a full-table snapshot runs.

### Measure warm read waits during cache status sampling

Use `cache-sample-reader-wait.patch` in a separate Linux worktree at
`tidefs/tidefs@8c1fe03f9a`. Apply it with `git apply` and build that
worktree with `cargo build --locked --release -p tidefsctl`. Use this
binary only for the diagnostic. The patch logs both intervals after
releasing the read-cache mutex.

Start with a cleanly exported, disposable single-file member `MEMBER`
from Pool `POOL`. Seed the root with `entry-0` through `entry-1023`,
using the 8 KiB bodies from `contents(i)` in `dense_status_poll.py`:
repeat the little-endian 16-bit value `i + 1` 4,096 times. Set the soft
file descriptor limit to at least 4,096. In the
[private mount namespace](#run-the-workload), run:

```sh
python3 -B validation/owner-cache-scan/cache_sample_reader_wait.py \
    TIDEFSCTL MEMBER SCRATCH --pool POOL
```

The fixture copies `MEMBER` into `SCRATCH` and imports the copy read-only.
It fills all 1,024 owner-cache slots and rereads the same 32 files
through held descriptors. It discards clean Linux pages and checks
exact bytes on every read. Four paired rounds alternate the order of
the no-polling and cache-only polling arms. The poller launches one CLI
process at a time and aims for 100 ms between starts.

The fixture matches one lock-acquisition interval to each foreground
`pread` and one snapshot interval to its enclosing status call. It
intersects intervals on the same live cache and monotonic clock. The
read interval spans the call to acquire the mutex, not the cache lookup
or copy. The status interval spans the snapshot itself. Scheduling can
extend either interval. An intersection shows concurrent snapshot and
acquisition intervals, not how long the reader slept or would have
waited without polling. The logging also changes request timing, so
use this diagnostic for overlap, not as a throughput benchmark.

On Linux `7.0.0-44-generic`, two complete runs checked 32,768 exact
owner hits at a stable charge of 8,480,784 bytes. Each run verified all
1,024 files after a fresh read-only import. The source member digest
was unchanged. Setup timeouts and one timed run that did not finish
reimport are excluded.

The table shows medians of batch p95 acquisition intervals, counts of
intervals at least 100 µs, and overlap with a logged snapshot. Each arm
contains 8,192 reads.

| Run | Polling | Acquisition p95 (µs) | Acquisitions ≥100 µs | Overlaps (≥100 µs) | Longest overlap (ms) |
| --- | --- | ---: | ---: | ---: | ---: |
| First | Off | 5.00 | 12 | 0 (0) | — |
| First | On | 5.09 | 41 | 28 (25) | 5.99 |
| Repeat | Off | 5.34 | 13 | 0 (0) | — |
| Repeat | On | 3.97 | 34 | 27 (25) | 20.20 |

Across the polling arms, 308 queries returned complete samples and
five returned partial samples. Of the 16,384 reads in those arms,
55 overlapped a snapshot. Long acquisitions were more frequent with
polling, but batch p95 did not move in the same direction in both
runs. Guest CPU steal ranged from 38.1% to 43.6%. Keep the existing
accounting: the experiment identifies a rare overlap, but does not
establish the cost of a replacement on every foreground hit or show
a throughput effect.

### Check a persistent watch as mount count increases

On Linux `7.0.0-44-generic`, the release build at
`tidefs/tidefs@768fa7c883` compared one registered FUSE mount with 16
mounts in the same Pool. Only the root served foreground reads. The
other 15 mounts held empty datasets. The test reimported the same
member read-only for each block, in order 1, 16, 16, 1, and reversed
the order of watch and no-watch batches within each block.

The watcher used one `--cache-activity-only --json --watch-ms 20`
process per watch batch, with startup outside the timed interval. Both
arms made 3,072 buffered reads of the same 32 files of 8 KiB per batch,
dropped clean Linux pages before each read, and compared the bytes.
Across all 16 batches, the owner counted 49,152 hits with no miss, fill,
eviction, or invalidation. The final import checked all 32 files again.
The exported member digest did not change.

| Mounts | Complete / incomplete read samples | Watch rows/s | Median batch p99, no watch / watch |
| ---: | ---: | ---: | ---: |
| 1 | 1,210 / 18 | 35.7–39.7 | 64.4 / 18.6 ms |
| 16 | 1,296 / 17 | 34.3–41.4 | 49.4 / 25.1 ms |

Incomplete rows withheld the aggregate and accounted for every mount
in coverage. All measured GETATTR samples reported complete coverage.
Guest CPU steal ranged from 36.5% to 39.0% per batch, and neither
topology sustained 50 rows/s. The lower observed p99 with polling does
not establish a polling speedup or isolate cache-lock cost. These
results cover one active dataset and one watcher, not hosts with
many active datasets or many watchers. Keep sampling unchanged.

| Evidence | SHA-256 |
| --- | --- |
| Release CLI | `b4f4dca4e5729dc905de18680c7c6364192627a4509057716b2176673d92062a` |
| Diagnostic runner | `2cf0714a2439318f0c8ffd2e8562b169bab378c68b14a817f259f65eff2324c7` |
| Mounted run | `a9df376347ea2c4207a211a2b28e98af78eb1ba9fad1c290897649879489559c` |

### Check cache status across dataset mounts

Run the lifecycle check in a [private mount namespace](#run-the-workload).
It compares full and cache-only status while the readers are idle on two
real FUSE Pools. The first Pool has a root and a child dataset, each
with one 64 KiB file. The second Pool stands in for another workload
on the same host.

```sh
python3 -B validation/owner-cache-scan/cache_lifecycle.py TIDEFSCTL SCRATCH
```

Three runs of `tidefs/tidefs@0c4f748185` on Linux `7.0.0-44-generic`
matched these results for the first Pool. Retained bytes include tables.

| State | Sampled mounts | Hits since import | Fills since import | Retained bytes |
| --- | ---: | ---: | ---: | ---: |
| Root and child warmed | 2 | 3 | 2 | 131,448 |
| Child detached | 1 | 3 | 2 | 65,724 |
| Child reattached before first read | 2 | 3 | 2 | 65,724 |
| Child read twice after reattach | 2 | 4 | 3 | 131,448 |
| Both detached, Pool still imported | 0 | 4 | 3 | 0 |
| First status after read-only reimport | 2 | 0 | 0 | 0 |

After the owner closed the child carrier, its charged dataset row disappeared. Its counters
remained in the Pool totals. On reattach, the new child mount reported
only its own activity, and the peer Pool's totals did not change. Once
the Pool was exported, the query refused to return cache stats. Each
run compared three files byte for byte after read-only reimport.


With `--detached-drain`, the control and counter-only retirement builds
both reported six hits and three fills with zero retained bytes after
all three carriers joined. The peer Pool's activity stayed unchanged,
and all three files matched after fresh import. An adapter test held
each cache lock in turn and confirmed that retirement still copied the
other cache's counters without waiting. These checks do not time close.

### Distinguish direct reads from owner-cache probes

Run `python3 -B validation/owner-cache-scan/read_counter_boundary.py TIDEFSCTL SCRATCH`
in the [private mount namespace](#run-the-workload). The fixture reads
a 128 KiB file on a fixed read-only local FUSE mount. It matches each
observed FUSE `READ` to its reply, checks exact bytes, and compares
cache-only snapshots within the same import. It holds both descriptors
open so their close policy does not change owner residency between reads.

Two runs on Linux `7.0.0-44-generic` used the runtime from the cache
import ID change at `tidefs/tidefs@3a04a33e81`. Each run produced these
request and counter deltas:

| Read | FUSE `READ` replies | Owner hits | Owner misses | Owner fills |
| --- | ---: | ---: | ---: | ---: |
| Opened `O_DIRECT`, before any fill | 1 | 0 | 0 | 0 |
| Buffered, before any fill | 1 | 0 | 1 | 1 |
| Buffered, Linux pages warm | 0 | 0 | 0 | 0 |
| Opened `O_DIRECT`, both caches warm | 1 | 0 | 0 | 0 |
| `O_DIRECT` added to the buffered descriptor with `F_SETFL` | 1 | 0 | 0 | 0 |
| Buffered again, after discarding Linux pages | 1 | 1 | 0 | 0 |

The first fill added 131,260 bytes of owner charge, including tables.
The direct reads left the charge and replacement state unchanged. The
owner hit advanced the resident copy by one replacement chance. Both
files matched after reimport. The `fixed_reads_inline_*` counters can
move on the same direct reads: they describe read dispatch, not cache
hits or misses. In this build, the reads opened with `O_DIRECT` used
the inline fallback because deferred reads were not configured.

Use `hits + misses` as the denominator for owner-cache probe rates.
It does not count all application reads or all FUSE `READ` requests.
A zero denominator means there were no counted probes in that interval.
This check does not measure storage I/O or direct-read performance.

### Compare activity-only and cache-only polls

Use `tidefsctl pool status POOL --cache-activity-only --json` for
import-scoped read-cache counters. Use `--cache-only --json` when you
also need charge, residency, history, or dataset rows. Both accept a
single live filesystem Pool. The lifecycle fixture compares both
projections during child detach, drain, last unmount, and reimport.
A CLI with this flag needs an owner that supports it; it does not
fall back to the wider query.

To compare polling cost, [prepare a dense exported member](#measure-warm-read-waits-during-cache-status-sampling)
and run this check in the [private mount namespace](#run-the-workload).
Use a soft file descriptor limit of at least 4,096. The check copies
`MEMBER` before mounting. Pass the Pool name recorded on the member.

```sh
python3 -B validation/owner-cache-scan/cache_activity_poll.py TIDEFSCTL MEMBER SCRATCH --pool POOL
```

Two runs on Linux `7.0.0-44-generic` used the same release binary for both
queries. Both sampled the same fixed read-only Pool with 1,024 resident 8 KiB
files while a reader discarded clean Linux pages and checked warm owner
hits on 32 files. Four paired rounds per run alternated poll order, with
a 100 ms target between poll starts. The runs checked 8,192 timed reads and
2,048 file contents after reimport. The lifecycle check separately compared
27 live views and checked six files after reimport.

| Run | Complete polls, cache-only → activity-only | Median complete stdout bytes | Median complete poll time (ms) | Median round warm-read p95 (ms) |
| --- | ---: | ---: | ---: | ---: |
| First | 43 → 40 | 5,935 → 2,037 | 130.37 → 167.00 | 8.35 → 9.80 |
| Repeat | 46 → 48 | 5,935 → 2,036.5 | 131.76 → 118.47 | 11.69 → 10.96 |

One activity-only poll in the first run withheld the incomplete aggregate;
no poll returned an owner-busy refusal. Complete replies shrank by 66%.
Warm-read p95 improved in two of four pairs in each run. Guest CPU steal
was 39.0% and 38.1%. These end-to-end CLI timings include process launch
and owner scheduling. They do not establish a poll-latency or reader
speedup. The narrower route skips the residency walk and charge lookup.

### Measure cache polls with a ready listener

The live owner waits for socket readiness instead of sleeping after an
empty nonblocking accept. The 50 ms idle timeout still lets it observe
shutdown sources that do not wake the socket. This changes neither
request admission nor how the owner samples or reports cache counters.

Compare two release builds that differ only in the listener wait. Use
the same sealed read-only FUSE image within each run, with 128 resident
8 KiB files. For each of four paired rounds, alternate which build runs
first. Repeat with the order reversed. Test 20 idle samples per route
per import, with randomized delays between 58 and 112 ms. Send the same
activity-only request through the CLI and through a fresh Unix socket.
The socket measurement skips CLI launch and discovery.

The table gives timings from the first run / repeat. The loaded CLI
rows include only complete polls overlapping a stream of exact warm
owner-cache reads at a target poll interval of 100 ms.

| Request | Median, sleep → readiness (ms) | p95, sleep → readiness (ms) |
| --- | ---: | ---: |
| Idle socket | 21.07 → 0.52 / 16.69 → 0.52 | 48.48 → 1.33 / 45.00 → 1.54 |
| Idle CLI | 32.87 → 4.54 / 34.10 → 4.25 | 52.72 → 9.13 / 57.86 → 9.61 |
| Loaded CLI | 42.31 → 5.34 / 40.77 → 6.32 | 47.43 → 11.99 / 42.60 → 8.84 |

Both idle routes improved in all eight matched pairs. Under load, the
sleep build gave 31 complete read-cache samples and withheld one
incomplete aggregate. The readiness build gave 32 complete samples.
There were no owner-busy replies. Per-round warm-read p95 medians were
119 → 107 µs and 113 → 105 µs; the run had no no-poll control and does
not establish a foreground read speedup.

All 49,152 timed warm reads returned exact bytes, with matching owner
hit and hit-byte counts and unchanged charge. The owners refused wrong
Pool UUIDs, removed the socket on export, and reported the Pool as
unavailable until reimport. The Pool UUID stayed the same across
imports; the cache import IDs changed. Fresh imports checked 256 files
and the exported images stayed unchanged. The separate detached-drain
check also verified three files, three retired mounts, two exported
refusals, and one refused drain. The measurements cover mounted Linux
FUSE, not other carriers or host-wide polling at scale.

| Evidence | SHA-256 |
| --- | --- |
| Sleep baseline CLI | `09e7c6de2c112c779410114727dbe278f3a7ce53b744c52d30aaa5340dac7581` |
| Readiness CLI | `fc0943ed05b0fee133987c8a4731ebff7c63f8a7cdefbb3be3969dee6bcb582c` |
| First run | `7a27178d4b4916925dd46ce3dd4e52eb1d5ca8444d56c2efcab2c9848fc2881c` |
| Repeat run | `9d4c9c7e1ed614371bb819478f0c629fb5c176f365df429c07b53fad5f2cd222` |

### Measure foreground cost at matched poll cadences

On Linux `7.0.0-44-generic`, use the readiness build and two fixed
read-only FUSE Pools. Each Pool retains 1,024 files of 8 KiB. Read 32
files from one Pool, discarding the corresponding Linux pages before
each read. Check the returned bytes and the owner's hit and hit-byte
counts. The other Pool keeps the same cache occupancy and serves no
data reads during each batch.

Compare no polling with `--cache-activity-only --json` and
`--cache-only --json` against either Pool. The no-poll arm brackets
the read batch with the same status checks as the other arms but makes
no status calls during the batch. One CLI process runs per target tick;
the poller skips missed ticks. Rotate the five arms across five rounds
and reverse their order for the repeat. Alternate which Pool serves
the foreground reads. Each batch contains 4,608 verified owner hits.
A 100 ms target produced about 11–12 polls per measured second, including
the poll at the start of each short batch. A 20 ms target produced
about 50–52.

The table gives median paired ratios to no polling, first run / repeat.
Batch time includes discarding the Linux pages and checking bytes.
Read p99 measures only `pread` time within each batch. Ratios above 1
mean longer waits with polling.

| Target interval | Cache query and Pool | Batch time ratio | Read p99 ratio |
| --- | --- | ---: | ---: |
| 100 ms | Activity-only, reading Pool | 1.02 / 1.03 | 1.07 / 1.09 |
| 100 ms | Cache-only, reading Pool | 1.01 / 1.02 | 1.07 / 1.03 |
| 100 ms | Activity-only, idle Pool | 1.02 / 1.02 | 1.03 / 1.03 |
| 100 ms | Cache-only, idle Pool | 1.00 / 1.07 | 1.03 / 1.10 |
| 20 ms | Activity-only, reading Pool | 1.05 / 1.06 | 1.31 / 1.37 |
| 20 ms | Cache-only, reading Pool | 1.07 / 1.05 | 1.49 / 1.33 |
| 20 ms | Activity-only, idle Pool | 1.05 / 1.03 | 1.23 / 1.28 |
| 20 ms | Cache-only, idle Pool | 1.06 / 1.05 | 1.32 / 1.37 |

At 20 ms, every paired read p99 rose, including when polling the idle
Pool. At 100 ms, the paired median changes were smaller. Polling the
reading Pool did not consistently cost more than polling the idle Pool.
This comparison includes CLI startup and shared guest scheduling, so
it does not isolate a cache-lock bottleneck. Use activity-only when you
need counters but not residency or charge. Complete replies were about
61% smaller (median 2,330 versus 5,935 bytes). This does not establish a
foreground latency advantage for activity-only or a universal safe
polling interval.

All 460,800 timed reads matched, with no cache fills or evictions during
the measured batches and no counter changes in the idle Pool. Of 1,118
polls, eight withheld incomplete read-cache aggregates; all eight
sampled the reading Pool. No poll returned an owner-busy refusal. Each
of four runs checked 2,048 files after fresh imports. Both exported
images stayed unchanged. Guest CPU steal was below 0.1% in each run.
No sampling or cache-policy change follows from this test.

| Evidence | SHA-256 |
| --- | --- |
| Readiness CLI | `fc0943ed05b0fee133987c8a4731ebff7c63f8a7cdefbb3be3969dee6bcb582c` |
| 100 ms first run | `5bf4c98908fd1b4d384f16873aef3cb9addc0be779edd24ecf443e7cba7aea79` |
| 100 ms repeat | `18564650adf58e6667bb92d961f054c0553dda18ef77c5f7309b9b45bb1511ad` |
| 20 ms first run | `6c111b578afe2969647b21f03ba54b5d768db310de31dd0f99f8eafcba5400da` |
| 20 ms repeat | `5a84c4270f81f1e22a5caee400841956429c45984e46f7a3d03129f335c6ee51` |

### Distinguish a busy cache table from missing coverage

Run `status_polling.py TIDEFSCTL SCRATCH --rounds 1 --passes 48` in the
private runtime. A partial response from a healthy mounted Pool must
count the contended payload table in both `busy_mounts` and
`unavailable_mounts` and leave activity, residency, and history null.
A top-level `owner_busy` is a separate refusal. The focused adapter
tests hold or poison a cache mutex to check both outcomes without
depending on the poller catching contention.

On Linux `7.0.0-44-generic`, the release CLI from
`tidefs/tidefs@e35a08c62a` checked 6,144 reads and reopened all 32 files
after reimport. On the reading Pool, five full and three cache-only
polls withheld the aggregates and identified contention. Three other
full polls returned `owner_busy`. All 46 cache-only polls on the idle
peer reported complete coverage. Guest CPU steal was 39.8–42.9%, so
use the run for correctness, not timing. A larger run timed out during
seeding and produced no polling samples.

| Evidence | SHA-256 |
| --- | --- |
| Release CLI | `4df605ed913deb211ae711f17779d7a78ff648e184bc849c5066e1994e46d379` |
| Mounted poll run | `d94a0cdec0dd2b69569f4d6f496134858c3216c9dad7b9701907f6f5e869c9f0` |

### Distinguish idle cache datasets from unmounted datasets

Run the check in the [private mount namespace](#run-the-workload):

```sh
python3 -B validation/owner-cache-scan/cache_idle_datasets.py TIDEFSCTL SCRATCH
```

The check compares full JSON, cache-only JSON, and text status. The
root and child start idle. Warming the root moves it out of the idle
list and into the charged rows. Unmounting the child removes its ID.
Remounting restores it. A read-only import without host cache credit
still shows both idle datasets and returns the original file bytes.
Activity-only status never includes the idle list. Use `--control`
with `tidefs/tidefs@5a767adce0` to check the previous report.

### Watch host cache admission

Run the check in the [private mount namespace](#run-the-workload):

```sh
python3 -B validation/owner-cache-scan/cache_watch_admission.py TIDEFSCTL SCRATCH
```

Two mounted Pools share one host slot. Check the activity-only watch,
one-shot activity, cache-only, and full JSON. When the reserved Pool
exports, the bypassed Pool keeps `slots_busy` until reimport, even
though the slot is free. The first watch refuses the successor import.
On the new import, three exact reads produce one fill and two hits.
The check also covers unconfigured policy, zero slots, and malformed
policy. Use `--control` with `tidefs/tidefs@25b3c62dfd`: that owner
reports the reasons in cache-only and full JSON but omits both fields
from activity-only rows. Use `--watch-cli` to select a different
client binary. The old client can read the new fields from a new owner;
a new client cannot infer them from an old owner.

On Linux `7.0.0-44-generic`, all four old/new client-owner combinations
matched the expected counts and import transitions. The new owner on
base `tidefs/tidefs@7019c1732d` repeated the mounted check with both
clients. The cache watch lifecycle and busy-reply checks also passed.

| Evidence | SHA-256 |
| --- | --- |
| Control release CLI | `2ee78040bab03796daf751cae9ba449d51a0e47ea6cdffff75bc135d83ddc804` |
| New release CLI on the updated base | `8ce58426893878c8c795bd3d05ab18ea7f9ab40819cce5805e812104a6dc420c` |
| Admission report with the control owner | `757376a5a8d80597de342a0a16313a86cfba5f7cba803fb248188195d3d3ee09` |
| Admission report with the new owner | `f86b8d49ad6c63aecd489ed0adb24e78918fdfc3430e616a63e7079dd55f35f2` |

### Watch one live cache import

Run this check on Linux in the [private mount namespace](#run-the-workload):

```sh
python3 -B validation/owner-cache-scan/cache_watch.py TIDEFSCTL SCRATCH
```

The fixture checks the CLI arguments, refusal without a live owner,
and counter movement through a mounted FUSE read. It exports and
reimports the same Pool while the watch is paused, then verifies that
the watch refuses the new import ID rather than emitting its counters.
A separate watch stops on export; closing the output pipe ends another
watch cleanly. The fixture checks the exact file after a fresh import
and compares the exported image byte for byte by digest.

To check shutdown between samples, the fixture reads two records at a
four-second interval, then closes the pipe. On Linux `7.0.0-44-generic`,
two runs in opposite build orders observed 4.01–4.03 s from pipe closure
to exit with `tidefs/tidefs@cb832aa971`, and 32 ms in both runs with the
fix. A separate trace on the same live owner found another owner
connection in the stock watch after closing the pipe, and none with
the fix. Output to a regular file retained the same cadence. The
full-queue and replacement-import checks still passed. Use
`--stock-idle-close` to reproduce the delay with the old CLI.

Run `cache_watch_busy.py TIDEFSCTL` in a fresh private runtime to check
the CLI against scripted socket replies. The watch skips retryable
Pool status refusals without emitting samples, resumes with the same
import, and stops before emitting a successor import. Nonretryable
errors and refusals for other operations still stop the watch. This
socket test checks the client; the mounted check above exercises the
real owner and import lifecycle.

The socket check also holds back the first observation with a busy
reply, then returns a successor import at the same endpoint. The old
CLI emits the successor and attributes the busy poll to it. The fixed
CLI stops without emitting a row. A partial reply for the discovered
import still emits, and a manifest without an import ID still pins its
first validated sample. To reproduce the old behavior, run the fixture
with `--control` and `tidefs/tidefs@2b278c215c`.

On Linux `7.0.0-44-generic`, the fixed CLI passed three socket runs,
the mounted export and reimport check, and the mounted full-queue
check. The new CLI also matched the old CLI's counters against a
`tidefs/tidefs@ffc5d4ab3e` owner. The compatibility check confirmed
that the one-shot response still omits watch fields.

The skip-counter check recorded owner-busy totals of 1, 3, and 3
across three validated replies. The last reply had null activity and
did not count as a skip. The two mounted Linux queue runs recorded
two queue skips each, with no change to the owner-busy count. Both
kept the import identity and verified the data after recovery. The
new watch also read counters from the earlier `tidefs/tidefs@ffc5d4ab3e`
mounted owner without changing the one-shot response.

Run `cache_watch_queue.py TIDEFSCTL SCRATCH --startup` with a private
network namespace and `somaxconn` set to 32. The fixture leaves room
for the two discovery probes, then the first poll encounters a full
listener queue. It replaces the mounted owner before the watch can
poll again. At `tidefs/tidefs@5a767adce0`, the watch accepted the new
import because the daemon omitted the ID from `owner.json`. The fixed
owner publishes the same ID in the manifest and status. The watch
then exits with `live Pool cache import changed` and no JSON row.
Use `--startup --control` with the old build to reproduce the bug.

Both checks validate watch-only timing. The scripted replies insert two
busy polls and check that elapsed time spans the gap. The mounted check
also verifies that one-shot activity JSON has no `cache_watch` field.
On Linux the previous CLI failed this timing check because its watch
rows lacked the field. The updated CLI reported a 0.782 s gap in the
scripted test and resumed after 3.055 s and 3.049 s in two runs of the
mounted queue fixture. Each mounted queue run counted seven owner hits
and one fill after recovery, with unchanged member bytes.

Run `cache_watch_queue.py TIDEFSCTL SCRATCH` in its own private runtime
to check Linux connection queue pressure on a disposable FUSE owner.
The fixture starts the watch, pauses the owner, and holds the listener
queue full across two poll intervals. It checks that the watch emits
no samples during that interval and resumes with the same import ID
and exact counters after the owner accepts connections again. The next
record's elapsed time includes the full queue interval. The test also
checks that the watch stops on export and ends cleanly if the output
reader closes while the queue is full. The fixture derives its bound
from `net.core.somaxconn`. Set it to 16 inside a fresh network namespace
(`unshare --net`) before starting the fixture in the private mount
namespace. Do not change the setting in the host or guest's default
network namespace. The small queue isolates reconnect behavior from the
time it takes to drain thousands of sockets.

With 17 pending connections, the release watch exited on `EAGAIN`.
In two candidate runs the watch emitted nothing while the queue was
full and then resumed on the original import. Each run recorded seven
owner hits and one fill after recovery. Closing the pipe while the
queue was full ended the watch cleanly. The final read matched and the
member digest remained unchanged in both runs. The mounted import and
scripted busy-reply checks also passed. This check covers the skipped
connection, not the time to drain a production-sized backlog.

On Linux `7.0.0-44-generic`, `tidefs/tidefs@9e632b9c9e` exited after the
first retryable refusal. The candidate at `tidefs/tidefs@bbc8123c05`
skipped four busy polls, emitted two samples for the original import,
and refused the successor. Five other refusals stopped the watch.
Closing the output pipe during a busy poll ended the watch without a
JSON write. The mounted check recorded seven owner hits and one fill,
validated export and reimport behavior, and preserved the sealed image.

On Linux `7.0.0-44-generic`, compare the watch with repeated
`--cache-activity-only --json` CLI invocations and with no polling.
Use one release binary, the same two read-only Pools with 1,024 warm
8 KiB files each, and 4,608 verified owner hits per batch. Rotate the
three arms through five rounds; reverse their order for the repeat.
Both polling arms target 20 ms and deliver about 50 samples per second
within the timed read batches. They sample the Pool serving the reads.

| Poll mode | Median batch time, first / repeat (ms) | Median read p99, first / repeat (µs) |
| --- | ---: | ---: |
| None | 450.1 / 439.5 | 121.6 / 123.1 |
| Repeated CLI | 472.9 / 466.3 | 164.3 / 179.7 |
| One watch | 452.5 / 444.0 | 122.2 / 118.4 |

Against repeated launches, the watch lowered read p99 in all ten
matched rounds, with paired median reductions of 26% and 32%. Its
paired median p99 ratios to no polling were 1.01 and 0.97. This does
not show that the watch is free: one round's p99 rose 28% against no
polling. The watch also emits compact JSON, so the comparison measures
the whole client change, not process startup in isolation.

All 138,240 timed reads matched. No fill or eviction changed charge,
and the idle Pool's counters did not move. The repeated CLI withheld
seven incomplete read-cache aggregates; the watch withheld six. Neither
reported a busy refusal in these runs. Each run checked 2,048 files in
fresh imports and left both exported images unchanged. The watch adds
no owner protocol, cache policy, or sampling change.

| Evidence | SHA-256 |
| --- | --- |
| Watch CLI | `ddb9c2ed31c0f79486feb96b6a73c60badedacf85d407fce3158f74eaa97a147` |
| First run | `0f3345a4567b2206ee715950808a8b81a787f82659a84cf1e86d2b0c0350dabc` |
| Repeat run | `c5c16e9bc9b8cea91de901ad01c89acdf56764a61c6f41384b6e5aef8ce28774` |

### Check the import identity of cache counters

The same `cache_lifecycle.py` fixture checks `mounted_read_cache.import_id`
in full and `--cache-only --json` status. It compares full text at the
initial mount, after the last unmount, and after reimport. Run it with
`--detached-drain` to hold a child reference open while the path is gone.
The ID must stay fixed through carrier changes, differ across the two
Pools, and change on reimport even though the Pool UUID has not changed.

Three runs on Linux `7.0.0-44-generic` checked 42 live observations, six
export refusals, and nine exact file reads after reimport. Two runs held
a child descriptor through a refused drain. Full JSON, cache-only JSON,
and the text checks matched. The identifier stayed out of `owner.json`.
The same fixture rejected the older owner at the first missing ID.

For cache rates, key the baseline on both `pool_uuid` and `import_id`.
Start a new baseline when the import ID changes. If either the ID or
`activity` is missing or null, skip that sample for rate calculations.
Do not treat a decrease within a series as a delta. The identifier does
not measure activity or order imports.

### Check activity from closed mounts

`cache_lifecycle.py` also checks `mounted_read_cache.retired_activity`
in full and cache-only JSON and `activity from closed mounts` in full
text status. Activity-only JSON includes the same retired tally, both
as a one-shot query and in the persistent watch.
On Linux `7.0.0-44-generic`, the older owner failed at the missing
field. The new owner passed one normal lifecycle and two with detached
readers. The detached mount's reads remained live after a refused close.
After the final descriptor closed, four child hits and one fill moved
into `retired_activity` without changing the Pool total. Another mount
of the same dataset started with fresh live counters. When the last
mount closed, the retired contribution equaled total activity. Reimport
reset the counters, and all nine file checks returned exact bytes.

The activity-only extension matched full and cache-only status at 21
watch checkpoints across three runs on Linux `7.0.0-44-generic`. In two
runs with a detached reader, the retired tally stayed zero until the
carrier closed, then showed four hits and one fill without changing the
Pool total. The retired tally equaled the total after the last unmount
and reset on reimport. All nine file checks returned exact bytes. The
prior owner omitted the new field; the prior CLI showed it when connected
to the new owner. The field added 1,172–1,192 bytes per watch row in these
runs. This is a response-size measurement, not a read-latency claim.

A separate mounted dense-cache check completed 1,024 warm reads and
verified all 1,024 files after reimport. The median complete activity-only
reply was 4,048 bytes, versus 7,603 bytes for cache-only. One activity-only
reply included the retired tally but withheld the live total because a
mount was busy. Guest CPU steal was 37–39%; use these results to check
the response shape and size, not latency.

### Check a warm mapping across live rollback

In the [private mount namespace](#run-the-workload), run both scopes:

```sh
python3 -B validation/owner-cache-scan/mapped_rollback.py TIDEFSCTL SCRATCH root
python3 -B validation/owner-cache-scan/mapped_rollback.py TIDEFSCTL SCRATCH child
```

The fixture uses the default writable FUSE profile with `noatime`. It
warms both owner caches and reads a page from an existing shared read-only
mapping. After rollback, it loads the same page without dropping pages or
reopening the file. The mapping must return the snapshot bytes, the
other mount's cache must keep its charge, and its next buffered read
must hit the owner cache.

On Linux `7.0.0-44-generic`, three runs per scope passed using the
owner built for `tidefs/tidefs@2b278c215c`. The traced page load sent no
FUSE READ before rollback. After rollback, it sent one 64 KiB READ and
the next load hit the Linux page cache. Each rollback released 65,724
bytes of owner-cache charge from the target while leaving the other
mount's charge and counters unchanged. All twelve file comparisons
after reimport matched. This checks a completed rollback with an
existing mapping, not racing faults or writable mappings.

### Preserve root access options on remount

Run this check in the [private mount namespace](#run-the-workload):

```sh
python3 -B validation/owner-cache-scan/root_remount_access.py TIDEFSCTL SCRATCH
```

The fixture checks the same Pool owner's initial root, a read-only
replacement, and a writable replacement. The `dev,allow_other` arm
opens a 1:3 character device and reads a world-readable file as UID 65534.
The default arm and a named filesystem attached to each Pool must refuse
both operations. The read-only replacement must refuse creating an ordinary
file. `--reference` reproduces the option loss on `a975f4185a`.

### Preserve the root mount source on remount

Run this check in the [private mount namespace](#run-the-workload):

```sh
python3 -B validation/owner-cache-scan/root_remount_source.py TIDEFSCTL SCRATCH
```

The fixture checks the source reported by `findmnt` before and after
read-only and writable replacements under the same Pool owner. It runs once
with a custom `--fs-name` and once with the default. Named attachments must
still report `tidefs`. `--reference` checks for the old reset on `bceee1c7b8`.

### Check the live FUSE export mountpoint

Run this check in the [private mount namespace](#run-the-workload):

```sh
python3 -B validation/owner-cache-scan/export_mountpoint.py TIDEFSCTL SCRATCH
```

A successful receipt reports the primary path checked before unmount.
The fixture covers a supervised root at its initial path, a replacement
path after remount under the same owner, and a detached root with a named
filesystem still mounted. An unmanaged mount under the replacement must
refuse export without a completion receipt. The fixture reopens each Pool
read-only and checks its data. `--reference` reproduces the empty path
on `ad35fe6524` with a mounted root.

The ignored daemon test below uses a real Linux FUSE mount and owner
socket. It then invokes a delayed export at the handler, after the first
request admitted shutdown, to reproduce the registry ordering without a
race between test processes. The first request returns the checked path;
the delayed request refuses without a completion receipt. This test uses
a development store and does not exercise member-label export.

```sh
unshare --mount --propagation private sh -ec '
  mount -t tmpfs -o size=8m tmpfs /run
  mkdir /run/tidefs
  cargo test --locked -p tidefs-posix-filesystem-adapter-daemon --lib \
    pool_export_receipt_requires_winning_fuse_shutdown_admission -- --ignored --nocapture
'
```

### Preserve fixed page retention on root remount

Run `python3 -B validation/owner-cache-scan/root_remount_retention.py TIDEFSCTL SCRATCH`
in the [private mount namespace](#run-the-workload). The fixture reads
a 64 KiB file through repeated buffered opens, unmounts and remounts the
managed root on the same imported Pool, and repeats the opens. On a
fixed read-only import, Linux must answer them without owner READs. It
then opens the Pool writable, changes and syncs the bytes, and checks
that both the writable root and a read-only replacement carrier still
send owner reads. A fresh read-only import must return the changed file.

On Linux `7.0.0-44-generic`, the build tested for
`tidefs/tidefs@596efe42de` reported eight misses and fills after the
fixed root remounted. With the fix, the initial root and replacement
both reported zero owner reads across eight warm reopens. The writable
root and its read-only replacement each still sent eight owner reads.
The changed bytes matched after fresh read-only import. This validates
request elimination and authority selection, not throughput.

The offline-installed stock QA package `09e2e0674` also passed on VM102
with `7.0.0-44-generic`. Both fixed phases recorded zero owner reads
across eight reopens. On the writable Pool the root recorded eight
hits; its read-only replacement recorded eight misses and fills.
Cold import returned the exact changed bytes. This does not explain the
writable-import assertion previously observed on `6.8.0-147-generic`,
or qualify the later atime change: this package predates it.

The same CLI passed both rows of `cache_lifecycle.py`, including
`--detached-drain`: the detached child's open descriptor still read
exact bytes, retirement preserved the Pool totals, the other Pool's
counts were unchanged, and cold imports started with new import IDs
and empty counters. All 42 closure paths verified in each disconnected
installation. Evidence indices on VM102:

| Installed check | SHA-256 |
| --- | --- |
| Root remount retention | `1f284c3adb489d5b7989d2d2361ccbce1c7cddea480d11845c3b5ad8e55eb662` |
| Cache lifecycle and detached drain | `69905c379849ea0f2ea05b2b98682ed4e17097093ddade88ff56ed54498d41ca` |

The adapter test for the exclusive-open guard holds the handle table
lock during an ordinary open of a file the caller cannot read. The
old adapter waited for the lock; the new adapter returned `EACCES`
while the lock was still held. An exclusive open of an already-open
inode still returned `EBUSY`. The mounted remount check kept the same
cache activity on read-only and writable imports, and recovered the
changed data after reimport. This verifies one fewer lock acquisition;
it does not measure reopen latency.

### Time warm reopens after read-only remount

Run `python3 -B validation/owner-cache-scan/fixed_remount_timing.py PREVIOUS FIXED SCRATCH`
in the [private mount namespace](#run-the-workload). Pass the previous
and fixed TideFS CLI binaries. The fixture uses disposable file-backed
pools on the same scratch filesystem. Each arm imports read-only,
unmounts and remounts the dataset while keeping the pool imported,
then warms 32 files of 128 KiB. It rotates arm order over six rounds so
each arm runs twice in each position. The timed operation opens one
file, reads it in full, and closes it. No arm drops pages between
opens. Throughput includes checking the returned bytes; per-operation
latency ends at close.

The Linux `7.0.0-44-generic` run used the builds tested for
`tidefs/tidefs@596efe42de` and `tidefs/tidefs@8e6545a9b7`, plus OpenZFS
kernel module `2.4.1-1ubuntu5.1` and tools `2.2.2-0ubuntu9.5`. The OpenZFS
pool used `ashift=12`, BLAKE3, no compression, and no atime updates. The
fixture checked 2,304 timed reads and 96 files after a fresh read-only
import. Before the fix, the TideFS owner recorded 768 misses and 768
fills. With the fix, it received no timed reads. OpenZFS recorded 768
ARC demand-data hits and no demand-data misses. Linux page cache and
ARC are different layers; this is a comparison of the same application
operations, not equal cache residency or limits.

The table shows medians of the six rounds. CPU steal is guest-wide,
not per-task, and is measured over each timed batch.

| Carrier | Reopens/s | Reopen p95 (ms) | CPU steal |
| --- | ---: | ---: | ---: |
| TideFS before fix | 19.6 | 191.193 | 37.9% |
| TideFS with fix | 136.3 | 33.315 | 37.5% |
| OpenZFS | 2,969.2 | 0.412 | 9.5% |

The per-round results are listed in round order, not execution order.

| Carrier | Reopens/s | Reopen p95 (ms) |
| --- | --- | --- |
| TideFS before fix | 14.4, 21.0, 18.3, 14.4, 24.1, 28.4 | 242.447, 184.896, 197.490, 261.259, 146.038, 154.361 |
| TideFS with fix | 392.5, 10.6, 20.0, 137.8, 134.8, 151.5 | 8.674, 371.527, 199.554, 33.444, 33.186, 15.759 |
| OpenZFS | 2499.4, 68.4, 7722.2, 2775.1, 5730.7, 3163.3 | 0.451, 30.932, 0.166, 0.449, 0.228, 0.375 |

The fixed build led the previous build in both metrics in four of six
rounds. Its throughput ranged from 10.6 to 392.5 reopens/s, with
24.3–43.3% guest CPU steal. OpenZFS led both TideFS builds in every
round. The request counts verify the fix; the timing spread prevents
using the median ratio as a qualified speedup. This workload does not
meet the OpenZFS performance target and does not include CephFS.

### Attribute warm fixed reopen stages

Run `python3 -B validation/owner-cache-scan/fixed_reopen_stages.py TIDEFSCTL SCRATCH`
in the [private mount namespace](#run-the-workload). The fixture warms
32 files on the same read-only Pool after a managed root remount. In
each of six rounds it reads the files through new opens and through
held descriptors, with and without tracing. The fixture checks each
128 KiB read and verifies all 32 files after fresh read-only import.

The trace matches request sends and completions by FUSE connection and
request ID. It counts only the overlap of synchronous requests with
the caller's syscall and reports `RELEASE` separately. The trace stays
on briefly after the timed calls to observe final `RELEASE` replies.
The script does not add that interval to syscall time or CPU steal.

On Linux `7.0.0-44-generic` with the build tested for
`tidefs/tidefs@8e6545a9b7`, the owner reported no new payload activity
across 768 measured reads. During 192 traced reopens, Linux issued
192 `OPEN`, 31 `GETATTR`, and 30 `LOOKUP` requests inside `open(2)`.
It sent no `READ` or `FLUSH`. All 192 `RELEASE` replies came after
`close(2)` returned. The 192 traced reads on held descriptors sent no
FUSE requests.

Median round p50 for traced `open(2)` was 1,046 µs, versus 228 µs for
`pread(2)` and 24 µs for `close(2)`. The matched FUSE intervals covered
28–84% of summed `open(2)` time per round. Time outside those intervals
includes host scheduling and kernel work that this trace cannot
separate. Asynchronous release can still consume owner capacity. This
isolates remaining operations after payload reads move into Linux;
it does not quantify a speedup or qualify performance against a reference.

#### Split owner receive, handler, and reply time

Run the same fixture with `--delivery` on a disposable Linux x86-64
guest. Use an unstripped release binary, `nm`, `readelf`, and tracefs
with user-space probes enabled. The fixture joins each `OPEN` and
`RELEASE` by connection and request ID, matches its receive and reply
on the same dispatcher thread, and probes the matching Rust handler.
The receive interval ends at return from the owner's FUSE `read`.
The fixture removes its probe definitions before leaving.

On Linux `7.0.0-44-generic` at `tidefs/tidefs@768fa7c883`, each run
checked 768 reads and 32 files after read-only reimport. Each joined 192
opens and 192 releases. The traced held-descriptor reads issued no FUSE
requests, and the reopens had no `READ`, `FLUSH`, or owner payload
counter changes. The first run counted 192 release replies after
`close(2)` returned; the repeat counted 186.

These shares divide summed intervals by summed request time, from kernel
send to kernel completion. They do not measure CPU time.

| Request | Before daemon receive, first / repeat | Inside handler, first / repeat |
| --- | ---: | ---: |
| `OPEN` | 97.3% / 82.6% | 1.2% / 9.9% |
| `RELEASE` | 97.5% / 73.4% | 1.0% / 6.2% |

The receive interval includes kernel delivery and scheduling before the
owner can run. Guest CPU steal ranged from 28% to 46% across traced
reopen rounds. The trace shows where elapsed time accumulated on this
guest; it does not separate dispatch scheduling from kernel delivery or
predict throughput on a dedicated host. Runtime behavior did not change.

| Evidence | SHA-256 |
| --- | --- |
| First run | `1cd8aa27e65154210de267f2691e7563a22a285bf99f141e14db9755ce7053ba` |
| Repeat | `dfb2fe134f1202268931ffd908b08904c8545659314b99fea6d6cf0f1ecf0308` |

#### Attribute pre-receive time to dispatcher state

Add `--scheduler` to `--delivery` to split the pre-receive interval
using `sched_switch` and `sched_wakeup` on the matched dispatcher thread.
The fixture reports each interval as running, runnable, blocked, or
unknown. It does not infer a state before the first matching event.

In two six-round runs on the same guest and release binary, we paused
the test host's idle CPU burner and restored it afterward. The guest
recorded zero steal ticks during the traced reopen batches. Each run
checked 768 reads and verified 32 files after read-only reimport. The
fixture matched 192 opens and 192 releases per run. Held-descriptor reads
sent no FUSE requests, and warm reopens changed no payload counters.

| Request | Time before receive, share of request | Running | Runnable | Blocked | Unknown |
| --- | ---: | ---: | ---: | ---: | ---: |
| `OPEN`, first | 65.8% | 79.9% | 9.7% | 5.6% | 4.8% |
| `OPEN`, repeat | 66.1% | 71.9% | 9.3% | 13.6% | 5.2% |
| `RELEASE`, first | 67.4% | 13.0% | 15.7% | 71.3% | 0.0% |
| `RELEASE`, repeat | 71.3% | 12.0% | 13.5% | 74.5% | 0.0% |

The four state columns divide time before receive, not total request
time. The guest marked the dispatcher running for most of that interval
on `OPEN`. That does not tell us whether the dispatcher was in the
receive syscall or still handling earlier work. Most `RELEASE` time
before receive was blocked; the scheduler trace does not name the wait.
We changed no runtime behavior.

| Evidence | SHA-256 |
| --- | --- |
| First run | `5a016129cd67de8f5da4f124e40dee6cee5a25b6a98da53d6b6876c4f5a66df6` |
| Repeat | `75cee5aa9327dfbf06ae7f37d0659b30da52b08d340eee7bb2fd948257a92654` |

#### Split time at receive entry

With `--delivery --scheduler`, the fixture also matches `/dev/fuse`
read entries to their returns on the same thread. It counts only time
after the kernel sends the matched request. If the read was in progress
when tracing began and its entry is missing, the fixture reports the
interval as unmatched.

In two six-round runs with the idle burner paused, the guest recorded
zero steal ticks during the traced reopen batches. Each run matched
192 `OPEN` and 192 `RELEASE` requests, checked 768 reads, and verified
32 files after read-only reimport. The held-descriptor trace had no
FUSE requests, and warm reopens changed no owner payload counters.

| Request | Before matching `read`, first / repeat | In matching `read`, first / repeat | Unmatched, first / repeat |
| --- | ---: | ---: | ---: |
| `OPEN` | 88.1% / 89.2% | 5.2% / 5.0% | 6.6% / 5.8% |
| `RELEASE` | 0.0% / 0.0% | 100.0% / 100.0% | 0.0% / 0.0% |

The table divides the interval from request send to receive return,
not total request time. Six `OPEN` reads per run had no captured entry.
In both runs, 91% of `OPEN` time the dispatcher spent in Linux's
running state before receive return was before the matching `read`
entry. The trace does not identify which earlier work used that time.
It does not support optimizing the current `read` to address most of
the observed warm `OPEN` delay. No runtime behavior changed.

| Evidence | SHA-256 |
| --- | --- |
| First run | `19a533b65ffdda682e60508bcacd2d12c7942e854ea5c6117a6ccb6c653a27a5` |
| Repeat | `dcdb068837a93a016ae13dbbe6485df267dc4a2a2e7ce1f6f16b349a88ae10cb` |

#### Defer closes to test release overlap

Add `--close-drain` to `--delivery --scheduler` to compare immediate
close after every read with closing all 32 descriptors after the last
read. Both cases open each file afresh. The fixture alternates case
order and runs each case with and without tracing. It checks that the
deferred case sends no `RELEASE` during the open-and-read loop and
completes every release by the end of the trace.

In two six-round runs with the idle burner paused, neither case
recorded guest CPU steal ticks during the measured batches. Each run
checked 768 reads and verified 32 files after read-only reimport.
Each traced case matched 192 opens and 192 releases, with no `READ`,
`FLUSH`, or changes in owner payload counters. One traced immediate
case included `LOOKUP` and `GETATTR` requests in the repeat.

| Measure | Immediate, first / repeat | Deferred, first / repeat |
| --- | ---: | ---: |
| Opens overlapping a same-thread `RELEASE` | 183 / 154 | 0 / 0 |
| Share of pre-receive `OPEN` time overlapping a same-thread `RELEASE` | 39.3% / 34.3% | 0% / 0% |
| Untraced `open(2)` median round p50 | 81.1 / 82.2 µs | 100.6 / 104.3 µs |
| Traced FUSE `OPEN` median round p50 | 49.3 / 49.8 µs | 66.0 / 57.0 µs |

Overlap counts time between receive return and reply completion for a
`RELEASE` on the same daemon thread. It does not show how quickly the
thread could have served `OPEN` without the prior request. Deferring
close also changes the spacing of opens and keeps more handles live.
The change removed the observed overlap but did not make opens faster.
Keep the immediate-close reference and the existing runtime.

| Evidence | SHA-256 |
| --- | --- |
| First run | `af3c839b36006b1884c3b6e35d5aee62e4f90ece89755f6f2653a431e21db5d2` |
| Repeat | `15df9078bb2e8d43aff31b46750402da164e8ee71302b998880708aeb967f96a` |

### Compare the open and release handle-table changes

Run `python3 -B validation/owner-cache-scan/open_close_paired.py CONTROL CANDIDATE SCRATCH`
in the [private mount namespace](#run-the-workload). The two read-only
pools remain mounted throughout the comparison. Each arm warms 32 files
of 128 KiB after a managed root remount. A pair uses the same file order
and alternates which build runs first. The timer includes each open,
full read, and close. Throughput also includes the byte check. The timer
does not wait for final asynchronous `RELEASE` replies.

The Linux `7.0.0-44-generic` candidate was a release build from
`tidefs/tidefs@29868f8430` runtime sources. To build the control, use
those same sources but restore only `fuse_vfs_adapter.rs` from
`tidefs/tidefs@88c1079051`. That removes the exclusive-open flag check
before locking, combined handle publication, and combined handle
retirement. Keep read-only page retention in both arms. Use
`cargo build --locked --release -p tidefsctl` for each build.

The first run and its repeat each checked 2,048 timed reads across eight
pairs and 64 files after fresh read-only import. Neither arm recorded
owner payload hits, misses, or fills during timing. The table shows
medians over the eight rounds. CPU steal is guest-wide for each batch.

| Run | Build | Reopens/s | Reopen p95 (ms) | CPU steal |
| --- | --- | ---: | ---: | ---: |
| First | Control | 1,056.6 | 1.156 | 26.1% |
| First | Candidate | 725.8 | 4.085 | 32.0% |
| Repeat | Control | 590.4 | 3.266 | 33.7% |
| Repeat | Candidate | 541.2 | 4.823 | 34.0% |

The table lists individual rounds in round order, not execution order.

| Run | Build | Reopens/s | Reopen p95 (ms) |
| --- | --- | --- | --- |
| First | Control | 810.3, 1565.0, 1067.9, 1756.5, 1207.7, 1045.3, 506.7, 691.7 | 4.082, 0.654, 0.691, 0.862, 1.297, 1.015, 3.175, 5.176 |
| First | Candidate | 833.4, 579.2, 618.3, 939.9, 507.5, 1995.5, 522.6, 1388.2 | 3.222, 8.090, 5.860, 2.957, 9.033, 0.608, 4.948, 1.950 |
| Repeat | Control | 573.4, 291.1, 231.1, 607.5, 828.9, 1029.6, 713.4, 154.0 | 2.632, 18.523, 28.643, 0.986, 1.515, 1.215, 3.900, 33.437 |
| Repeat | Candidate | 398.7, 1505.3, 292.5, 482.8, 1859.7, 599.7, 2050.6, 207.4 | 12.129, 0.665, 11.674, 2.666, 0.689, 6.980, 1.145, 24.653 |

The candidate led on both metrics in three of eight pairs in the first
run and five of eight in the repeat. Its medians were worse in both
runs. Guest CPU steal ranged from 19.1% to 44.1% across the
batches, and the pairwise results varied widely. The comparison does
not isolate a repeatable gain or regression. It checks the combined
changes on warm reopens, not OpenZFS or CephFS parity.

### Compare fixed warm reopens against OpenZFS and CephFS

Run `validation/local-read-progress/fixed-ceph-reference.sh TIDEFSCTL SCRATCH 8 --fixed-warm-reopens`
as root on a disposable guest. Use the [private mount namespace](#run-the-workload)
and a private network namespace with only a loopback interface. The script
starts a local Ceph monitor, manager, metadata server, and one file-backed
OSD. No production cluster or services take part.

Each carrier reopens the same 32 files of 128 KiB after two warm passes
on a fresh read-only mount. TideFS uses a managed root remount, OpenZFS
remounts after read-only import, and the two CephFS clients mount the same
data with read-only credentials. Each round measures 128 open/read/close
cycles per carrier. The order rotates and reverses across eight rounds.
A separate untimed FUSE trace counts requests sent by the reader task.
Both eight-round runs checked 4,096 timed reads and 128 files after
fresh import or remount. The counts in this paragraph are per run.

The guest ran Linux `7.0.0-44-generic`, TideFS release runtime
`tidefs/tidefs@29868f8430`, OpenZFS module `2.4.1-1ubuntu5.1` with tools
`2.2.2-0ubuntu9.5`, and CephFS/FUSE `19.2.3-0ubuntu0.24.04.3`. The
rates and p95 values are medians across the eight rounds of each run.
CPU steal is guest-wide and can include very few ticks in short batches.

| Run | Carrier | Reopens/s | Reopen p95 (ms) | CPU steal range |
| --- | --- | ---: | ---: | ---: |
| First | TideFS | 172.8 | 22.663 | 20.0–39.8% |
| First | OpenZFS | 9,581.4 | 0.102 | 0.0–40.5% |
| First | CephFS/FUSE | 73.7 | 65.595 | 38.5–40.2% |
| First | Kernel CephFS | 6,327.7 | 0.201 | 0.0–37.1% |
| Repeat | TideFS | 680.2 | 2.584 | 31.1–41.2% |
| Repeat | OpenZFS | 10,853.3 | 0.091 | 0.0–9.1% |
| Repeat | CephFS/FUSE | 152.4 | 34.688 | 36.9–39.9% |
| Repeat | Kernel CephFS | 7,320.4 | 0.154 | 0.0–34.8% |

In each run, TideFS recorded no owner payload hits, misses, or fills.
OpenZFS recorded 1,024 demand-data ARC hits and no demand-data misses.
CephFS/FUSE recorded no client Objecter reads, sparse reads, or sends.
This fixture does not collect comparable kernel CephFS cache counters.
The tested working set fits in memory. The cache budgets and durability
costs are not matched, and the fixture does not measure storage or
network throughput.

In the separate 256-reopen FUSE probe per run, neither reader sent a
`READ` request. TideFS sent 256 `OPEN` and 256 `RELEASE` requests.
CephFS/FUSE sent the same counts, plus 256 `LOOKUP`, 512 `GETATTR`, and
256 `FLUSH` requests. The trace counts describe this warmed workload,
not all requests from either client or time attributable to each request.

TideFS led CephFS/FUSE on both metrics in 15 of 16 rounds. OpenZFS and
kernel CephFS led TideFS on both metrics in all 16. Guest steal and
round variation prevent a portable speed ratio. The native-carrier gap
remains even when warm reads avoid owner payload work. A faster daemon
payload cache cannot improve that part of these reopens. Keep owner
validation on the current FUSE path. Evaluate a design that avoids the
per-open userspace round trip only if it preserves authorization and
inode lifetime guarantees under remount, unlink, and concurrent access.

#### Repeat the comparison with less host contention

On December 17, 2026, we repeated the same fixture twice with the same
TideFS release binary and carrier versions. We paused the QA host's idle
CPU burner for both runs and restored it afterward. Guest CPU steal across
the measured batches fell from 38.7% and 38.1% in the earlier runs to 1.1%
and 4.6%. These are aggregate tick ratios over the measured batches, not
a measure of whether the rest of the host was idle.

| Carrier | First run reopens/s | First run p95 (ms) | Repeat reopens/s | Repeat p95 (ms) |
| --- | ---: | ---: | ---: | ---: |
| TideFS | 2,309.8 | 0.515 | 642.2 | 1.413 |
| OpenZFS | 6,787.5 | 0.151 | 847.3 | 0.924 |
| CephFS/FUSE | 636.3 | 1.663 | 314.5 | 3.712 |
| Kernel CephFS | 1,699.6 | 0.482 | 772.9 | 1.135 |

TideFS led CephFS/FUSE on both metrics in all 16 rounds. OpenZFS led
TideFS on both medians in both runs. Against kernel CephFS, TideFS led
the throughput median in the first run and trailed in the repeat. Its
p95 median was higher in both. Each run checked 4,096 timed reads and 128
files on fresh import or remount. The FUSE request counts and measured
cache activity matched the earlier runs.

Lower steal changed the relative timings without changing the owner
payload path: TideFS still served these reads from Linux's page cache
without an owner payload probe, while each reopen still sent `OPEN` and
`RELEASE`. The earlier and later batches ran at different times under
shared host load. They do not isolate the burner's effect or establish
stable ratios between carriers. No runtime or default changed.

#### Separate held reads from fresh opens

Use the same private mount and loopback setup as the fixed warm reopen
comparison. Run `fixed-ceph-reference.sh TIDEFSCTL SCRATCH 8
--held-warm-reopens`, then repeat with `--held-warm-reopens-reverse`
to reverse the starting order. Use the script in
`validation/local-read-progress/`. Both modes use `pread` at offset zero.
One keeps a descriptor per file open outside the timed interval. The
other opens and closes a descriptor for each read. Warm the same 32
files twice before timing either mode. Rotate the four carriers and the
two widths (4 KiB and 128 KiB) and descriptor modes. Each batch checks
512 reads. The fixture checks all 128 carrier files again after remount.

These runs used Linux `7.0.0-44-generic`, the TideFS FUSE release
binary from the ACL comparison's control build, OpenZFS module
`2.4.1-1ubuntu5.1` with tools `2.2.2-0ubuntu9.5`, and CephFS/FUSE
`19.2.3-0ubuntu0.24.04.3`. The Ceph servers shared the guest with both
clients and used one file-backed OSD with one replica. All backing
images for these runs were in guest tmpfs. The table gives batch rate
medians, rounded to the nearest 100 operations per second.

| Carrier | 4 KiB held, first / repeat | 4 KiB reopen, first / repeat | 128 KiB held, first / repeat | 128 KiB reopen, first / repeat |
| --- | ---: | ---: | ---: | ---: |
| TideFS FUSE | 222,000 / 168,200 | 10,900 / 10,000 | 21,700 / 17,700 | 7,100 / 4,700 |
| OpenZFS | 90,300 / 90,600 | 39,800 / 39,800 | 25,500 / 17,700 | 17,600 / 13,300 |
| CephFS/FUSE | 5,100 / 4,700 | 1,400 / 1,300 | 4,000 / 3,600 | 1,300 / 1,100 |
| Kernel CephFS | 179,900 / 177,900 | 45,900 / 46,300 | 30,300 / 26,300 | 18,000 / 14,900 |

TideFS led OpenZFS in all 16 held 4 KiB rounds, kernel CephFS in 9,
and CephFS/FUSE in all 16. OpenZFS and kernel CephFS led TideFS in
every 4 KiB reopen round. At 128 KiB, TideFS led OpenZFS in 6 held
rounds and one reopen round, and kernel CephFS in 3 held rounds and
no reopen rounds. TideFS led CephFS/FUSE in every 128 KiB round.
At 4 KiB the paired median TideFS reopen batch took 20.2× and 15.8×
as long as the held batch. Its reopen p95 medians were 118 and 136 µs,
compared with 38 and 36 µs on OpenZFS and 32 and 30 µs on kernel CephFS.

The fixture verified 131,072 timed reads with no TideFS owner payload
hits, misses, or fills. Each OpenZFS batch recorded 512 demand-data
ARC hits and no misses. CephFS/FUSE recorded no Objecter reads, sparse
reads, or sends. The fixture does not sample comparable kernel CephFS
counters. In a separate trace for each round, the TideFS task sent no
FUSE requests on held 128 KiB reads, and one `OPEN` and one `RELEASE`
per reopen with no `READ`. CephFS/FUSE sent one `GETATTR` per held read.
These are warm, single-reader tests. They do not measure storage or
network throughput or compare the TideFS native carrier. The held and
reopen paths do different work; keep TideFS's per-open checks for fresh
opens.

| Evidence | SHA-256 |
| --- | --- |
| TideFS control binary | `d17294178c1eeae86dddf2cbe7ef23bd6f68ffbd8d8d3489fa5bd6cdc68c603d` |
| First run | `3b091654d7c108bd142de3e1f206f029b996a8119c47b19e8427a6420ac81415` |
| Repeat run | `dbbe21b11273286c46c04de517d102150cb963b9ba61da1dfb572ee54e860a5d` |

### Compare sparse mapped reads across local carriers

Use the [same-host CephFS setup](#compare-fixed-warm-reopens-against-openzfs-and-cephfs)
with a private mount and loopback network namespace. The fixture runs
TideFS, OpenZFS, CephFS/FUSE, and kernel CephFS on the same guest:

```sh
validation/local-read-progress/fixed-ceph-reference.sh TIDEFSCTL SCRATCH 8 --mapped-cross-advice
```

Each carrier opens the same 16 read-only files of 128 KiB and reads them
once to warm available caches. Each arm advises Linux to discard clean
pages, then loads one matching interior 4 KiB page per file from a new
mapping. A second pass maps the same files without page-drop advice.
The timer covers mapped access and byte checks, not open, advice, mapping,
or close. The fixture alternates advice order per carrier and rotates and
reverses carrier order. A separate pair of passes traces the two FUSE
carriers, with one connection at a time.

Two runs checked 6,144 mapped pages and 128 full file contents after
fresh import or remount. The guest ran Linux `7.0.0-44-generic`, TideFS
with the runtime from `tidefs/tidefs@cfaf67d613`, OpenZFS module
`2.4.1-1ubuntu5.1` with tools `2.2.2-0ubuntu9.5`, and CephFS/FUSE
`19.2.3-0ubuntu0.24.04.3`. The table shows median untraced time in
milliseconds to check 16 pages. Each cell gives the first run / repeat.

| Carrier | After page advice, default | After page advice, `MADV_RANDOM` | Warm, default | Warm, `MADV_RANDOM` |
| --- | ---: | ---: | ---: | ---: |
| TideFS | 99.81 / 109.65 | 30.60 / 46.37 | 0.81 / 1.05 | 0.42 / 0.45 |
| OpenZFS | 0.57 / 0.51 | 0.52 / 1.78 | 0.16 / 0.18 | 0.24 / 0.24 |
| CephFS/FUSE | 76.63 / 75.50 | 15.34 / 56.33 | 0.91 / 0.82 | 0.64 / 0.89 |
| Kernel CephFS | 277.29 / 402.38 | 75.32 / 150.77 | 0.36 / 6.40 | 0.33 / 0.44 |

Both FUSE carriers returned the same 16 payload replies per pass. Default
advice returned 1,688–1,940 KiB per pass. With `MADV_RANDOM`, both returned
exactly the requested 64 KiB. Neither carrier sent payload on the warm
passes. TideFS accounted for the traced bytes as owner-cache hits and
recorded no fill or eviction. The CephFS/FUSE Objecter recorded zero read
operations and sends during the timed passes. OpenZFS recorded 64 demand
ARC hits per advice mode per run, with zero demand-data misses, across 128
page loads. The ARC counters do not prove that page-drop advice removed
every Linux page. This fixture has no comparable kernel CephFS counters.

This is a sparse, same-host test, not cold media. Cache budgets and durability
costs differ, and Ceph used one loopback OSD and one replica. Guest CPU steal
was 35.9% and 36.7% across measured arms. OpenZFS led the median in both advice
modes; TideFS and CephFS/FUSE traded the lead on the `MADV_RANDOM` first pass.
Use the byte counts to identify excess FUSE readahead in this workload, not
to infer storage traffic or select a mount-wide readahead policy.

### Test a smaller FUSE readahead window

Run this test as root in the [private mount namespace](#run-the-workload)
on a disposable Linux guest with tracefs and writable BDI sysfs. Start
without other FUSE mounts. The test changes `read_ahead_kb` for only the new
read-only FUSE mount. It identifies the backing device from the mount and
matches it to the sole active FUSE connection. It restores the value after
each trial, checks that the device disappears after export, and verifies the
128 KiB default on reimport. It does not change FUSE negotiation or product
configuration.

```sh
python3 -B validation/owner-cache-scan/mapped_readahead_cap.py TIDEFSCTL SCRATCH
```

Both arms use default mapping advice on the same 16 files of 128 KiB.
Each compares the first pass after dropping clean Linux pages with a warm
pass. The sparse pattern touches one matching interior 4 KiB page per file.
The sequential pattern touches every page. The fixture alternates pattern
order and window order, joins FUSE requests to replies, and checks that
owner-cache hits account for the reply payload without changing residency.

Two four-round runs on Linux `7.0.0-44-generic` used the release runtime
from `tidefs/tidefs@cfaf67d613`. They checked 16,896 mapped page reads
and 32 full files after reimport. First-pass timings cover traced mapped
access and byte checks, and give the median of four rounds in each run.

| Pattern | FUSE replies, 128 → 16 KiB | Payload, 128 → 16 KiB | First-pass median time, 128 → 16 KiB (ms) |
| --- | ---: | ---: | ---: |
| Sparse | 16 → 16 | 1,716–1,872 KiB → 256 KiB | 307.48 → 32.41 / 172.02 → 81.95 |
| Sequential | 16 → 128 | 2,048 KiB → 2,048 KiB | 150.90 → 1,060.10 / 304.59 → 523.46 |

The warm passes sent no FUSE payload at either setting. The smaller window
made the sparse first pass faster in six of eight paired rounds. It made
the sequential first pass slower in six of eight. Guest CPU steal was
37.7% and 37.8%, so the timings do not establish a portable speed ratio.
The smaller window reduced sparse reply bytes at the cost of eight times
as many sequential requests. Keep the existing default. Per-mapping advice
can target sparse readers without changing the window for every reader.

### Check fixed reopen authority

Run `python3 -B validation/owner-cache-scan/fixed_open_authority.py TIDEFSCTL SCRATCH`
as root in the [private mount namespace](#run-the-workload). The fixture
creates a 128 KiB regular file with a POSIX ACL, exports it, and imports
it read-only with `allow_other`. A named unprivileged user can reopen
and read the exact bytes and EOF. A different unprivileged user with no
supplementary groups gets `EACCES`. Once the file is warm, neither
check increments the payload counters. A write-only open gets `EROFS`.

The fixture checks the managed root replacement as root because that
mount uses its own options. The first read after replacement misses and
fills once. Four warm reopens then report no payload hits, misses, or
fills. A fresh read-only import returns the exact contents and ACL. This
is the FUSE correctness reference, not a native carrier or timing test.

### Compare decoded ACL projection on warm opens

On Linux `7.0.0-44-generic`, compare the normal engine projection with
one that hands the decoded ACL to the FUSE adapter. The candidate
removes an encode and a second decode from local `OPEN` permission
checks. It keeps the same caller credentials, inode metadata, permission
decision, handle lifetime, and syscall-facing xattr bytes.

Each build mounts a sealed read-only Pool with 32 plain files and 32
files with named-user ACLs. The same unprivileged user reopens both sets.
Each timed batch makes 768 exact 8 KiB reads through fresh opens. Warm
payload reads stay in Linux: the owner records no hit, miss, or fill.
Alternate the builds and file classes over six matched rounds, then
reverse their starting order for the repeat.

The table gives medians of batch percentiles and batch times. Batch time
includes open, read, close, and byte verification. The `open` columns
time only the caller's `open(2)`.

| Files | Build | `open` p50 (µs), first / repeat | `open` p95 (µs), first / repeat | Batch (ms), first / repeat |
| --- | --- | ---: | ---: | ---: |
| Plain | Reference | 214 / 210 | 255 / 267 | 183.4 / 183.1 |
| Plain | Decoded ACL | 206 / 210 | 273 / 243 | 181.8 / 180.1 |
| Named ACL | Reference | 207 / 208 | 241 / 242 | 177.7 / 177.6 |
| Named ACL | Decoded ACL | 205 / 209 | 240 / 246 | 174.4 / 180.5 |

For named ACLs, the candidate-to-reference paired median batch ratio
was 0.978 in the first run and 1.007 in the repeat. Guest CPU steal
was at most 0.21% aggregated within each build and file class. These
measurements do not show a repeatable gain. Keep the existing engine
interface. The OpenZFS and CephFS comparisons above use other builds;
this trial does not measure a change in that gap.

All 36,864 timed reads matched. Fresh imports verified 256 files and
preserved the ACL xattrs and exported image digests. Both builds also
passed the [fixed reopen authority check](#check-fixed-reopen-authority):
the named user could reopen, an unrelated user was denied, and the
managed remount still refilled on the first cold read. The checked
`OpenAccessAcl` model preserves the permission decision given an ACL
codec round trip. It does not substitute for the mounted checks.

| Evidence | SHA-256 |
| --- | --- |
| Reference CLI | `d17294178c1eeae86dddf2cbe7ef23bd6f68ffbd8d8d3489fa5bd6cdc68c603d` |
| Candidate CLI | `d7485aaf321e4d43c0652c1740a820aace14f0c99fab0da1cb5197c772b15e1e` |
| First run | `d2072c3f25447a179b57b88e18b2eded6820c9bcd812cffe85b5454f4a6185bb` |
| Repeat run | `e202ca3f1267ffa5e0d386c7e893f1e9d543c3a9c489c50444807ce232faa563` |

### Omit stat accounting from the open permission check

The trial projected mode, UID, GID, and the same ACL from the selected
inode for FUSE open and recursive defrag permission checks. It skipped
visible-size and allocated-block accounting on those checks. It kept the
same permission evaluation, credential lookup, handle registration, and
stat path. `MountedOpenInode.same_open_permission_step` checks the
permission gate given the same fields or metadata error.

Compare isolated release builds from the same base on Linux
`6.8.0-147-generic`. Warm 32 plain files and 32 named-user ACL files
of 8 KiB per build, then time fresh opens, exact reads, and closes as the
same unprivileged user. Alternate build and file-class order across six
pairs, and reverse the starting order in a repeat. These are median
paired trial/control ratios; lower is faster.

| File class | Batch time, first / repeat | Open p95, first / repeat |
| --- | ---: | ---: |
| Plain | 1.096 / 0.976 | 1.071 / 0.955 |
| Named ACL | 0.968 / 0.970 | 1.003 / 0.850 |

Both builds returned exact bytes in all 36,864 timed reads and reported
no owner payload activity during timing. Each verified its files again
after reimport with the exported image unchanged. Mounted checks covered
ACL grant and refusal, read-only writer refusal, first refill after
remount, open handles across unlink and name reuse, and sparse size and
allocated blocks through a hard link. Aggregate guest CPU steal stayed
below 0.6% by build and file class in both runs.

Plain-file timings changed direction, and the ACL result did not carry
over to plain files. The trial does not qualify as a general reopen
improvement. Keep the current runtime path.

| Evidence | SHA-256 |
| --- | --- |
| First run | `0004f3576f01736439e13eb5c74695971d1ebddfc26126d8a04bbcfad60fd58f` |
| Repeat run | `bc60d2ef285d7e3ca92f0ecdee4eefc5f732225a330688fdb10c6104bf547f37` |

### Check fixed reopens after clean Linux page discard

Run `python3 -B validation/owner-cache-scan/fixed_page_drop.py TIDEFSCTL SCRATCH`
in the [private mount namespace](#run-the-workload) with tracefs available.
The check starts with a cold managed root on a read-only import. Its
first pass reads 16 files of 128 KiB and fills the owner cache. A warm
pass reads the same bytes without sending a FUSE `READ`.

Use `POSIX_FADV_DONTNEED` on the even files, then reopen all 16. Repeat
with the odd files after the first group warms again. Match the trace
requests and successful replies to the exact reads, so a no-op hint
cannot pass. Do not clear the host page cache or remount between groups.
The untouched files and the next warm pass send no FUSE `READ`.

In two runs on Linux `7.0.0-44-generic` using the release runtime from
`tidefs/tidefs@29868f8430`, each cold pass missed and filled 16 times.
Each discard group caused eight owner hits, with no miss, fill, eviction,
or invalidation. The owner retained 2,098,608 bytes throughout both
warm and discard passes. The runs checked 192 exact reopens and 32
files after fresh read-only import. This checks targeted clean-page
loss, not memory-pressure policy or latency.

### Check open references across unlink and name reuse

Run `python3 -B validation/owner-cache-scan/open_ref_unlink.py TIDEFSCTL SCRATCH`
in the [private mount namespace](#run-the-workload). The check opens a
file twice, unlinks it, and creates a different inode at the same name.
After closing the first handle, the second must still read the old bytes
and report zero links. The new name must return the replacement bytes
before and after the last close, and after read-only reimport.

Both builds passed the mounted check. An adapter regression observed a
published handle with no inode reference on the control build. The fixed
adapter has one reference when it emits the open event, without holding
the table lock during that event. Separate tests check unnamed-file
cleanup and unchanged cache flags. This does not measure open latency.

Repeat the unlink check after combining the release-side table updates.
The last old reader still returns the unlinked inode's bytes. The reused
name and its bytes survive reimport. The writable close fixture also
preserves retention for clean and synced overwrite closes, and forces a
refill after resize or uncertain dirty close. Adapter tests check that an
unknown writeback handle cannot consume a live inode reference. These
checks do not time the release path.

### Retire mmap invalidation rows at last close

The adapter regression opens the same inode twice, closes one handle,
and opens and closes 128 other inodes. The old registry held 129 rows,
although only one inode still had an open handle. The fix keeps one row
until the final handle closes, then drops it. Separate tests check that
an absent inode does not trigger invalidation and that reopening an
inode sets the generation used by later invalidations.

Run `python3 -B validation/owner-cache-scan/mmap_registry_retirement.py TIDEFSCTL SCRATCH`
in the [private mount namespace](#run-the-workload). The mounted check
closes a descriptor while its read-only mapping remains live, then
reads and closes 128 other files. The old and fixed builds both return
exact bytes through the mapping and from all 129 files after fresh
read-only import. The mounted check tests reader behavior, while the
adapter regression verifies the row count. Neither measures throughput.

### Retire a buffered manifest when the root carrier joins

Run `python3 -B validation/owner-cache-scan/manifest_detach.py TIDEFSCTL SCRATCH`
in the [private mount namespace](#run-the-workload). The fixture reads a
slice of a chunked file on a read-only import, then checks the manifest
charge in both full and cache-only status. Closing a child carrier does
not release the root's charge. A lazy root unmount with an open handle
keeps the charge and still serves exact bytes through that handle. The
charge must clear after the root joins while the Pool remains imported.
The fixture then exports and checks both files on read-only reimport.

On Linux `7.0.0-44-generic`, the build tested for `tidefs/tidefs@d55eb404df`
reported 624 bytes even after root join. With the fix, the charge stayed
at 624 bytes until join and fell to zero after it. Both files matched
after reimport. This is a cache-lifecycle check, not a read benchmark.

### Check a detached cache with an open reader

Add `--detached-drain` to the lifecycle check on a disposable Pool.
The fixture detaches the child path from its private mount namespace
while keeping a reader open. It reads through that descriptor before
and after TideFS refuses to close a carrier that is still draining.

In three runs on the same TideFS build and kernel, both status views
kept the child charged until the reader closed and TideFS retired the
carrier. The two descriptor reads after detach counted as cache hits.
The table shows the first Pool. Retained bytes include tables.

| State | Sampled mounts | Hits since import | Retained bytes |
| --- | ---: | ---: | ---: |
| Child path gone, reader still open | 2 | 3 | 131,448 |
| First descriptor read, then refused close | 2 | 4 | 131,448 |
| Second descriptor read | 2 | 5 | 131,448 |
| Reader closed and child retired | 1 | 5 | 65,724 |

The child row disappeared after retirement, and the lifetime hit count
stayed at five until the next read. Each run also checked a separate
Pool and verified all three files after read-only reimport.


### Measure cache charge snapshot lock time

Pool status needs the dataset key and retained bytes. The governor now
copies those fields and sorts them after releasing the ledger lock. It
no longer computes per-dataset pressure to render charges. Cache-only
status still captures its limits and host admission in the same lock
acquisition as its charges.

An optimized governor test on Linux `7.0.0-44-generic` compared the old
pressure projection with the new charge projection. It allocated 64 KiB
per partition in each group and alternated which path ran first in eight
rounds of 4,096 snapshots per path. Timing starts after lock acquisition
and ends before guard release. Both paths use the same ledger. Values
are medians of the eight per-round percentiles, in microseconds.

| Charged partitions | Previous p50 / p95 | Charge-only p50 / p95 |
| --- | ---: | ---: |
| 1 | 0.90 / 2.66 | 0.77 / 2.27 |
| 16 | 3.47 / 7.15 | 1.22 / 2.27 |
| 128 | 25.02 / 37.78 | 2.30 / 3.24 |

Three paired runs of `cache_lifecycle.py --detached-drain` used
`tidefs/tidefs@0c4f748185` as the control. Both builds agreed on
activity, coverage, residency, and charge in 90 quiescent full and
cache-only comparisons. Each run checked the drain refusal and verified
three files after read-only reimport. The 128-partition result is from
the governor test, not a 128-mount run. It does not measure CLI latency
or foreground read throughput.


### Measure the mirror walk after a large hole punch

Use the historical control and candidate described below. This fixture
expects eviction for the small-punch arm as well as the large ones.
Run `python3 -B validation/owner-cache-scan/sparse_punch_walk.py CONTROL CANDIDATE SCRATCH`
in the [private mount namespace](#run-the-workload). Each arm opens an
8 KiB file on an ordinary writable local FUSE mount with `noatime`. It
warms and hits the owner cache, then punches a range starting at byte
4,096 without changing the file size. The first read after the punch
must miss and refill with the exact bytes; the next read must hit. The
fixture checks the owner counters and byte charge at each step. After
export and read-only reimport, it verifies the complete files again.

Two four-round runs on Linux `7.0.0-44-generic` alternated which build ran
first, rotated the range order, and verified 48 files after reimport.
The control was `tidefs/tidefs@3c11b1c33b`; the candidate changed only the
adapter's mirror walk. The table shows medians per run. `Clear` is the
existing daemon diagnostic for dirty-mirror reconciliation, rounded down
to whole milliseconds. Wall time covers the mounted `fallocate` call.

| Punch range | Control clear (ms) | Candidate clear (ms) | Control wall (ms) | Candidate wall (ms) |
| --- | ---: | ---: | ---: | ---: |
| 4 KiB | 0 / 0 | <1 / <1 | 149 / 94 | 97 / 140 |
| 1 GiB | 106 / 159 | <1 / <1 | 310 / 406 | 333 / 144 |
| 32 GiB | 1,688 / 1,221 | <1 / <1 | 1,883 / 1,272 | 158 / 112 |

The 32 GiB range covered 8,388,608 logical page positions but did not
allocate a 32 GiB file. The drop in reconciliation time repeated; only
the 32 GiB range showed a clear drop in wall time in both runs. Guest
CPU steal was 36.8% and 37.1%. These results do not measure throughput
or compare against OpenZFS or CephFS.

### Check complete read-copy retention after a bounded hole punch

Run this paired check in the [private mount namespace](#run-the-workload)
with tracefs. Use an eviction build for `CONTROL` and a build with bounded
punch retention for `CANDIDATE`:

```sh
python3 -B validation/owner-cache-scan/complete_cache_punch.py CONTROL CANDIDATE SCRATCH
```

Two four-round runs on Linux `7.0.0-44-generic` used matching release
builds from `tidefs/tidefs@a9e641c150`. Only the adapter's complete-copy
publication differed. Each build punched through a hard link to a warm
128 KiB file on the ordinary writable local FUSE root. The fixture
verified 144 paths after reimport across the two runs.

For both bounded cases (an aligned 4 KiB punch and an unaligned 17-byte
punch), each first buffered reread changed from a miss and 128 KiB refill
to an owner hit. Cache charge stayed unchanged, and the refresh counters
recorded the exact zeroed byte count. Oversized and beyond-EOF punches
still evicted and refilled. An unrelated inode still hit. A read-only
handle could not punch. The held shared mapping read the new zeroes after
a FUSE refill without page-drop advice. Before measuring the buffered
reread, the fixture closed the mapping so clean-page advice could expose
the owner path.

First buffered reread medians for the 4 KiB punch were 23.64 → 33.16 ms
and 17.87 → 10.98 ms. For the 17-byte punch they were 9.00 → 5.52 ms and
45.65 → 15.44 ms. These timings include page-drop advice and byte checks.
Punch timings varied, and guest CPU steal was about 38% in both runs.
These results establish avoided refills, not a repeatable overall speedup.

### Check owner cache invalidation through a hard link

This fixture expects the earlier eviction behavior. For current builds,
use the [bounded-punch comparison](#check-complete-read-copy-retention-after-a-bounded-hole-punch).
Run `python3 -B validation/owner-cache-scan/alias_punch.py TIDEFSCTL SCRATCH`
in the [private mount namespace](#run-the-workload). The fixture uses an
ordinary writable local FUSE mount with `noatime`. It warms two 128 KiB
files in the owner cache, hard-links one, and reads it through the alias.
It then punches a 4 KiB hole starting at 20 KiB through the alias while
keeping the original read descriptor open. It drops Linux pages before
each measured read and checks exact bytes and EOF through both names.

Two runs on Linux `7.0.0-44-generic` used the release runtime from
`tidefs/tidefs@29868f8430`. In both runs the alias hit the original copy
without adding a second charge. The hole punch invalidated one copy and
released 128 KiB of owner charge. The unrelated file still hit. The
original descriptor got the zeroed range and the unchanged surrounding
bytes on one miss and refill. The alias then hit the updated copy.
The cache recorded no capacity evictions. Both names still had the same
inode and link count of two. After read-only reimport, all six path
checks across the two runs matched their expected bytes.

This checks reads after a successful punch returns. It does not cover
reads racing a punch, failed punches, or writeback-cache mounts.

### Check a live mapping after an alias hole punch

This fixture expects a build that evicts its owner copy. For current builds,
use the [bounded-punch comparison](#check-complete-read-copy-retention-after-a-bounded-hole-punch).
Run `python3 -B validation/owner-cache-scan/mapped_alias_punch.py TIDEFSCTL SCRATCH`
in the [private mount namespace](#run-the-workload) with tracefs available.
The fixture keeps a read-only `MAP_SHARED` mapping and both hard-link
file descriptors open on an ordinary writable local FUSE mount. It warms
both Linux pages and the owner cache, then punches a 4 KiB hole through the
alias at byte 20,480. The first mapped access after the punch checks zeros
without advising page discard, remapping, or syncing the file.

Two runs on Linux `7.0.0-44-generic` used the release build from the
activity-only status change at `tidefs/tidefs@cfaf67d613`. Before the punch,
the mapped page load sent no FUSE `READ`. After the punch, the same
mapping received one 4 KiB FUSE reply and read exact zeros. The next read
of that page sent no request. The rest of the mapping matched the original
bytes. The punch invalidated one owner copy and dropped 128 KiB of charge.
The unrelated inode still hit its owner cache, with no capacity eviction.
Both original names and the unrelated file matched after reimport, for
six exact path checks across the runs.

This checks coherence after the punch returns, not concurrent mapped
writes, reads racing the punch, or writeback-cache mounts. The FUSE trace
shows the page refill but does not attribute the invalidation to the
kernel's fallocate path or the daemon's notification.

### Check owner cache retention after a writable close

Use `writer_close.py` in the [private mount namespace](#run-the-workload)
to compare the previous policy with retention on the local Linux
`noatime` FUSE path. The fixture warms one 128 KiB file. It waits for the
kernel trace to confirm a successful FUSE `RELEASE`, checks the charge,
then reopens and reads through EOF with page-drop advice. It checks the
file again after read-only reimport.

```sh
python3 -B validation/owner-cache-scan/writer_close.py CONTROL SCRATCH --candidate TIDEFSCTL
```

Four paired rounds on Linux `7.0.0-44-generic` used the build from the
`tidefs/tidefs@7976d377e8` cache charge comparison as the control. Every
reopen read matched the expected bytes and EOF. All 40 files
matched on reimport. A retained 128 KiB copy charged 131,260 bytes
including tables. The dirty copy could disappear before release when
a flush changed the engine view or could not confirm it was unchanged.

The table gives hits out of four reopens and the median `pread` time.
Each cell shows control → candidate. These short trials do not measure
an application latency bound or match OpenZFS.

| Close case | Reopen hits | Median `pread` |
| --- | ---: | ---: |
| Reader | 4 → 4 | 1.39 ms → 6.94 ms |
| Clean writer | 0 → 4 | 6.22 ms → 4.36 ms |
| Synced overwrite | 0 → 4 | 17.27 ms → 3.60 ms |
| Synced resize | 0 → 0 | 22.96 ms → 15.46 ms |
| Unsynced overwrite | 0 → 0 | 35.16 ms → 4.71 ms |

The unchanged reader control varied, so use the hit and charge changes
as the result. The broad adapter test run passed 955 tests, ignored
8, and failed 21. All 21 failures reproduced when rerun with the
previous adapter source in the same build tree.


### Check writable close at the owner cache limit

To compare two TideFS close policies on a full cache, run this workload
in the [private mount namespace](#run-the-workload). Each mount starts
from a copy of the same exported member. The script warms 127 files
of 128 KiB each, then runs one of two cases:

- **Revisit:** Write eight bytes into each warm file, sync each file,
  close the writers, and reopen the same files for reading.
- **One pass:** Open 254 unrelated files for writing without changing
  their contents, read each once through a separate reader, then close
  the writers and reopen the original warm set.

```sh
python3 -B validation/owner-cache-scan/writer_churn.py CONTROL CANDIDATE SCRATCH --rounds 1
```

The fixture checks the owner charge and counters after the kernel
reports every writer release. It compares all 381 files on each
read-only reimport. To reverse binary order as well, use `--rounds 2`.

One paired round on Linux `7.0.0-44-generic` compared
`tidefs/tidefs@7976d377e8` with `tidefs/tidefs@4d045adb6f`.
All 1,524 post-import comparisons passed.

| Workload | Control: bytes after close / hits on return | Candidate: bytes after close / hits on return |
| --- | ---: | ---: |
| Synced overwrites | 0 / 0 of 127 | 16,657,680 / 127 of 127 |
| One-pass scan | 16,657,680 / 127 of 127 | 16,657,680 / 127 of 127 |

Both builds refreshed the 127 overwritten copies before close. On
reopen, the control filled all 127 again; the candidate filled none.
In the scan case, both builds bypassed all 254 cold files without an
eviction. This checks a hot, full cache where the scan cannot admit
new files. It does not answer whether keeping a cold copy costs a
useful fill when the cache starts below its limit.

The guest reported 37.7–38.8% CPU steal across these runs. Use the
cache counts and byte checks, not the timings, as the result. This
workload has no OpenZFS or Ceph comparison.

## Scan a partially warm cache at the byte limit

Run `python3 -B validation/owner-cache-scan/mixed-byte.py TIDEFSCTL SCRATCH`
in the [same private mount namespace](#run-the-workload). Each case
fills 127 complete 128 KiB copies. The control rereads all 127 files
before the scan. The mixed case rereads the first 112 twice and leaves
the last 15 at zero chances. Both cases then read 127 new files once,
revisit the same 112 original files, and return to the scan set. The
fixture checks Pool and dataset activity and verifies every reply.

Four rotated rounds at `tidefs/tidefs@6b0ee7b8c3` on Linux
`7.0.0-44-generic` checked 7,888 reads and all 254 files after read-only
reimport. Both cases retained 16,657,680 charged bytes at each phase.
That is close enough to the 16 MiB dataset limit to require a victim
for the next complete copy, even with entry slots still free.

| Initial residency | Scan fills / evictions per trial | Original hits across four trials | Return `pread` p50 / p95 |
| --- | ---: | ---: | ---: |
| All 127 warm | 0 / 0 | 448 of 448 | 0.61 / 1.71 ms |
| 112 warm, 15 untouched | 127 / 127 | 1 of 448 | 1.50 / 1.80 ms |

Latency values are medians of the four trial percentiles and exclude
kernel page-drop advice. The fully warm control bypassed all 127 scan
fills, then admitted all 127 files when the scan set returned. Both
cases hit all 127 files on each of the next two passes. This baseline
build's mixed-state bypass required reaching the entry limit.

### Check sibling write isolation at the cache limit

Synced overwrites on one mount left the sibling's warm files resident.
The writer's own cache behaved differently on root and child: root
updated its cached copies in place; child dropped its copies and
refilled them on the next read. Cache-only status kept reporting child
activity under `uncharged_activity` while its resident charge was zero.

Run as root on a disposable Linux guest with room for a 256 MiB
file-backed member. Use an existing absolute scratch path:

```sh
unshare --mount --propagation private --net bash -ec '
    mount -t tmpfs -o mode=0755,size=16m tmpfs /run
    mkdir /run/tidefs
    exec python3 -B validation/owner-cache-scan/sibling_write_cache.py "$@"
' sh TIDEFSCTL SCRATCH --rounds 4
```

Repeat with `--reverse`. Each round freshly imports the Pool and
warms 127 files of 128 KiB per mount, with a 32 MiB pool limit and
16 MiB per-dataset limit. One mount overwrites eight bytes in each
warm file and calls `fsync` after each overwrite. The sibling checks
six passes of its warm files, dropping kernel pages before each read.
Before closing the writer descriptors, reread the updated files and
require the expected owner hits or fills. Use `--expect-child-refresh`
only when testing a build that is meant to refresh child copies too.

Two four-round runs used Linux `7.0.0-44-generic` and the stock
release build from `tidefs/tidefs@8abdd2bfcf`. Across the eight rounds,
the sibling served all 6,096 foreground reads from its owner cache,
with unchanged charge and no sibling grants or evictions. At least
761 foreground reads overlapped writes in each round. The root writer
refreshed 127 entries per round, and all 127 rereads hit. The child
writer invalidated 127 entries per round; pool charge went from
33,315,360 to 16,657,680 bytes until the 127 rereads refilled the
child cache. The test verified all 254 files after each read-only
reimport. This is a correctness test, not a latency comparison.

| JSONL run | SHA-256 |
| --- | --- |
| Root writes first | `3d49e0b39434e57d4100684947bd9dad1f82d32397dcf3b9f52a69ce765824d6` |
| Child writes first | `e8ed760dc200a8b6001db37502c1b540f872542a2349ca692bacb1686d1181c7` |

#### Compare child overwrite refresh with invalidation

Keep invalidation on mounted children. In-place refresh sped up the
writer's rereads but raised the concurrent sibling reader's p95 in
all four batch comparisons. The increase was 0.005 ms in the last
batch. The comparison does not isolate a cause for the extra latency.

The trial enabled the root's bounded overwrite refresh rule only for
writable children attached by the live Linux FUSE owner. It left the
extent recheck, write guards, and rollback fence in place. Compare
matched release builds on Linux `7.0.0-44-generic`. At each base,
run stock, trial, trial in reverse mount order, then stock in reverse
mount order. Each batch contains four rounds. The table shows the
median of two child-writer rounds per batch in ms. Sibling p95 measures
`pread` on the root while the child writes; child reread p95 measures
`pread` on the overwritten files after the writes finish.

| Base | Mount order | Sibling p95, stock → trial | Child reread p95, stock → trial |
| --- | --- | ---: | ---: |
| `tidefs/tidefs@b2f2159d3d` | Root writes first | 0.562 → 0.667 | 1.265 → 0.548 |
| `tidefs/tidefs@b2f2159d3d` | Child writes first | 0.715 → 0.773 | 1.326 → 0.606 |
| `tidefs/tidefs@25b3c62dfd` | Root writes first | 0.518 → 0.562 | 2.081 → 0.552 |
| `tidefs/tidefs@25b3c62dfd` | Child writes first | 0.661 → 0.666 | 1.315 → 0.546 |

The sibling hit on all 24,384 reads across both builds and bases, with
no change to its charge. In each child-writer round, the trial turned
127 refills into 127 hits. Both builds verified all 254 files after
each read-only reimport. Guest steal peaked at 0.33% during the timed
rounds. Synced-write p95 varied across rounds, including on the root
where the trial changed no behavior.

Use the same private mount namespace as above to run
`child_overwrite_guards.py TIDEFSCTL SCRATCH`. It checks duplicate
mount refusal, read-only reimport, and invalidation on growth, append,
shrink, and oversized writes. Add `--expect-child-refresh` on a
trial build to require 32 packed-window hits after a disjoint and an
overlapping overwrite. On both tested bases,
`mapped_rollback.py TIDEFSCTL SCRATCH child --refresh-before-rollback`
verified that the existing mapping refaulted to the snapshot bytes
after a refresh, while the sibling kept its warm copy.

| Base | Build | Root-first JSONL SHA-256 | Child-first JSONL SHA-256 |
| --- | --- | --- | --- |
| `tidefs/tidefs@b2f2159d3d` | Stock | `2507ccd0dd50e103a9738358eaf10f97ff7adf6fd8253d5ec1af9ef2d1fbc328` | `28655665cbcfe68f96fc8a626950b774ea2100f7eb64887a1561aed2a4642e88` |
| `tidefs/tidefs@b2f2159d3d` | Trial | `17a4dde2352a986330b90e9e50773054fb79a20558f7914ffae86bf3b02af571` | `b5fe346691df35d4bc9c31d951d5cad3cf1f168966117233f3194b5964d049f9` |
| `tidefs/tidefs@25b3c62dfd` | Stock | `6db9498b024151cbbfa7872663b5171937a7cfc5dc17aac0435b0f89ad4d6dbb` | `d044430a15ced145139f8484dcf84164f5b4f2d85bdacdbcf091ce77c75cca7e` |
| `tidefs/tidefs@25b3c62dfd` | Trial | `f3518dc2aa45097a903edd911f8254ebb6d88bab0dd5833eca49e4a4da0a7f39` | `d6432363d909b6d881624975acc595f82694d387e7273614375c6df7a90948e0` |

### Check protection for equal-sized files

Add `--candidate CANDIDATE --rounds 2` to compare a build with mixed
byte-limit protection against the baseline. The fixture rotates the
build and case order on one Pool, checks the same payload and cache
charge, and verifies both builds after read-only reimport.

Two matched runs on Linux `7.0.0-44-generic` used baseline
`tidefs/tidefs@6b0ee7b8c3`. They checked 15,776 reads and 1,016 file
comparisons after reimport. In each mixed trial, the candidate bypassed
97 of 127 cold fills and made 30 replacements, down from 127. All 448
warm return reads hit on the candidate; none hit on the baseline. On
both builds the scan set took over on return, and all 127 reads hit on
each of its next two passes. Both builds kept the same 16,657,680-byte
charge.

The mixed-case median return `pread` p50 was 1.51 / 1.49 ms on the
baseline and 3.02 / 0.60 ms on the candidate. The p95 was 2.70 / 1.70
ms and 23.77 / 0.67 ms respectively. These are medians of the two trial
percentiles in each run, not a repeatable wall-clock gain. The
repeatable result is fewer replacements and owner misses under the
same byte budget. The comparison does not rank other filesystems.


### Scan a cold tail of smaller files

Run `python3 -B validation/owner-cache-scan/mixed-byte.py TIDEFSCTL SCRATCH --unequal-tail`
in the [same private mount namespace](#run-the-workload). Use a build with
mixed byte-limit protection. Each case warms the same 112 complete
128 KiB copies and reads the same 127 new 128 KiB files once. The control
starts with 15 untouched 128 KiB files after the warm set. The other
case starts with 30 untouched 64 KiB files. Both hold the same payload
bytes; the extra entries in the smaller-file case add 1,024 bytes of
table charge. Both need victims for the next 128 KiB copy.

Four rotated rounds at `tidefs/tidefs@559bd609ed` on Linux
`7.0.0-44-generic` checked 7,828 reads and all 284 files after read-only
reimport. The counters below cover the first scan and the subsequent
return to the original warm files.

| Untouched tail | Scan fills / evictions per trial | Original hits across four trials | Return `pread` p50 / p95 |
| --- | ---: | ---: | ---: |
| 15 × 128 KiB | 30 / 30 | 448 of 448 | 0.69 / 6.96 ms |
| 30 × 64 KiB | 127 / 142 | 1 of 448 | 1.78 / 14.30 ms |

Latency values are medians of the four trial percentiles and exclude
kernel page-drop advice. The smaller-file case took the ordinary clock
path because its residents had unequal sizes. After the hot return, both
cases admitted the scan set on its return and hit all 127 files on each
of the next two passes. This comparison maps the limit of the shipped
policy. It does not change it or rank other filesystems.


### Check the byte-based bypass allowance

Add `--candidate CANDIDATE --rounds 2` to the `--unequal-tail` command
above. The fixture rotates the two builds and two tail layouts. It
requires the candidate to keep the warmed files while still admitting
the returning scan set.

Two matched runs on Linux `7.0.0-44-generic` used baseline
`tidefs/tidefs@559bd609ed`. They checked 15,656 reads and 1,136 file
comparisons after read-only reimport. With the smaller tail, the
candidate skipped all 127 first-pass fills and kept all 448 warm
return reads as owner hits. The baseline evicted 142 entries per scan
and missed all 448 returns in these runs. Both builds kept the same
16,658,704-byte charge in this case. The equal-size control kept its
97 bypasses and 30 replacements per trial on both builds.

The candidate admitted all 127 scan files when they returned. On the
next pass it refilled 15 of them because the clock had evicted earlier
new fills while aging the old warm head. The following pass hit all
127. The baseline hit all 127 on both of those passes. The candidate
saved the warm refills at the cost of those additional scan refills;
it did not change victim selection.

Median warm return `pread` p50 values were 1.48 / 1.64 ms for the
baseline and 0.62 / 0.61 ms for the candidate, in run order.
The corresponding p95 values were 1.67 / 2.15 and 3.52 / 0.88 ms.
These are medians of the two trial percentiles per run. They show lower
median return latency in both runs, but the measured tail did not
improve in both runs. The comparison does not rank other filesystems.


### Check the returning scan handoff

Add `--handoff` to the matched `--unequal-tail` command. Use
`tidefs/tidefs@3155546906` as the baseline. This mode requires both
builds to keep the warmed files through the first scan, then checks
for 15 refills on the baseline and none on the candidate during the
first reuse pass after the scan set returns.

Two matched runs on Linux `7.0.0-44-generic` checked 15,656 reads and
1,136 file comparisons after read-only reimport. In each smaller-tail
trial, both builds bypassed all 127 first-pass fills, hit all 112 warm
return reads, and admitted all 127 scan files when they returned.
The baseline had to refill 15 scan files on the next pass. The
candidate hit all 127 on that pass. Both builds maintained the
16,658,704-byte charge and left the uniform-tail results unchanged.

For the first reuse pass, median trial `pread` p50 values were
0.99 / 0.66 ms for the baseline and 0.78 / 0.66 ms for the
candidate, in run order. The corresponding p95 values were
20.15 / 21.74 and 7.38 / 18.34 ms. Two runs do not establish
a general latency advantage. The repeatable result is 15 fewer refills
at the same charge.

### Scan alternating file sizes at the byte limit

Run this comparison in the [private mount namespace](#run-the-workload).
Use a control with the same-width allowance and a candidate with the
shared byte allowance:

```sh
python3 -B validation/owner-cache-scan/variable_width_scan.py CONTROL SCRATCH --candidate CANDIDATE
```

Each trial warms 112 complete 128 KiB copies and leaves 30 complete
64 KiB copies at zero chances. That holds 16,658,704 charged bytes
under a 16 MiB per-dataset limit. The uniform scan reads 124 files
of 128 KiB. Each alternating scan reads 64 files of each width,
120 and 128 KiB, starting with either width. All three scans read
15.5 MiB. The fixture drops clean Linux pages to reach the owner,
checks each reply, and verifies the files after read-only reimport.

The candidate lets both widths spend the same finite byte allowance.
The existing sizing, table-charge, and cache funding limits still
apply. Each exact remembered file can attempt admission when the scan
set returns. This fixture uses complete files and does not establish a
win for arbitrary size distributions or incomplete copies.

Two matched three-round runs on Linux `7.0.0-44-generic` used builds
from `tidefs/tidefs@f37ea9bf78` that differed only in the read-cache
policy. They checked 35,448 reads and 1,576 files after reimport.
The candidate bypassed all 128 alternating scan fills and evicted
nothing on the first pass, regardless of starting width. It hit all
1,344 warm return reads. The control bypassed one fill when starting
wide and none when starting narrow. It hit six of 1,344 warm returns.
The uniform scan's counters did not change.

The candidate admitted all 128 alternating scan files on their return,
then refilled 16 on the next pass. Both builds hit all 128 on the final
pass. Counting from the first scan through the final pass, the candidate
made 864 fills per run across the two alternating layouts, down from
2,188 on the control. This counts owner fills, not physical I/O.

The median trial p95 for the warm return was 36.40 → 18.62 ms and
111.06 → 31.65 ms when starting wide, and 51.07 → 24.75 ms and
120.87 → 24.02 ms when starting narrow. These timings exclude page-drop
advice. Guest CPU steal was about 38%, and the uniform control also
varied. This comparison does not establish a portable latency gain or
rank TideFS against other filesystems.


### Check sibling donor width

Run the comparison in the [private mount namespace](#run-the-workload):

```sh
python3 -B validation/owner-cache-scan/sibling_donor_width.py TIDEFSCTL SCRATCH
```

Use the same Pool image and 32 MiB payload-cache budget across four
fresh imports, in wide, narrow, narrow, wide order. Each of two sibling
datasets holds 16,752,640 bytes of cold payload in whole-file entries
up to 96 KiB or 64 KiB. Read the same 92 KiB root file 17 times with
clean Linux pages discarded before each read. The smaller entries need
more table bytes, but neither layout has enough uncharged space for a
local fill. After the 17 reads, detach one sibling and read twice more.

On Linux `7.0.0-44-generic` at `tidefs/tidefs@768fa7c883`, both trials
for each layout reported the following deltas:

| Sibling entry width | Free charged capacity before reads | Hits / reads | Refused fills | Sibling grants / evictions | Hits / reads after detach |
| --- | ---: | ---: | ---: | ---: | ---: |
| 96 KiB | 24,032 B | 15 / 17 | 1 | 1 / 1 | 2 / 2 |
| 64 KiB | 3,040 B | 0 / 17 | 17 | 0 / 0 | 1 / 2 |

The wide layout transferred 94,396 bytes of credit including tables.
The narrow layout kept both donors' charge unchanged before detach;
its first read after detach filled without a grant. All 76 requester
reads matched, all 855 files matched after read-only reimport, and the
member digest stayed unchanged through that last import. This measures
admission and displacement at the configured budget, not physical I/O
or throughput. It does not evaluate a multi-entry policy or rank other
filesystems.

#### Delay sibling refill reservation until donor selection

Run the sibling donor-width fixture with `--retry-samples 512` to
capture `pread` p95, owner CPU time, and guest CPU steal. The fixture
primes two donor mounts and measures 512 reads after the first refusal
in each arm. The requester asks for a complete 92 KiB file. A 64 KiB
donor cannot fund it; a 96 KiB donor can.

On Linux `7.0.0-44-generic`, the trial used the shipped policy at
`tidefs/tidefs@a3507f9e2a` and a prototype built from that revision
with the same release settings. The prototype reserved the buffer
only after finding a fundable donor, before transferring credit. It
copied the payload after unlocking the donor, budget, and mount
registry. This avoided a reservation and a 92 KiB copy on each narrow
retry, but added allocation under the budget lock on a successful grant.

Both builds matched all 8,192 timed reads and 3,420 read-only reimport
file checks across two runs per build. Charges and admission counters
matched across builds. In each narrow arm, all 512 retries refused
funding and neither donor lost a copy. In each wide arm, the first
retry received a 94,396-byte grant and the next 511 reads hit the owner
cache. Guest CPU steal ranged from 0% to 1.30% across timed arms.

| Narrow layout | Owner µs/read, baseline → prototype | `pread` p95 (µs), baseline → prototype |
| --- | ---: | ---: |
| Baseline first, pair 1 | 500 → 413 | 789 → 566 |
| Baseline first, pair 2 | 471 → 425 | 666 → 609 |
| Prototype first, pair 1 | 419 → 482 | 586 → 823 |
| Prototype first, pair 2 | 413 → 436 | 577 → 591 |

The wide control also gave mixed results: `pread` p95 ranged from 145
to 202 µs on the baseline and 149 to 209 µs on the prototype. The trial
does not establish a repeatable saving or isolate the cost of the new
lock scope. Keep the reservation outside the budget lock.

| Evidence | SHA-256 |
| --- | --- |
| Baseline, first order | `9eb6d37b12ca4d0d2bd974928430bb127b6e0da46a158b5a27e87fe3752abf4c` |
| Prototype, first order | `8b50737170c49afd4d3ea33228bfb2724e5ec9e3b2c84573bb15fbf9d3054f67` |
| Prototype, reverse order | `f09870d4939839e359262c3a920caf662e3f5567fbcc177ffc78bbd579d4b1b6` |
| Baseline, reverse order | `c84cc1769a84733513b5de11c243e9db73f0f96728a71732a1df8d6c3550a937` |

#### Two-entry donation trial

The December 18, 2026 trial compared the shipped single-entry policy at
`tidefs/tidefs@768fa7c883` with a prototype that could also take two cold
whole-file entries from the same donor. Both builds used the same Pool image
and cache limits. Each build ran twice per layout, with the build order
reversed on the repeat. After detaching the other sibling, the test reread
every seeded file once on the surviving donor.

| Layout | Build | Requester misses / 17 reads | Donor misses on reread | Sibling grants / evictions |
| --- | --- | ---: | ---: | ---: |
| 96 KiB | Shipped or prototype | 2 | 1 | 1 / 1 |
| 64 KiB | Shipped | 17 | 0 | 0 / 0 |
| 64 KiB | Prototype | 2 | 2 | 1 / 2 |

Each row held in both trials. The 64 KiB prototype grant transferred
94,396 bytes and evicted 131,072 bytes. All 152 requester reads and all
855 files checked after read-only reimport matched. The member digest
stayed unchanged through that last import.

Total elapsed time inside the 17 requester `pread` calls (excluding page
discard) went from 163 to 126 ms in one narrow comparison and from 94 to
240 ms in the other. The wide control went from 197 to 282 ms and from
113 to 257 ms even though its cache counters didn't change. The trial
therefore shows fewer owner misses in the narrow layout, but doesn't
establish a latency win or identify the cause of the slower control.

For the follow-up, we rebuilt the baseline in the prototype's worktree
with the same toolchain and release settings. We sampled owner CPU time
across 128 reads after the first two requests. The table shows CPU and
wall time per read; wall time includes page-discard advice.

| Layout | Pair | Baseline → prototype owner CPU (µs/read) | Baseline → prototype wall time (ms/read) |
| --- | ---: | ---: | ---: |
| 96 KiB | 1 | 1,260 → 2,378 | 5.40 → 7.13 |
| 96 KiB | 2 | 619 → 1,379 | 5.85 → 7.29 |
| 64 KiB | 1 | 3,474 → 2,371 | 11.73 → 9.23 |
| 64 KiB | 2 | 6,017 → 4,044 | 9.80 → 12.51 |

Both narrow pairs went from 130 requester misses to two, with two
additional donor misses on reread. The wide pairs still recorded two
requester misses and one donor miss per arm. The two same-binary wide
controls ranged from 766 to 3,278 µs of owner CPU per read, so this run
cannot attribute the wide increases to the prototype. All 1,584
requester reads and 855 file checks after read-only reimport matched.
The member digest did not change during the read-only verification.
The matched run log's SHA-256 is
`2f6d9cf2b79746ac2c6d1feff55f447d3d3d3cdaab8db5709fbdacc07d8a7e59`.

Keep the single-entry policy. The narrow miss reduction did not produce
a repeatable latency win, and the wide controls did not rule out a
regression. This comparison does not measure storage throughput or rank
the policy against OpenZFS or CephFS.

### Scan past warm files of different sizes

Keep the current policy. An experimental byte allowance protected all
warm files during the first scan, but the scan set needed another pass
to reach all hits. The full sequence showed no repeatable speedup.

Run the comparison in the [private mount namespace](#run-the-workload):

```sh
python3 -B validation/owner-cache-scan/mixed_hot_head.py CONTROL CANDIDATE SCRATCH
python3 -B validation/owner-cache-scan/mixed_hot_head.py CONTROL CANDIDATE SCRATCH --reverse
```

Each trial warms 112 complete files. The uniform layout uses 128 KiB
files and leaves 30 untouched 64 KiB copies in the cache. The mixed
layout alternates 128 and 120 KiB warm files and leaves 37 untouched
64 KiB copies. Both layouts start with 16,658,704 charged bytes under
the same 16 MiB dataset limit. The scan reads 135 new 120 KiB files.
The candidate lets the scan spend the same bounded byte allowance
when the smallest warm copy is at least as large as the incoming copy.
The candidate does not change victim order or raise the cache budget.

Two runs of three pairs per layout on Linux `6.8.0-147-generic`
compared control `tidefs/tidefs@a613ba3c46` against candidate
`tidefs/tidefs@2b8e31904f` using separate Rust 1.88 release builds.
Each pair used the same mounted Pool image. The fixture alternated
build order within each layout and reversed the starting order in
the second run. It checked 27,756 reads and 2,244 file comparisons
after read-only reimport. It dropped clean Linux pages before each
timed read and checked Pool and dataset counters against each other.
Timing excludes page-drop advice and status sampling.

For the mixed layout, both builds missed on all 135 first scan reads.
The control filled every miss; the candidate bypassed all 135 fills and
made no evictions. Across six trials the warm return hit 18 of 672 reads
on the control and all 672 on the candidate. The candidate then admitted
all 135 returning scan files per trial and refilled 20 on the next pass.
The control needed no refills on that next pass. Both builds hit every
read on the last two passes. From the first scan through the final pass,
owner fills fell from 2,272 to 930. These counts do not measure physical
I/O. The uniform layout's counters and charges matched in both builds.

The table shows the median of the three paired candidate/control ratios
in each run for the mixed layout. Below 1.00 favors the candidate.

| Metric | Run 1 | Run 2 |
| --- | ---: | ---: |
| First scan `pread` p95 | 0.83 | 0.72 |
| Warm return `pread` p95 | 0.73 | 0.54 |
| First pass after admitting the returning scan, `pread` p95 | 2.07 | 2.06 |
| Sum of timed `pread` intervals from scan through final pass | 0.85 | 1.01 |

Timing also varied in the uniform control. This comparison shows where
the candidate changes owner work; it does not rank filesystems or
establish a throughput improvement. The candidate passed 142 focused
Rust tests. The Rocq check proves that a skipped request fits every warm
copy's width bound and spends the full request width from the allowance.
No runtime code from this trial ships.


## Compare native and FUSE read-only reopens

Use a KVM host with Python 3, a static C toolchain, `readelf`, `cpio`,
`gzip`, QEMU, and static BusyBox. Use the `default`, `linuxKernelStable`,
and `tidefsPosixVfsKmod` outputs from the same locked TideFS revision.
Pass the paths to `tidefsctl`, `bzImage`, `tidefs_posix_vfs.ko`, and
BusyBox. Use an empty scratch directory for each run.

```sh
python3 -B validation/ordinary-native-vfs/run.py "$PWD" "$cli" "$kernel" \
  "$vfs" "$busybox" "$admission_scratch" "$evidence" --read-only-admission-only
python3 -B validation/owner-cache-scan/native-fixed-reopen/run.py "$PWD" \
  "$cli" "$kernel" "$vfs" "$busybox" "$pilot_scratch" --check-acl-refusal
python3 -B validation/owner-cache-scan/native-fixed-reopen/run.py "$PWD" \
  "$cli" "$kernel" "$vfs" "$busybox" "$timed_scratch" --pairs 8
```

Use `--native-first` for the repeat with reversed starting order. Each
run uses one exported 256 MiB singleton image for both carriers and
checks that neither read-only carrier changes its bytes. Each boot uses
the same two vCPUs and 768 MiB RAM. It reads 32 files of 128 KiB once
after mounting, then times four warm passes using open, read, and close.
Each pair checks file contents and final EOF, visible inode identity,
Unix-mode access for an allowed and an excluded user, and read-only
write refusal. It also checks native custody through export. The fixture
advises discard of one file's clean pages and repeats the access checks.
Only FUSE measures residency with `mincore`; the ordinary native file
refuses `mmap`, so advice alone does not establish a native cache miss.

The ACL check uses a separate image. FUSE enforced the named-reader
ACL; the ordinary native reader refused the ACL-bearing root with
`EOPNOTSUPP`, without changing the member. The timed image uses Unix
mode bits on both carriers. The native admission run covered 20 boots,
including 10 selected-record damage refusals across inline, indexed,
and sparse layouts.

Two runs on December 17, 2026 used TideFS `tidefs/tidefs@c5b6622d1e`,
Linux 7.3.8, and QEMU 8.2 with nested KVM. The host idle load was paused
for each run and restored afterward. Outer guest CPU steal was below 1%
for each carrier's aggregate boot intervals. The table shows medians of
eight trials per carrier and run.

| Run | Carrier | Import and mount (ms) | First pass reads/s | First pass p95 (ms) | Warm reopens/s | Warm p95 (ms) |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| 1 | FUSE | 180 | 518 | 2.532 | 4,364 | 0.365 |
| 1 | Native | 649 | 766 | 1.679 | 14,165 | 0.212 |
| 2 | FUSE | 204 | 440 | 3.071 | 3,348 | 0.476 |
| 2 | Native | 785 | 538 | 2.597 | 5,742 | 0.353 |

Native led on both warm metrics in 15 of 16 pairs and on both first-pass
metrics in 11 pairs. The 5,120 timed reads returned exact bytes. FUSE
reported 32 owner payload misses and fills on the first pass of each boot
and no payload activity during warm reopens. Neither carrier read the
virtual member during either timed pass. Import and mount had already
read 39,424 member sectors for FUSE and 10,400–10,408 for native. Those
are virtual block counts, not physical I/O. The first pass is cold at the
file-page layer, not a cold-media result. Native spent more time before
serving reads despite fewer sectors read. This result does not qualify
ACL-bearing data, native mappings, a default carrier switch, or parity
with OpenZFS or CephFS.


### Separate native Pool import from filesystem mount

The fixture reports the two native CLI calls separately. The combined
interval includes the sampling between them. The FUSE interval still
ends when the mounted owner first answers `pool status`. Neither
interval includes VM boot or loading the native module.

Two more eight-pair runs used the same `tidefs/tidefs@c5b6622d1e` build
and Linux 7.3.8 kernel, with the same nested guest configuration. The
host idle load was paused and restored afterward. Aggregate outer guest
CPU steal was below 0.5% for each carrier in both runs. The table shows
median elapsed times. The independent medians need not add up.

| Run | FUSE startup (ms) | Native startup (ms) | Native Pool import (ms) | Native filesystem mount (ms) |
| --- | ---: | ---: | ---: | ---: |
| 1 | 179 | 661 | 136 | 503 |
| 2 | 182 | 732 | 143 | 574 |

Filesystem mount took 76% and 77% of native startup at the median.
Import read 2,432 and 2,448 virtual member sectors. Mount read another
7,936 and 7,944 sectors, respectively. Neither carrier read the member
in either timed read pass. All 5,120 timed reads returned exact bytes;
read-only imports left the member unchanged.

Native mount checks the selected Pool root again before admitting the
filesystem. These measurements separate the CLI calls. They do not
separate Pool root verification, filesystem authentication, and work
needed to publish the mount. They do not justify skipping any check.


### Profile clean native filesystem mount

A diagnostic VFS module used the locked build at
`tidefs/tidefs@91e6581dc0` with only timing probes in `select_mount`.
The CLI, Linux 7.3.8 kernel, fixture, and exported member stayed fixed.
The probe sampled the monotonic clock at selection entry, after Pool
re-admission, before and after `envelope::verify`, and before returning
the selected mount. It emitted one record after a successful clean
read-only selection. The fixture read that record after export, outside
the measured interval. The stock module emitted none.

Eight pairs alternated the stock and diagnostic modules on the same
exported image. Both returned exact bytes in all 2,560 timed reads,
matched visible inodes and startup sector counts, and left the image
unchanged. Neither carrier read the virtual member in the timed read
passes. The host idle load was paused and restored; aggregate outer
CPU steal was 3.0% for stock and 2.9% for the diagnostic module.
The mount call median was 811 ms for stock and 822 ms with probes.
Individual pairs varied too much to estimate probe overhead from that
difference.

| Diagnostic interval | Median (ms) | Range (ms) |
| --- | ---: | ---: |
| Select target and re-admit Pool root | 7.46 | 4.53–9.09 |
| Resolve dataset, authenticate root, and read range head | 0.157 | 0.082–0.344 |
| Verify filesystem envelope and load namespace | 767 | 626–1,262 |
| Check ranges and finish selection | 0.005 | 0.003–0.017 |

Envelope verification and namespace load took 90–96% of the diagnostic
filesystem mount call. Pool re-admission took about 1% or less. This
workload points to the envelope and namespace path, not reuse of the
Pool admission result. The profile does not separate member waits,
record verification, and namespace reconstruction inside that call.
It does not qualify a product or default-carrier change.


### Separate file admission from namespace reconstruction

Eight more alternating stock and diagnostic pairs used the same exported
member, CLI, Linux 7.3.8 kernel, and reopen fixture. The diagnostic module
used the locked build at `tidefs/tidefs@975ed5d523`. Its phase timers
recorded wall time and the sum of time inside the member-read function.
That function calls `kernel_read`; the timer includes buffered copies,
waiting, and scheduling. It does not measure physical disk latency.
The counters belonged to the held member, and the fixture had no sibling
readers. The stock and diagnostic mount medians were 491 and 496 ms;
aggregate outer CPU steal was 0.25% and 0.14%, respectively.

| Diagnostic phase | Median elapsed (ms) | Median within member reads (ms) | Member read calls |
| --- | ---: | ---: | ---: |
| Superblock and manifest | 0.274 | 0.004 | 11 |
| Inode inventory | 0.725 | 0.033 | 132 |
| Directory graph | 0.087 | 0.001 | 7 |
| Selected-file admission | 478 | 357 | 352 |

File admission took over 99% of the four profiled phases. The median
per-run share inside its member-read calls was 74%; work outside those
calls took a median of 122 ms. The latter includes record checks and
file layout processing, not just hashing. All 2,560 timed reads returned
exact bytes, both modules matched the startup sector counts and visible
inodes, and the read-only boots left the member unchanged.

Evaluate fewer transfers for the same selected framed record before
changing when TideFS verifies it. A faster reader must preserve the
same selected identity and refuse damage at the same boundary. This
profile does not test a different admission or caching policy.


### Test one transfer per selected content frame

The candidate at `tidefs/tidefs@7881272147` attempted one positioned
read for a clean native read-only content frame of up to one 128 KiB
grain plus framing. It verified the same header, body, footer, trailer,
and chunk identity before publishing the mount. It used the body in
place and retained only the selected descriptor. Allocation or transfer
failure kept the split reader; a complete invalid record still failed
verification. The trial left block and writable admission outside the
new path.

The stock and candidate modules used the same Linux 7.3.8 kernel, CLI,
and exported singleton. Two eight-pair runs alternated module order,
with the opposite starting module in the second run. The table shows
mount-call medians; the read-call count comes from a separate matched
pair with probes in both modules.

| Measure | Stock | Candidate |
| --- | ---: | ---: |
| Filesystem mount, first run (ms) | 524 | 521 |
| Filesystem mount, second run (ms) | 626 | 605 |
| File-admission member reads in the instrumented pair | 352 | 256 |
| Virtual member sectors read during mount | 7,936 | 7,936 |

The candidate mounted faster in 11 of 16 pairs, but median paired
ratios were 0.994 and 0.959, and individual pairs varied in both
directions. Aggregate outer CPU steal ranged from 0.06% to 1.70% by
module and run. The first-read and warm results did not show a
consistent gain either. Keep the existing reader. The call-count
reduction did not establish a mount or read speedup.

All 5,120 timed reads returned exact bytes, the modules agreed on
visible inode identity, and read-only mounts left the exported member
unchanged. The candidate passed the native admission suite, including
10 selected-record damage refusals, and five live damage cases. Rocq
compiled and checked `ColdRawFramingWindow.native_small_frame_same_verdict`.
The theorem applies to any frame width under its stable-media assumption;
it does not prove that a single transfer is atomic.


### Measure digest cost on clean native mount

Eight paired runs used the same sealed 32-file singleton on Linux 7.3.8 with stock and
instrumented native modules from `tidefs/tidefs@c509e15894`. The probe
adds timers around the file-admission member reads, the framed trailer
checks (including their checksums and digests), and the separate
immutable-object digest. Both modules use the scalar implementation
here: the host supports AVX, not AVX2. No verification changes.

Eight pairs alternated the modules. Stock and instrumented mount
medians were 579 and 580 ms. Guest-wide outer CPU steal was 0.71% and
0.61%, respectively. The table gives diagnostic medians; each share
uses that run's filesystem mount time as its denominator.

| File-admission interval | Time (ms) | Share of mount | Calls per mount |
| --- | ---: | ---: | ---: |
| Entire file-admission phase | 549.0 | 94.7% | |
| Inside member reads | 420.1 | 72.4% | 352 |
| Framed trailer checks | 76.7 | 13.5% | 128 |
| Immutable-object digest | 24.1 | 4.2% | 32 |

Even removing the immutable-object digest's entire measured interval
would recover only about 4% in this workload, assuming the rest of the
mount stayed unchanged. Reusing the existing read accelerator would
recover less, and this trial did not measure that accelerator. Keep the
current check. The member-read interval includes waiting, copies, and
scheduling; it is not a measure of physical disk latency.

All 2,560 timed reads returned exact bytes. Both modules mounted
read-only, matched inode identity, read 7,936 virtual member sectors
during filesystem mount, and left the exported member unchanged.
Neither timed read pass read the virtual member. The profile does not
establish a speedup or qualify any alternative admission design.

| Evidence | SHA-256 |
| --- | --- |
| Stock module | `242f4c002faa58ea2df1e40b9078e1b0f5821e98a01060de60cee4bd8a982c57` |
| Instrumented module | `f9cb4def96e6c5747e7828595d946beb4f32ead6ac59774049d12241cbe18fd5` |
| Eight pairs | `72f0f513929546efc7ac3d6d0ee8454e1eec87fea67df5ca39d44577c3d73ce1` |


### Measure virtual block reads during clean native mount

Compare the same sealed 32-file image on an ext4-backed file and a
byte-identical copy in tmpfs. Use QEMU 8.2.2, nested KVM, Linux 7.3.8,
and the same instrumented module as the digest profile. Both instances
use the same virtio-blk device model and `cache=none`. This comparison
changes the virtual device backing. It does not measure a product change.

Alternate backing order over eight pairs with QEMU block events enabled.
Run another eight pairs with QEMU tracing off and reverse the starting
order. The file-admission probes stay on in both runs. The nested
kernel does not build ftrace, so the fixture uses QEMU submission and
completion event order, not a Linux scheduler trace. It matches each
request to a successful completion before reusing its request ID and
checks trace totals against the nested guest's virtual block counters.
The trace backend provides no timestamps. A `wait4` wrapper also samples
the mount command's CPU usage; this is coarse accounting for the mount
process, not a breakdown of the time inside member reads.

| QEMU block trace | Backing | Filesystem mount (ms) | File-admission member reads (ms) | Virtual device read time during mount (ms) |
| --- | --- | ---: | ---: | ---: |
| On | ext4 | 636.5 | 449.9 | 430.5 |
| On | tmpfs | 401.0 | 223.5 | 207.0 |
| Off | ext4 | 512.7 | 366.7 | 352.5 |
| Off | tmpfs | 336.6 | 190.1 | 175.5 |

The table gives medians. RAM backing reduced mount time in all 16
pairs. The paired median reductions were 36% with tracing and 35%
without it. The mount task's median accounted CPU time with QEMU
tracing off was 14.6 ms on ext4 and 13.8 ms on tmpfs. Aggregate outer
CPU steal stayed below 0.8% in each arm. The two runs took place at
different times; their difference does not isolate trace overhead.

All mounts read 7,936 virtual sectors in 992 requests during the
filesystem mount call. The traced mounts matched sector order across
backings and had at most one request outstanding at the virtual device.
All 5,120 timed reads returned exact bytes, without reading the virtual
member during either pass. The fixture matched visible inodes, checked
exclusive custody and release, and left both exported images unchanged.
The virtual request times include guest and host work. They do not
identify physical SSD latency or predict the gain from prefetch.

| Evidence | SHA-256 |
| --- | --- |
| Traced pairs | `42e137952dfbe480798d8ca12d0c8829415ed3481e8c52d6387bff4cfd881e93` |
| Pairs with QEMU tracing off | `cb2cb3f7470cbf76a4b44a5996d8613d579e411fb72df9ca43a9586b93ccf22c` |


### Read ahead selected bodies during clean native mount

A clean read-only native filesystem can hint at the next selected
plain data chunk just before checking it. The hint covers at most
128 KiB plus its chunk header and targets the held member. Linux can
discard its cached pages or ignore the hint. The ordinary read still
checks the exact frame, digests, and signed layout before publishing
any extent. The hint does not apply to writable mounts, native block
admission, or later demand reads.

Compare the stock and candidate modules on the same sealed 32-file
image, CLI, Linux 7.3.8 kernel, and nested `cache=none` virtio-blk
fixture used above. Alternate build order in two eight-pair runs with
QEMU tracing off. Reverse which build runs first in the second run.
Use four more pairs with QEMU block events to match requests to
completions and check the virtual-device counters.

| QEMU trace | Filesystem mount, stock / read-ahead (ms) | Median paired reduction |
| --- | ---: | ---: |
| Off, first run | 595 / 200 | 67% |
| Off, repeat | 587 / 222 | 62% |
| On | 549 / 171 | 69% |

Read-ahead lowered mount time in all 20 pairs. Each build read 7,936
sectors during filesystem mount. Stock submitted 992 requests for
eight sectors each; read-ahead submitted 32 requests for 248 sectors
each. The traced device still had at most one read outstanding: the
improvement came from larger requests, not higher queue depth. Outer
CPU steal was 5.72% for stock and 0.20% for read-ahead in the first
untraced run, and below 0.2% for both in the repeat.

The 6,400 timed reads returned exact bytes. Both builds matched inode
identity, preserved the exported member, and read no member sectors
in either timed read pass. First-pass and warm read latency varied;
this result is about filesystem mount latency. It does not qualify
other device geometries, memory pressure, or performance against
OpenZFS or CephFS.

The [native admission and live damage checks](../ordinary-native-vfs/README.md#ordinary-native-vfs-root-admission)
exercised the mounted refusal paths with the candidate. The
`NativeReadonlyPrefetch` model checks that the hint stays in the
selected body and within the member. It models the checked read as
unchanged; it does not prove Linux page-cache or I/O behavior.

| Evidence | SHA-256 |
| --- | --- |
| Stock module | `242f4c002faa58ea2df1e40b9078e1b0f5821e98a01060de60cee4bd8a982c57` |
| Read-ahead module | `4bf76663868d5f90cb4ee20bd3ff9428adeb19224da8852425d93dcee685e30c` |
| First run | `b54e415f551e1e3e0d3581564e80a16359d069858422974af4792bb89a3bf72d` |
| Repeat run | `e10214cc197638887ce02326f77668412299a6320a49efb439dc698e34c375b0` |
| QEMU traced run | `02aa05ca4a2635a6c319b0a6db9ddd0c927b55b030520e6af18a1dfa14771864` |


### Repeat the read-ahead comparison with dense and sparse files

Repeat the comparison with the same two modules, kernel, CLI, and
nested virtio-blk setup. Seed eight files of each shape on one singleton:
3 KiB dense, 8 KiB dense, 512 KiB plus 2,117 bytes dense, and 1 MiB
plus 3,333 bytes sparse. Each sparse file contains a 128 KiB head,
a 4 KiB island at 512 KiB, and the final 3,333 bytes. Export the Pool
before the first trial. Each arm uses the same exported image and a
fresh guest. The verifier checks the entire logical file and EOF, not
just the written ranges. It also checks sparse allocation, inode
identity, permissions, and release of the exclusive member claim.

| QEMU trace | Filesystem mount, stock / read-ahead (ms) | Median paired reduction |
| --- | ---: | ---: |
| Off, first eight pairs | 744 / 263 | 65% |
| Off, eight pairs with opposite starting build | 777 / 253 | 67% |
| On, four pairs | 770 / 241 | 69% |

Read-ahead lowered filesystem mount time in all 20 pairs. Each build
read 11,976 virtual sectors during mount. Read-ahead cut requests from
1,497 to 57; the largest traced request grew from 8 to 248 sectors.
The traced device still had at most one read outstanding. Aggregate
outer CPU steal stayed below 1.9% in each arm. Both builds returned
exact bytes in all 6,400 timed reads and left the image unchanged.
Neither timed pass read the virtual member. First-pass and warm read
latency varied between runs; the repeatable gain was in mount time.

The fixture checks mixed file shapes, including holes and partial
final chunks. It does not bound page-cache residency under memory
pressure or measure effects on sibling Pools.

| Evidence | SHA-256 |
| --- | --- |
| Exported mixed image | `4b09436c73e084aec114a7bdbeeaf81c36a7d0e5d61bee47bfa00695b50fd488` |
| First run | `f85d30eac45fb1e4174c578728389d3b18143d61f590994bfe60ffa81483f86d` |
| Repeat run | `2812a8d6b09d2cc11a245b529003d546fe0c0c6a2e4a447bd9d4779e423a6199` |
| Completeness-checked block trace run | `e1da26b59af57cff2e116e2d3cb1cb4f3ba9aeb0938a19fb48889712e6b911a4` |


### Mount beside a warm Pool under memory pressure

Use the same stock and read-ahead modules and mixed-file target image.
Give a second native read-only Pool its own virtual member and Pool
identity. Both share a Linux memory cgroup with `memory.max` at
128 MiB and swap disabled. Before starting the target import, read
all 32 sibling files and verify that another full pass issues no
sibling member reads.

Compare stock, read-ahead, and a sibling-only control that omits the
target import and mount. Rotate all three arms through six rounds.
In each of two pressure runs, set `memory.high` to the guest cgroup's
current usage after warming the sibling, about 12.8–13.3 MiB. Reverse
the starting order in the second run. In a third run, leave
`memory.high` unlimited and keep the same hard limit. Use a fresh guest
for each arm and the same two exported images within each run. Each
arm uses one native module, including when warming its sibling.

| Condition | Target mount, stock / read-ahead (ms) | Median paired reduction | Sibling member sectors in first and repeat passes |
| --- | ---: | ---: | ---: |
| Pressure, first | 1,002 / 389 | 65% | 0 in all three arms |
| Pressure, repeat | 1,508 / 532 | 63% | 0 in all three arms |
| No `memory.high` limit | 1,296 / 435 | 67% | 0 in all three arms |

Read-ahead lowered target mount time in all 18 pairs and cut its
requests from 1,497 to 57 at the same 11,976 sectors. The cgroup
recorded reclaim during target mounts in the pressure runs, with
median counts of 431–529 pages across the four mounting arms. During
the following sibling passes, Linux counted thousands of file-page
refaults even in the sibling-only control. These are counts for the
whole cgroup, not for individual Pools or a specific cache layer.
They do not contradict the lack of sibling block reads. Sibling read
latency varied, and aggregate outer CPU steal reached 5.2% by arm.
This comparison does not establish sibling latency isolation or bound
residency under stronger pressure.

All 10,368 timed sibling reads and 1,152 additional target file checks
matched the expected bytes, holes, and EOF. The fixture matched visible
sibling inodes, checked read-only permissions and member custody, and
left both exported images unchanged. No OOM occurred.

| Evidence | SHA-256 |
| --- | --- |
| First pressure run | `9f7aeed51feeb0007ca44c7c2915c2580b901232d3336af158b5ec09dae3c932` |
| Repeat pressure run | `3c0889b002c0eeb1d10c759a2a379d3952b5a722149fe79838841f45ee584e53` |
| Run with no `memory.high` limit | `0f1cfa0479d588ad3b228e9ebcf84601afef086e4615c701e4fd3627eaaf454f` |


### Compare startup through the first verified pass

Use the sealed 32-file mixed image, the same nested Linux kernel and
CLI, and the same two native modules as in the read-ahead comparison.
The FUSE arm loads no native module. Start a fresh guest for each arm
and rotate FUSE, native without the hint, and native with read-ahead
through two six-round runs. Reverse the starting sequence in the repeat.

Startup starts at Pool import and ends at native mount return or when
FUSE has mounted and answers live status. Measure from that same start
through the first full byte and EOF check of all 32 files. Report the
128-read warm pass separately. The endpoint includes the small harness
interval between readiness and the reader. Print the captured FUSE
readiness JSON after the first pass: writing it to the serial console
before the pass added FUSE-only overhead in the discarded timing runs.

| Carrier | Startup (ms), first / repeat | Through first verified pass (ms), first / repeat | Warm pass (ms), first / repeat |
| --- | ---: | ---: | ---: |
| FUSE | 459 / 494 | 828 / 884 | 386 / 335 |
| Native without read-ahead | 1,497 / 1,512 | 1,812 / 1,802 | 293 / 286 |
| Native with read-ahead | 710 / 716 | 981 / 984 | 298 / 283 |

The table gives medians. Read-ahead cut the paired native endpoint by
50% and 45%. Native with read-ahead took 19% and 10% longer than FUSE
through the first pass at the paired medians; FUSE reached that endpoint
first in 11 of 12 rounds. The native read-ahead arm finished the warm
pass faster than FUSE in 9 of 12 rounds. Its warm performance against
native without read-ahead varied. Aggregate outer CPU steal was below
1.4% in each arm.

All 5,760 timed reads matched, including sparse holes and partial tails.
Both carriers matched inodes and preserved the exported image. Startup
read 41,344 virtual member sectors in FUSE and 14,832 in either native
arm. Neither timed read pass issued member reads. FUSE recorded 40
owner payload misses and 24 fills in each first pass and no payload
activity in the warm pass. The first pass starts with cold file pages,
not cold media. The result uses one mixed image and does not establish a
default carrier change or parity with OpenZFS or CephFS.

| Evidence | SHA-256 |
| --- | --- |
| First run | `2e7f71f520920c61777f9a2a7c98cb57409d689eeec5ecddd1748631b5207b78` |
| Repeat run | `7fab74aeee7a01d7be2eccb52673fca22db2668060e7f36aa257d4b734924b14` |

### Measure native startup payback across repeated passes

Native read-only ran the resident repeat passes faster, but its startup
cost did not pay back within eight passes in either run's median. Keep
FUSE as the default. This comparison does not rank TideFS against
OpenZFS or CephFS.

Use the packaged CLI, its Linux kernel, the matching ordinary native
VFS module, and a static BusyBox. Start with two empty work directories.
Run the same mixed image in opposite carrier orders:

```sh
runner=validation/owner-cache-scan/native-fixed-reopen/run.py
python3 -B "$runner" "$PWD" "$CLI" "$KERNEL" "$VFS" "$BUSYBOX" "$FIRST" \
  --payback --pairs 8
python3 -B "$runner" "$PWD" "$CLI" "$KERNEL" "$VFS" "$BUSYBOX" "$REPEAT" \
  --payback --pairs 8 --native-first --sealed-member "$FIRST/singleton.raw"
```

Each arm boots a fresh guest and verifies the exact bytes and EOF of 32
dense and sparse files in eight passes. The runner reports each pass
and the cumulative time from import through that pass. The sequences
with and without clean page discard start from separate imports. The
discard sequence counts file pages before and after advice when the
kernel supports that observation. An unavailable observation does not
prove eviction. Application pass times exclude the discard work;
cumulative times include it. FUSE owner counters and virtual member
sectors count different work from application reads.

On December 19, 2026, two counterbalanced runs used the packaged
`tidefs/tidefs@bc545c5032` CLI and native module with Linux 7.3.8.
Each run alternated which carrier and advice condition went first,
and the repeat reversed that sequence. Cells show median cumulative
milliseconds as **FUSE / native** for eight pairs per row.

| Run | Between passes | Mount ready | Through pass 1 | Through pass 4 | Through pass 8 | Native ahead at pass 8 |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| First | No advice | 317 / 525 | 548 / 688 | 716 / 828 | 972 / 1,036 | 3 of 8 |
| Repeat | No advice | 270 / 512 | 443 / 671 | 622 / 837 | 880 / 1,060 | 1 of 8 |
| First | Discard advice | 299 / 504 | 500 / 665 | 795 / 992 | 1,203 / 1,436 | 2 of 8 |
| Repeat | Discard advice | 271 / 514 | 470 / 671 | 805 / 1,007 | 1,237 / 1,474 | 0 of 8 |

The resident pass 2–8 medians span 56–67 ms on FUSE and 51–55 ms on
native. The startup difference still dominates at pass eight. Native
read 14,872 virtual member sectors by mount readiness versus 55,296 on
FUSE. Neither read another member sector during the passes. These are
virtual block counts, not physical-media reads.

The packaged kernel disables `cachestat`, so file-page residency after
discard advice is unknown for both carriers. FUSE served 168 owner
cache hits (30,109,464 bytes) per advice arm and none without advice.
Fills stayed at 24. This shows more reads reached the owner after
advice; it does not establish that both carriers lost the same pages.

All 16,384 timed file reads passed exact-byte, sparse-hole, and EOF
checks. Both carriers exposed the same 32 inode numbers; native held
exclusive member ownership until export. The sealed member digest
stayed unchanged. With the host CPU burner paused, outer-guest CPU
steal across boots was 0.29–0.75% across the eight carrier/condition
groups. The burner was restored after the runs.
