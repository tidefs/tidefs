# Buffered sequential reads still repeat manifest work

A 64 MiB buffered stream on a disposable TideFS singleton missed the
matched OpenZFS throughput and p95 targets in all six pairs. In a separate
trace, each TideFS pass read the same manifest frame 512 times. The next
trial should remove redundant authenticated metadata work before adding
another process handoff.

## Matched mounted result

Each arm used a fresh 512 MiB file-backed singleton on the same nine-vCPU
Linux guest. The fixture generated an incompressible 64 MiB file, synced
the file and directory, exported, and reopened read-only. One reader used
64 sequential 1 MiB `preadv` calls per pass without `O_DIRECT`. TideFS
used its existing buffered route with no hosted-read or experimental
content-unit settings. OpenZFS used 128 KiB records, BLAKE3, and no
compression or deduplication. Both arms disabled atime. The order
alternated across six pairs; all 24 timed passes and two separate traced
passes matched SHA-256, length and EOF. We did not drop host caches.

| Pass after reopen | TideFS MiB/s, median (range) | OpenZFS MiB/s, median (range) | TideFS p95, median | OpenZFS p95, median |
| --- | ---: | ---: | ---: | ---: |
| First | 187.74 (182.27–192.47) | 1,425.88 (1,392.00–1,681.94) | 5.502 ms | 0.791 ms |
| Repeat | 190.44 (188.95–193.31) | 2,397.17 (2,323.19–2,432.22) | 5.345 ms | 0.462 ms |

This is a new bracket on a pinned experimental binary with its hosted
features off. It does not measure a speedup over the older installed
build or establish a current-master baseline. Guest steal measured at
most 3.34% by coarse CPU ticks.

## What the trace supports

Each pass issued 4,096 successful `pread64` calls on the exact member
and received 75.23 MiB. The same 20,660-byte range and adjacent 96-byte
header each appeared 512 times. This matches the manifest frame sizes
and repetition in the earlier sequential-read attribution. The same
493-byte range appeared 1,024 times, consistent with the two manifest
receipt reads around each fetch. The trace also counted 512 distinct
131,244-byte body reads. These are syscall counts and returned bytes,
not physical media traffic or CPU-time attribution.

The earlier [single-hop worker trial](HOSTED-WORKER-READ.md) kept the
owner's manifest and chunk checks. Worker-side raw verification improved
its two-client result but still lost to native TideFS and OpenZFS. Giving
the existing transfer worker sole responsibility for authenticating its
own output would change the integrity boundary; a sealed output and
matching return tuple alone would not bind the reported digest to its
bytes. Keep the independent digest check.

## Next acceptance cut

Test reuse of a bounded, authenticated metadata entry on the normal
buffered route. Start with one selected view and no on-media format
change. Charge the retained bytes, bind the entry to the exact selected
file and manifest identity, and keep retention separate from the member
lease for each chunk. Never treat a miss as a hole or EOF. Keep the
payload checks. Establish the invalidation and error contract before
extending the scope to writable mounts: a new view, changed file,
retirement, or a failed verification must not turn old bytes into a
successful read. Scrub must still check media independently of what the
reader retains.

Test exact reads and reopen plus eviction and damaged metadata. Count
which member calls go away, then compare clean throughput and p95 against
the unchanged build and OpenZFS. A lower call count alone is not a pass.
The [bounded mapping-leaf design](../../../docs/design/foreground-storage-redesign.md#reuse-one-authenticated-mapping-leaf-for-adjacent-reads)
is the longer-term option for files whose complete manifest exceeds the
retention budget.

| Item | Revision or SHA-256 |
| --- | --- |
| TideFS CLI source | `74f24d0f99a26faa09fdfed1bf2eceb244637e5f` |
| Buffered fixture | `bcbe9fa5e4656ef78f5be51c92b4c2a8ea67df28` |
| TideFS CLI binary | `5980cd288f7ddf277299593672e67d62ea1df0aa253515dd4f70be65d432da87` |
| Timing and trace summary rows | `ee1d19b30f09dba54d4f3baea81b423154fa81dc7c0b48b8767b80f72fc12a27` |
| Member trace | `19fd9bc97c29e3c7326e1670c61cc4d5e937f75aa44d537eedab670b7a3f1cc0` |
| Runner log | `df80ed25743f6895996f60e496abe6d4ceb10351751927db0ef271c974c5a2f0` |
| Linux | `7.0.0-44-generic` |
| OpenZFS tools / module | `2.2.2-0ubuntu9.5` / `2.4.1-1ubuntu5.1` |

## Retain one verified manifest

One retained manifest per imported Pool removed about half of the member
read calls. Throughput rose in all six paired trials. OpenZFS still led
by a wide margin, so the prototype stays off master.

The trial enables the slot only for ordinary buffered partial reads on
an opt-in read-only local singleton mount. A hit matches the filesystem
view, dataset, inode generation, data version, size, and live raw
payload and receipt identities under the owner borrow. A miss uses the
existing checked read. Retention requires a plain checked raw-slot
witness; recovered predecessor bytes do not supply one. The 32 KiB
limit counts the decoded row capacity and entry fields. The slot carries
neither a physical pin nor authority to skip chunk verification. This
is a per-Pool limit, not a host-wide budget. There are no new workers,
format changes, or writable-mount claims.

| Pass | Control MiB/s | Retained MiB/s | OpenZFS MiB/s | Control p95 | Retained p95 | OpenZFS p95 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| First after reopen | 179.66 | 230.12 | 1,398.06 | 8.844 ms | 4.572 ms | 0.848 ms |
| Repeat | 190.75 | 238.51 | 2,336.32 | 5.364 ms | 5.065 ms | 0.462 ms |

Each cell is the median of six batches. Both TideFS arms ran the same
experimental build. The fixture rotated the order of the three arms,
used the same 64 MiB exact-read workload, and did not drop caches. All
36 timed passes and four separate traced passes matched length, EOF,
and SHA-256. The median paired throughput gain over the control was
29.0% on the first pass and 26.3% on repeat. First-pass p95 improved in
five pairs; repeat p95 improved in three. The retained arm trailed
OpenZFS throughput by 83.4% on the first pass and 89.7% on repeat, by
median paired ratios rather than ratios of the table medians.

| Trace per 64 MiB pass | Control, either pass | Retained, first | Retained, repeat |
| --- | ---: | ---: | ---: |
| Member `pread64` calls | 4,096 | 2,052 | 2,048 |
| Manifest frame reads (tail) | 512 | 1 | 0 |
| Chunk frame reads (tail) | 512 | 512 | 512 |
| Total returned member bytes | 78,882,816 | 67,772,654 | 67,750,912 |

In three disposable fault trials, damage before the first read returned
`EIO`. After a verified manifest entered the slot, the next cold chunk
read returned exact bytes using that retained metadata despite damage to
the manifest on disk. A damaged chunk still returned `EIO`. Reading a
second file evicted the first manifest and exposed the original manifest
fault on the next uncached read. After restoring the bytes, both files
matched on read-only reopen. A read from retained metadata does not
certify the current media; scrub must do that independently. The Rocq
model checks selected identity, the retention bound, and the separate
payload check under their stated premises. It does not prove the Rust,
carrier, or media behavior.

The remaining gap is too large to justify widening the route on this
result alone. Attribute the remaining chunk verification on this same
fixture before deciding whether to reuse equivalent integrity evidence
or change the layout. Preserve exact selected placement and independent
scrub checks.

| Item | Revision or SHA-256 |
| --- | --- |
| Experimental runtime and Rocq model | `650c7c5747d5603882fdb6cc9cba7292c19356fd` |
| Timing and fault fixtures | `1d6ccfc7527427f27b3b57012908380a46190203` |
| Common TideFS CLI | `110e8572de4cc613db2a670b0ef451a0c506cbaf7c6fb5d98780bebf38bdc947` |
| Timing and trace summary rows | `cd7fcee6793cd37c3bb88f9562b96d364cf853885262f41ea52dafe26044180a` |
| Control member trace | `03b8ff87298f28a877610317d5a6234f87fa605bbabd1042fe09355112b566aa` |
| Retained member trace | `40aae7ffaeb1f3f3ee6221a8fe51e040c212276101fdb997e985ffe969becc31` |
| Three mounted fault trials | `81dd92024ac12c46683a8f693d318dc73f406425f0c5d607225d853c42001beb` |

## Where the remaining read time goes

With the manifest retained, three integrity scopes occupied 71% of
elapsed time. The raw trailer was the largest single scope. It computes
both the payload and full-record digests. Positioned reads of chunk
headers and tails took about 13–14 ms per 64 MiB pass; the trailer alone
took about 100 ms.

The diagnostic build adds disjoint elapsed scopes to the existing
buffered route without changing any checks. Each of six fresh
read-only imports completed a first and repeat pass. All twelve passes
matched SHA-256, length, and EOF. Each pass joined exactly 512 chunk
samples to the application read interval. Per chunk, the analyzer
required two receipt observations, two positioned body reads, one
measurement for each hash scope, one filesystem check and decode, and
one copy into the FUSE reply buffer. The fixture stored the samples in
memory and emitted them after the reads, when the mount thread exited.

| Stage, summed per pass | First, median ms | Repeat, median ms |
| --- | ---: | ---: |
| Receipt before payload | 8.16 | 8.14 |
| Receipt after payload | 5.42 | 5.28 |
| Positioned chunk reads | 13.20 | 13.66 |
| Raw payload checksum | 48.03 | 47.77 |
| Raw trailer digests, both transcripts | 99.93 | 99.23 |
| Placement digest | 50.82 | 51.04 |
| Filesystem checksum comparison and decode | 5.86 | 5.51 |
| Copy into reply buffer | 5.38 | 5.36 |
| Other work inside chunk scopes | 12.44 | 12.49 |
| Outside chunk scopes | 30.98 | 30.51 |
| Application read interval | 281.73 | 281.03 |

These are instrumented elapsed times, not CPU counters or cold-media
latency. Receipt scopes include their own member I/O and checks; the
positioned-read row excludes those calls. The filesystem reused a
verified raw checksum witness on the measured plain chunks. The copy
row does not include any transfer after the filesystem builds the reply
buffer. Per-stage medians need not sum to the median read interval.
The uninstrumented comparison above remains the throughput reference.

With all else held constant, setting only the placement hash time to
zero gives a 1.22× median speedup in these traces. Setting both trailer
transcripts to zero gives 1.55–1.57×. Setting all three hash scopes to
zero gives 3.44–3.45×. These counterfactuals are not proposed changes
or guarantees about a redesigned read path. The raw checksum, trailer,
and placement digests cover different transcripts or authority. Matching
length and bytes alone does not make their evidence interchangeable.

Keep the current checks. The measured gap calls for less work per
foreground byte and fewer fixed costs per request. The next layout trial
should test exact selected extent evidence, independent scrub detection,
and a bounded read submission that can serve adjacent chunks without
another per-chunk handoff. Compare it with the unchanged buffered route
and OpenZFS before widening the carrier.

| Item | Revision or SHA-256 |
| --- | --- |
| Experimental runtime before instrumentation | `650c7c5747d5603882fdb6cc9cba7292c19356fd` |
| Instrumentation, fixture, and analyzer | `03699fad61e2c0aa503e7214df18a4097c608042` |
| Diagnostic CLI | `7ace0d108a777ffcff96615255031fdbca133ae5da088d763d08c92d3fc54c00` |
| Captured rows and phase archive manifest | `b1321bbf1052ce94228ce1f436c4dea52440b3baf925a86b4e2dabe2a7a1a961` |
| Validated summary | `5237ca2566a7797d6a0d250306f20a172fb0f934d1e31934fab13ba4bc2e881b` |

## Measure the buffered FUSE window

A larger Linux read-ahead window let four or eight adjacent chunks arrive
in one FUSE request. It improved throughput by at most 12% in the paired
comparison. This is a way to test a wider request, not a reason to change
the default.

The fixture traced successful reads from `/dev/fuse` after read-only
reopen. It used the syscall return time to place each `READ` in its
application pass. It checked the target inode, unique request IDs, and
exact coverage of the file with no gaps or duplicate ranges. The kernel
offered 128 KiB read-ahead at `INIT` and the mount started at 128 KiB.
The two wider arms changed only the backing-device read-ahead setting of
the disposable FUSE mount and restored it before export. They did not
change kernel negotiation, the layout, or the verifier.

| Read-ahead window | Requests per 64 MiB pass | Observed FUSE request size |
| --- | ---: | ---: |
| 128 KiB default | 512 | 128 KiB |
| 512 KiB override | 128 | 512 KiB |
| 1 MiB override | 64 | 1 MiB |

Eight untraced rounds rotated the three TideFS configurations and the
OpenZFS control on the same nine-vCPU Linux guest. TideFS used the same
retained-manifest build in all three arms. Each pass read the same 64 MiB
file using 64 buffered 1 MiB `preadv` calls. All 64 timed passes and six
separate traced passes matched length, EOF, and SHA-256. No arm dropped
host caches.

| Arm | First MiB/s | Repeat MiB/s | First p95 | Repeat p95 |
| --- | ---: | ---: | ---: | ---: |
| TideFS, 128 KiB | 235.23 | 238.93 | 4.400 ms | 4.286 ms |
| TideFS, 512 KiB | 261.09 | 260.20 | 3.925 ms | 3.988 ms |
| TideFS, 1 MiB | 265.37 | 266.62 | 3.959 ms | 3.905 ms |
| OpenZFS | 1,535.55 | 2,332.07 | 0.817 ms | 0.468 ms |

At 1 MiB, median paired throughput rose 12.3% on the first pass and
11.7% on repeat. All eight pairs improved on both passes. Paired p95
fell by 10.3% and 9.5%. The table reports medians of individual runs,
not medians of pair ratios. The comparison covers one sequential reader
on this guest. It does not show how larger windows affect sparse reads,
mixed streams, memory pressure, or interrupt latency.

Use the 512 KiB request to test one bounded handoff for four adjacent
128 KiB verification units. Keep the default 128 KiB case in the same
bracket. On that case, the layout must verify only the requested unit
without requiring kernel tuning or charging the full transfer group.
Do not delay a 128 KiB reply to wait for the next request. The wider
request is useful only if the selected map and output bind each unit
independently, and scrub still verifies the full stored frame.

| Item | Revision or SHA-256 |
| --- | --- |
| TideFS runtime | `650c7c5747d5603882fdb6cc9cba7292c19356fd` |
| Fixture and analyzer | `a41f61c72dc456f2898b213390634e7ca3b3e357` |
| TideFS CLI | `110e8572de4cc613db2a670b0ef451a0c506cbaf7c6fb5d98780bebf38bdc947` |
| Timing and wire-trace archive manifest | `025d6669ac32f2c6f33e4190633cad9b6da208e3d416822c5a8ece14c56c4f50` |
| Validated summary | `d233e9a5b41e9056985dd282d605e9de34d0506efba13156baeb72bbfb311156` |

## Default-path fix

`886bc12ef` shipped the single-entry manifest reuse for local read-only
singleton FUSE imports without requiring an environment switch. It leaves
writes, chunk verification, and the media format unchanged.

Six rotated Linux rounds repeated the 64 MiB fixture with release builds
from `635b547be` with and without the fix, plus OpenZFS. All 36 timed and
four separate traced passes matched bytes, length, and EOF. The paired
throughput gain was 24.0% on the first pass and 25.0% on repeat. Paired
p95 fell by 20.3% and 19.2%. Member calls fell from 4,096 per pass to
2,052 on the first pass and 2,048 on repeat.

| Arm | First MiB/s | Repeat MiB/s | First p95 | Repeat p95 |
| --- | ---: | ---: | ---: | ---: |
| TideFS control | 191.31 | 192.52 | 5.475 ms | 5.284 ms |
| TideFS with fix | 232.58 | 239.44 | 4.396 ms | 4.284 ms |
| OpenZFS | 1,370.94 | 2,358.18 | 0.908 ms | 0.462 ms |

Three fault trials plus a run of the committed fixture checked cold
manifest refusal, chunk refusal with metadata retained, eviction, and
exact reopen after restoration. The fixture landed at `3128744d9`.

## Inspect buffered manifest residency

On a live read-only import, check `pool status POOL --cache-only --json`
for `mounted_read_cache.buffered_manifest_bytes`. The owning dataset
row reports the same field. The cache total already includes those
bytes. Full status reports the same charges in JSON and text. A
cache-only query does not take the data-owner lock.

Run `buffered-manifest-fault.py TIDEFSCTL SCRATCH --admission reserved`
as root on a disposable Linux guest with a fresh private tmpfs at
`/run` and an empty `/run/tidefs`. Run again in a fresh namespace with
`--admission bypassed`. On Linux 7.0.0-44 the verified manifest cost
648 bytes with credit. The charge cleared on eviction and started at
zero after reimport. It stayed zero without credit. Both runs refused
damaged data and reopened with exact file bytes.

With the governor-owned charge, the same reserved fixture reported
624 bytes in both JSON views. The reservation now stores only a
governor handle in the manifest entry, so the charge is 24 bytes
smaller. The bypassed case stayed at zero. Both views agreed through
admission, eviction, and reimport.

## Two interleaved files

Keep the one-entry cache. A two-entry trial retained both verified
manifests, but the avoided metadata reads did not pay for a larger cache.
Alternating 1 MiB application reads from two files switched manifests 64
times per 64 MiB pass, not once per 128 KiB FUSE request.

Six rotated Linux rounds compared matched release builds from
`7fd59ab8f` and OpenZFS. The single-file control used six separate
alternating pairs. All 60 untraced and four separate traced passes
returned exact bytes, lengths, and EOF after clean read-only import.
The fixture left FUSE read-ahead at 128 KiB. OpenZFS used 128 KiB records,
BLAKE3, and no compression or deduplication.

| Arm, two interleaved 32 MiB files | First MiB/s | Repeat MiB/s | First p95 | Repeat p95 |
| --- | ---: | ---: | ---: | ---: |
| One entry | 231.82 | 233.11 | 4.693 ms | 4.479 ms |
| Two entries | 228.91 | 241.67 | 4.518 ms | 4.317 ms |
| OpenZFS | 1,340.99 | 2,326.57 | 1.016 ms | 0.460 ms |

Median paired throughput changes were +0.7% and +3.2% for two files,
and +0.4% and −2.2% for one file. Repeat single-file p95 rose 5.9%
in the median pair and was worse in five of six pairs. The traces
counted 2,304 member reads per interleaved pass with one entry, and 2,056
and 2,048 with two. Both still read all 512 chunk bodies.

Three mounted fault trials checked cold manifest refusal, successful
reuse after reading a second file, `EIO` for a damaged selected body,
metadata refusal after eviction by two other files, and exact reopen
of all three files after restoration.

Run rows SHA-256:
`045889b05069fb7951f8e5695f11e68ed0addbcbb303102b1aee1029f589bfcc`.
