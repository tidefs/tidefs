# Direct ingest writes one payload batch

The ordinary singleton FUSE path does not copy a staged user payload to
another location at selection in this workload. In each of two traced
runs, a single 16,880,609-byte positioned write covered all 128 final
chunk bodies. One later positioned read covered exactly that range.
The 16 MiB of input accounted for all but 103,393 bytes of the batch.
The remaining I/O included smaller reads, writes, and barriers; the
payload batch does not replace them.

For each cut, the fixture confirmed that none of the input chunks were
present before writing. It killed the FUSE owner after file `fsync`
returned and before closing the descriptor. It joined the exact chunk
bytes and frame offsets on the member to the successful write and read
ranges. It found one matching raw frame for each chunk, all under the
same content version. Fresh read-only mount returned the exact file and
the unchanged guard file without an intervening export. These are owner
cuts, not physical power cuts. The trace measures calls at the member
file boundary, not device-internal write amplification.

## Clean comparison

Both arms used fresh 512 MiB file-backed members on the same Linux
7.0.0-44 guest. Each ran 128 sequential 128 KiB buffered writes of
deterministic distinct data into an empty file, then explicit `fsync`,
close, export, and read-only reimport. OpenZFS used `sync=standard`,
SHA-256 checksums, 128 KiB records, and no compression, deduplication,
or atime updates. The TideFS arm used the ordinary mount with checksums
and no optional staging. All six untraced runs verified exact bytes.

| Metric | TideFS FUSE | OpenZFS |
| --- | ---: | ---: |
| Time through `fsync`, individual runs (s) | 2.743 / 2.641 / 4.042 | 0.452 / 0.697 / 0.499 |
| Time through `fsync`, median (s) | 2.743 | 0.499 |
| Throughput through `fsync`, median (MiB/s) | 5.83 | 32.10 |
| Buffered write p95, median (ms) | 77.757 | 0.586 |
| `fsync` alone, median (ms) | 1,043.282 | 41.603 |
| Time through export, median (s) | 4.265 | 0.767 |

Variation exceeds the 5% acceptance limit. The comparison misses the
target; it cannot isolate the cause of the gap. Do not compare traced
times with the clean runs, or use these results to remove verification,
qualify a topology, or claim Ceph parity.

| Artifact | Revision or SHA-256 |
| --- | --- |
| TideFS CLI source | `tidefs/tidefs@991a547cf` plus the exact Rust changes landed in `tidefs/tidefs@661af3e1b` |
| CLI | `fddf4db3da3d72971ace6799a67dd04b6112e8f8e585d0c4ce0beb1d37091ada` |
| Fixture | `06009fbc0c2e90b26b32f119709dd04617fde6bf470de6acbcc02e73a915fb71` |
| Clean and cut log | `68d77cdce8aa185f29cb8951f09afe7b6c0df05969c2e329aea331545c0c0b33` |
| Trace-to-frame join log | `796b5ba48275d41945b238a0f36a5757ca26be88253441c7db3d80bd268cc9d4` |
| OpenZFS | Userspace `2.2.2-0ubuntu9.5`, module `2.4.1-1ubuntu5.1` |

## Vary the explicit sync interval

Larger sync intervals reduced total time on both filesystems, but did not
close the throughput gap. Four alternating pairs per interval used the
same Linux guest and OpenZFS settings as above. Each run wrote a fresh
16 MiB stream in 128 KiB buffered writes and called `fsync` every 1, 4, or
16 MiB on both filesystems. Setup synced the empty destination, the guard,
and the directory. All 24 arms exported and reopened both files exactly.
No tracing or fault injection ran during this comparison.

| Sync interval | Time through final `fsync`, TideFS / OpenZFS (ms) | Throughput, TideFS / OpenZFS (MiB/s) | Buffered write p95, TideFS / OpenZFS (ms) | Total time inside `fsync`, TideFS / OpenZFS (ms) |
| --- | ---: | ---: | ---: | ---: |
| 1 MiB | 418 / 127 | 38.3 / 126.2 | 0.821 / 0.219 | 335 / 110 |
| 4 MiB | 306 / 86 | 52.3 / 186.7 | 0.938 / 0.242 | 209 / 77 |
| 16 MiB | 264 / 71 | 60.6 / 223.9 | 0.869 / 0.201 | 180 / 9 |

Each value is a median across runs; throughput uses the time through the
final `fsync`. Individual times through that boundary, in run order:

| Sync interval | TideFS (ms) | OpenZFS (ms) |
| --- | --- | --- |
| 1 MiB | 432.7, 417.1, 418.0, 412.0 | 128.1, 130.9, 124.7, 125.5 |
| 4 MiB | 278.6, 279.1, 333.2, 337.6 | 81.7, 76.5, 90.1, 89.7 |
| 16 MiB | 265.4, 258.1, 263.7, 264.0 | 73.0, 71.5, 64.3, 71.4 |

TideFS took 3.29–3.69 times as long through the final sync. The 4 MiB
row was noisy, but no interval came close to the throughput or write
latency target. Time spent inside `fsync` includes preparation and
verification, not just device barriers; time outside it can include
writeback. Use the existing direct path as the control for further
attribution. Do not earn a shorter reply by changing the requested
sync interval or counting unfinished drain as a saving.

| Artifact | Revision or SHA-256 |
| --- | --- |
| TideFS release build | `tidefs/tidefs@e135e9d0d` |
| CLI | `12057778f80c00dcd479c93f0d8ac2545627884318d440b6e0a7929dd2784ce0` |
| Fixture | `634700ce4c1cf45ff05650c989805ed67064f5652dc59a647b67620f9486ecbe` |
| Run log | `7e4ef874108f8f856f40759f68327ab2be9674965252e90d0a805209e92406b7` |

### Separate the repeated commit work from the content batch

Four diagnostic runs per interval traced the same fresh 16 MiB stream on
TideFS. The trace matched all 68 application `fsync` calls to FUSE dispatch
intervals. Each used the ordinary content append and the combined
filesystem checkpoint publisher, not the fallback publisher. All eight
runs exported and reopened the stream and guard byte-for-byte.

| Elapsed time across all syncs in one stream (median ms) | Every 1 MiB | Once at 16 MiB |
| --- | ---: | ---: |
| Application time inside `fsync` | 326.2 | 173.6 |
| Content dependency batch | 188.8 | 144.8 |
| ↳ Record staging | 54.6 | 65.5 |
| ↳ Positioned batch append | 5.3 | 5.3 |
| ↳ Content batch barrier | 79.7 | 32.0 |
| ↳ Post-barrier range load and decode | 30.0 | 23.7 |
| ↳ Payload and receipt verification after load | 2.2 | 3.0 |
| Combined filesystem checkpoint publication | 65.8 | 4.5 |
| ↳ Root selection | 22.0 | 1.5 |
| Other filesystem commit work | 27.3 | 1.3 |
| Final carrier sync | 19.2 | 1.2 |

Indented rows are subsets, not additional costs. The content batch also
includes unlisted planning and tail work. These are elapsed intervals on
the dispatch thread, not CPU profiles or device service time. The separate
untraced OpenZFS bracket remains the performance comparison.

The short interval spent about 105 ms more on checkpoint publication,
other commit work, and final sync together. At 16 MiB, the content batch
took 145 of 174 ms inside `fsync`; the largest timed part was record
staging, not the positioned write. Use the short row to test repeatable
publication work and the long row to test staging and readback costs.
Do not treat a nested interval as removable work: both rows still require
verified content, a selected root, and the final acknowledgement boundary.

Private probe `14e532b8d` on Linux `7.0.0-44-generic`. Trial log SHA-256:
`80b22c3d158816b4087d6d6338765d68ef66ffebe518c9df5b657e667a83fe7f`.

### Try the existing worker lane for receipt digests

Moving only the unkeyed receipt digest to Store workers did not produce
a repeatable end-to-end gain. Six alternating pairs wrote a fresh 16 MiB
stream and synced once. Both arms used the same private build. The worker
arm borrowed the planned payloads in place and used the existing Pool and
host worker limits. All six worker runs prepared 129 digests covering
16,788,020 bytes in 3.7–5.7 ms. The owner still assigned generations and
appended in order. Record digests, the barrier, persisted readback, and
root selection were unchanged.

| Median elapsed time (ms) | Inline | Workers |
| --- | ---: | ---: |
| Inside `fsync` | 177.2 | 170.2 |
| Through final `fsync` | 259.4 | 252.7 |
| Through export | 373.9 | 373.7 |

The worker arm took 2.6% less time through `fsync`, but lost one pair at
that boundary and showed no median gain through export. All twelve runs
reopened the file and guard byte-for-byte. These were clean reopen tests,
not fault or power cuts. Rocq checked that the ordered digest map gives
the inline result for each input; it did not verify Rust or BLAKE3.
Keep the inline path. One digest pass does not justify competing with
readback for workers on small hosts or under concurrent checkpoints.

Private probe `tidefs/tidefs@d0759c520`, Linux `7.0.0-44-generic`, six
logical CPUs. Run log SHA-256:
`06cd64695b4c5224b33f7a40f6d62a434e8b14375a0ab9a90a8018fc571cdf76`.

## Where the owner spends time

Three separate runs instrumented the same 16 MiB workload without syscall
tracing. The file encoder already used bounded workers in every run; the
owner still waited for their result. The Pool's append phase was the most
consistent owner-thread CPU cost: **123–126 ms**. All three runs exported
and reopened the file and guard byte-exact.

| Phase | Median wall time (ms) | Median owner CPU (ms) |
| --- | ---: | ---: |
| Complete-file chunk preparation, including worker join | 27.3 | 0.7 |
| Pool preflight, including payload checksums | 32.3 | 32.0 |
| Pool append, including framing, coalescing and write | 136.5 | 122.7 |
| Batch durability barrier | 47.1 | 2.3 |
| Load and validate the post-barrier record batch | 73.1 | 28.5 |
| Pool payload and receipt checks on the returned records | 4.1 | 4.0 |
| Entire content materialization, including the rows above | 464.2 | 256.0 |
| Application `fsync`, including the later commit | 554.9 | — |
| Application writes before calling `fsync` | 564.3 | — |

The probe sampled a monotonic wall clock and the calling thread's Linux
`schedstat` runtime at phase boundaries. It does not sum worker CPU,
separate kernel time from userspace time, or distinguish queueing from I/O
wait. Readback includes the positioned read, record indexing, and integrity
checks; owner CPU in that phase ranged from 25 to 132 ms. These are medians
over phases, not additive totals or a matched performance comparison. The
instrumented run does not replace the clean OpenZFS comparison.

First isolate immutable frame construction inside the append phase from
coalescing and positioned I/O. If frame construction dominates, test
moving that work to the existing bounded host lane. The owner still
assigns the record identities and placement and decides whether the
result is current. Do not copy the full batch to a second queue or make a
worker hold the Store while hashing. Keep the existing post-barrier read,
exact receipt checks and selection order. A small host needs a bounded
single-worker path; at checkpoint scale, cap outstanding bytes across
owners rather than giving each active stream its own batch-sized scratch.
That targets a measured serial cost without adding a payload write, but
does not address the separate time before the application calls `fsync`.

| Probe artifact | SHA-256 |
| --- | --- |
| Instrumented CLI (same source as above, plus private timing probes) | `09fa4cdbd51c44432a8abff6f79d6a93c9184f0c81b7406d49ed9ad488725d9c` |
| Fixture | `4e17b73f7adc411cc00a8a627389aa8c82c7a4ede3e4a4764bd16dcfe917502d` |
| Three-run log | `c7a835074480db04123db6d48178c8ba2c292b241d4557780d25f7ab56f61ec8` |

## Framing versus copying into the append buffer

Four more instrumented runs split the same append phase at the Store.
Each framed 259 records, coalesced 258 into the contiguous append
buffer, and wrote that buffer in one positioned write. Each exported
and reopened the file and guard byte-exact.

| Work inside append | Owner CPU range (ms) | Median owner CPU (ms) |
| --- | ---: | ---: |
| Build header, footer, and integrity trailer | 38.6–52.0 | 45.3 |
| Reserve and fill the contiguous buffer, including the zero tail | 40.0–129.0 | 54.6 |
| Write the coalesced buffer at its assigned offset | 7.0–7.0 | 7.0 |
| Entire append phase | 145.9–240.8 | 161.3 |

The probe accumulates per-record timings from the same thread's Linux
`schedstat` using an open descriptor. Sampling adds work to this phase;
its whole-phase cost cannot be compared directly with the earlier
coarser probe. The unassigned time includes other Pool and Store work
and instrumentation. The coalescing measurement includes allocation and
page faults as well as copying; it does not isolate a `memcpy` cost.
The positioned-write CPU measurement excludes the later durability
barrier and cold verification. These are diagnostic runs, not a
performance comparison or power-cut qualification.

Do not move framing to another worker as the only change: that would
leave the owner building the full contiguous buffer. First compare a
bounded gather of the same frames and tail with the existing contiguous
append. Keep the payload pinned through submission and terminal
collection, and count descriptors, backing calls, and all retained
bytes. Four slices per frame plus the tail would need 1,033 descriptors
for this batch; the test guest reported an `IOV_MAX` of 1,024. The first
comparison should pack adjacent framing bytes into small buffers and
borrow the payload slices. If that still cannot cover the full batch,
keep the current contiguous append rather than introduce split-window
failure semantics just to avoid a copy. Test that a short or failed
write cannot yield placement evidence. Keep one final tail check, the
existing barrier, exact post-barrier readback, and the same selector.
If the gather costs more than the copy it removes, keep the current
append and look for smaller, measured savings within it.

| Probe artifact | SHA-256 |
| --- | --- |
| Instrumented CLI (same source as above, plus Store phase probes) | `7f9140c8644f75c9a208acb518e57dfa29fd4a181b3b87854a54323e6fc7f325` |
| Fixture | `082486f7755d4af806cc49139726bde7184eeb971a15b4cf80933d9dad5d7f7d` |
| Four-run log | `0563e855e74c9c78ce73326696268b2b89448ddc11b07a0b4cb351be5f8eb864` |

## Replay the exact append with borrowed bodies

Two fresh runs captured the ordinary append range after file `fsync`
and an owner kill. A scratch replay rewrote that range at the same
offset in a disposable copy of each member. Packing the bytes between
the 128 large bodies left **257 descriptors**, below the test guest's
limit of 1,024. Of the 16,880,609 bytes in the write, the replay
borrowed 16,777,216 and copied 103,393, including the small records,
framing, and zero tail. One `pwritev`, followed by `fdatasync` and an
exact readback of that range, reproduced the original bytes. Ordinary
read-only mount of each rewritten copy verified the exact file and guard.

| Scratch replay, eight alternating pairs | Contiguous | Gather |
| --- | ---: | ---: |
| Prepare existing frame bytes, median thread CPU (ms) | 3.434 | 0.385 |
| Positioned write, median thread CPU (ms) | 4.046 | 4.202 |
| Prepare and write, median thread CPU (ms) | 7.231 | 4.594 |

These are warm replay timings. Neither arm constructs frames, runs the
Pool planner, or measures sync or recovery latency. The replay borrows
from an already assembled image; the live path would have to borrow
from the real encoder outputs. The 2.6 ms difference does not explain
the 40–129 ms measured while instrumenting live buffer assembly. It
does not justify changing the mounted append path by itself.

One-short descriptor and byte limits refused in the harness before
any provider call. A real prefix write on the scratch member returned
short, and an injected provider `EIO` returned an error; neither case
retried or ran the success-path barrier. These checks cover the scratch
adapter only. The source Pool had already selected its root before the
replay, so cold reopen proves byte equivalence, not recovery from
selection of a vectored write or from an interrupted gather.

Keep the contiguous path until a live comparison can retain the real
payloads through issue and terminal collection without another copy.
First compare its append cost against sizing or reusing the existing
contiguous buffer under the same memory cap. If gather still pays, test
the real tail, readback, and selector path with short I/O and an owner
cut before selection. Do not retry through the contiguous path once
the gather has issued.

| Replay artifact | SHA-256 |
| --- | --- |
| Fixture | `93344cfc04b951351694fbdb9c249cc1841f48f91b84468caec14b326f68c359` |
| Two-cut and replay log | `8861a0fddd6f09e168affc1282b98c692445a1366999e2317b06e30fb07b65a6` |

## Lend the empty append allocation

A private Store probe reduced the two buffers' combined retained
capacity from **50,528,225 to 33,647,616 bytes** on the first 16 MiB
streaming batch after import. The existing append had already allocated
33,647,616 bytes for 16,880,609 encoded bytes and tail. The control
allocated a separate destination for the read. The candidate instead
lent the cleared append allocation, filled it with a fresh positioned
read, and returned it after clearing the readback index. This measures
buffer capacity, not process RSS or other live inputs.

| Eight alternating clean runs, four per arm | Separate buffers | Borrowed allocation |
| --- | ---: | ---: |
| Load, index and check readback, median owner CPU (ms) | 27.5 | 11.8 |
| Load, index and check readback, median wall time (ms) | 79.6 | 51.8 |
| Application `fsync`, median wall time (ms) | 600.1 | 629.5 |
| Complete through `fsync`, median wall time (s) | 2.018 | 1.804 |

Both arms used the same instrumented executable and fresh file-backed
members. All eight clean runs reopened with the exact file and guard.
One additional run per arm killed the owner after `fsync`, before
descriptor close. Both cold read-only mounts recovered the exact file
and guard. Each trace showed one positioned append and a fresh
positioned read of the same 16,880,609-byte range after member
`fdatasync`. The first cut pass stopped in the trace parser when the
owner died in a read; the separate cut pass excluded that unfinished
call from completed I/O counts and verified the result. These were
owner cuts, not guest or power cuts. Variation exceeded the 5% timing
gate; neither the local readback difference nor the end-to-end medians
establish a performance acceptance result.

The [allocation handoff model](../../../proofs/local-root/AppendReadbackScratch.v)
keeps the allocation separate from evidence: only a complete append,
matching barrier, and fresh verified read can supply the observation.
Never lend storage that an unfinished append may still use. An error
in the read or validation must discard the observation, not validate
the old bytes. The private probe did not inject those errors or exercise
successive large batches in one import.

Test a busy mount with repeated mixed-size batches and real read faults
before adopting the handoff. It should lower peak and retained memory on
small hosts without letting each busy Pool hold on to its own oversized
buffer at checkpoint scale. The observed append allocation is still
nearly twice the encoded length. Any right-sizing must fit the
already-admitted batch and leave the tail, barrier, checks, and selector
unchanged. No release runtime change or new authority.

| Scratch probe artifact | SHA-256 |
| --- | --- |
| Instrumented CLI | `b026b5aa6083732cccea47a160b796ab7c1d933181dafa0e0d704191df0404a3` |
| Clean comparison log (also retains the first cut parser stop) | `f627cfbca4378909880a82dd6998f6381f92c790ce4d4b0f49d57713ce89a9c0` |
| Corrected cut fixture | `41a46ae586acdd379ba22c98771f8b5585bf55a94f091f37e68c8b40fe6c029f` |
| Two-cut log | `ff7df283a7f99e079fb28f85fa06e585e40f7e092763be48b8d211764aee1438` |

## Repeat the loan and fail the read

Six separate file-backed singleton runs used the same private build.
On each mount, one client wrote and synced a 16 MiB file, a 256 KiB
file, then another 16 MiB file. The loan worked for both large
batches in the reuse arm. The small batch allocated a 264,611-byte
read buffer; after the second large batch, the Store retained that
buffer plus its 33,647,616-byte append allocation. The control
retained 50,528,225 bytes across both buffers on the same sequence.

| Allocation path | Fourth batch | Result on cold read-only reopen |
| --- | --- | --- |
| Separate buffers and reuse, one run each | Not written | All previously synced bytes exact |
| Separate buffers and reuse, one run each | Injected read `EIO` | Failed `fsync`; exact predecessor and earlier files |
| Reuse | Read a 4 KiB prefix, then report unexpected EOF | Failed `fsync`; exact predecessor and earlier files |
| Reuse | Read the entire range, then flip one body byte in the read buffer | Failed `fsync`; exact predecessor and earlier files |

The probe injected faults at the Store's post-barrier read or before
its real integrity check, not at the physical device. In each fault
case, `fsync` returned `EIO`. The Store cleared the readback range,
record index, and buffer length before the reply. The loan returned
the large allocation to append scratch. The fixture killed the owner
before descriptor close could retry. Reopen verified the three synced
files, an unchanged guard, and the 37-byte predecessor of the failed
16 MiB overwrite. These are owner cuts after a failed `fsync`, not
device-failure tests, power cuts, or tests of retry on that mount.

The reuse saves one large read allocation but does not bound idle
retention: each Store could still keep a large buffer after one burst.
Test a retention limit with the live batch's existing admission and
the same post-barrier read. Compare many idle Stores after a burst with
repeated checkpoint-sized writes on a busy Store; shrinking after
every batch could turn saved capacity into allocation churn. No runtime
change or timing claim.

| Fault test artifact | SHA-256 |
| --- | --- |
| Instrumented CLI | `94e21f268c21b02b995b59887796af8888ee77cc81a24e30d31358ede510e97d` |
| Fixture | `9cd8802eda3958bd5e5b191753916b8cd8fa0e718f0b8d2eeaa88487ea88e40f` |
| Six-run log | `75ec1b21d2cb506b0c3c65b687b16bd1fd32f5baeb95c585b3fd0fffdd1db168` |

## Release oversized idle scratch

Two arms of the same private build each kept three independent FUSE
Pools mounted on one Linux guest. Each Pool wrote and synced 16 MiB.
One then synced three more 16 MiB files while the other two remained
mounted and idle. Both arms loaned the append allocation to the same
fresh post-barrier read. The release arm dropped empty allocations
over 1 MiB after the readback state was cleared, only with no append
or deferred tail pending.

| Sample on the same host | Retain | Release |
| --- | ---: | ---: |
| Oversized idle append capacity, three Pools | 100,942,848 bytes | 0 bytes |
| Large append allocations rebuilt on the busiest Pool, four batches | 1 | 4 |
| Busy Pool's live append capacity before the loan | 33,647,616 bytes | 19,130,368–33,647,616 bytes |

The capacity total excludes the small buffers and measures neither RSS
nor the peak of overlapping live batches. The release arm still kept
small buffers; the last logged read buffer on its busiest Pool held
65,734 bytes of capacity. The rebuild count follows from the logged
release after each batch and the capacity observed on the next batch;
it is not a count of the allocator's individual growth calls. The
first harness run stopped because it counted later metadata clears as
content batches. The completed run counted large reads separately.

All six read-only reopens verified the exact synced files, unchanged
guards, and empty unused targets. This test did not time the cost of
rebuilding the allocation or run read faults with release enabled.
It supports dropping oversized idle storage when no host budget is
available; it does not qualify an idle cache or a throughput claim.

| Retention test artifact | SHA-256 |
| --- | --- |
| Instrumented CLI | `5c4505fd6cd0faa708171a6bf1a4f0e9573aaf6f44609db58a33241d8f97c384` |
| Fixture | `c56f11a2fe4b8c00e5e32116977e70e49cb5c392b247378a6d86f91310683b66` |
| Two-arm log | `14ec25bad57074952ed38d4f2bf53d063d47937de8acce69da30630d98923e98` |

## Size the buffer from the placement plan

The private build used the plain raw singleton Data plan to reserve the
append buffer once. It took the payload debit from the existing member
credit before and after placement, added the receipt bytes already
priced by the planner, and added one successor header. The generation
extension and the later sync writes did not enter this size. The probe
checked the conversion to `usize` and reserved before the generation
extension. Reservation did not certify an append or affect the later
tail check, barrier, read, and verification.

| 16 MiB content batch | Grow on append and lend | Reserve once and lend |
| --- | ---: | ---: |
| Planned and observed append length | 16,880,609 bytes | 16,880,609 bytes |
| Append allocation before the readback loan | 33,647,616 bytes | 16,880,609 bytes |
| Both allocations after the intervening 256 KiB batch and the second large batch | 33,912,227 bytes | 17,145,220 bytes |

The runner checked the plan against all 16 large readback ranges in
six fresh file-backed singleton runs. The reserved arm reused its
exact allocation on the second large batch. The table measures `Vec`
capacity, not RSS, and does not include unrelated scratch. This trial
did not enable oversized-buffer release, measure allocation latency,
or test failure to reserve memory.

Both clean arms reopened byte-exact. Three fault runs with exact sizing
and one separate-buffer control returned `EIO` from `fsync`, cleared
the readback state, and reopened the exact earlier files and predecessor
after an owner kill. Candidate faults were injected `EIO`, a real 4 KiB
read followed by simulated EOF, and a flipped read-buffer byte rejected
by the normal integrity check. These were not device errors or power
cuts. The historical instrumented path does not qualify the current
installed path, transformed or multi-member placement, or checkpoint
publication. No runtime change or matched timing result.

| Sizing test artifact | SHA-256 |
| --- | --- |
| Instrumented CLI | `951dba9c328fde4ae405d5c60adcaa80cea601c9d6401d44aec16785b2411a16` |
| Fixture | `52d5bb6fe67c927cc8a029b73967a9f5adfc8d3513aedcb104329e5625d9f656` |
| Six-run log | `1250c73fb79d65edbf70ec3e2606ed779b1fa545fb136ea5c0c13927243af433` |

## Check the reservation on the current source

A private CLI built from `tidefs/tidefs@c7c5c66e2` tested the ordinary
mounted Data path on six fresh, 512 MiB file-backed singleton members.
The only source changes were the scratch reservation and diagnostic
hooks in the Pool and Store. Unlike the earlier prototype, this one
left the separate post-barrier readback allocation in place. It did
not exercise combined checkpoint preparation.

| Two runs per arm | `fsync` | Append-buffer capacity | Cold read-only reopen |
| --- | --- | ---: | --- |
| Grow on append | Success | 33,647,616 bytes | Exact new file and guard |
| Reserve from the plan | Success | 16,880,609 bytes | Exact new file and guard |
| Force the reservation to fail | `ENOSPC` | Remained at 0 bytes | Exact predecessor and guard |

Both success arms appended the planned 16,880,609 bytes and left
exactly 128 matching chunk bodies on the member. For the failure arm,
the probe asked `Vec::try_reserve_exact` for an impossible capacity and
returned `StoreError::NoSpace` before reserving placement generations or
starting the append. This exercised the real reservation error path
without putting the host under memory pressure. After the failed
`fsync`, the fixture killed the owner before descriptor close could
retry. The SHA-256 of the entire member image, taken after import and
again after the cut, matched in both runs. No matching new payload
frames appeared, and cold reopen returned the 26-byte predecessor.

This establishes a refusal point with no observed member change. It
does not establish that a failed reservation should become `ENOSPC`
in the product, or that growing the buffer instead would succeed.
Keep the reservation separate from media admission. A release slice
must preserve the admitted operation's semantics, distinguish a
pre-write sizing miss from uncertain I/O, and run the installed
carrier and matched performance gates. No runtime change or timing
claim.

| Current-source test artifact | SHA-256 |
| --- | --- |
| Instrumented CLI | `a558d1af96789e5c221a80cb2128da4e1dbf432f23efddec3267d77420b2fc80` |
| Fixture | `45d034867ad1ff40a1b8490c0870835248a0253196b620d8f56bfc484cee9bd3` |
| Six-run log | `3f5d6ad4ba8c785da6e93bf7aef6f4ce74e6e7f73371834a5976caf4992b2b63` |

## Make the reservation best-effort

The next private candidate treated pre-sizing as a hint for an empty
append buffer on the plain raw singleton Data path. A reservation error
left the buffer untouched and let the existing append allocate as before.
The hint did not issue I/O, change media admission, or report `ENOSPC`.
The [allocation model](../../../proofs/local-root/PlainAppendScratch.v)
checks that the placement debit recovers the payload frame lengths and
that the hint does not advance the frontier or receipt generation.
It does not prove that the fallback allocator can obtain memory under
genuine memory pressure.

The probe forced the optional reservation to fail with a capacity
overflow in two runs. Both completed `fsync` through the usual append.
The fixture then killed the owner before descriptor close. In those
two runs and one cut each on the sizing and control paths, the trace
showed one append of 16,880,609 bytes, a member `fdatasync`, and a fresh
readback of exactly that range. All four cold reopens verified the
file and guard. These are owner cuts, not power cuts.

The clean comparison used the same private CLI for both TideFS arms
and three alternating runs per arm. Each ran the same 128 buffered
128 KiB writes, one file `fsync`, export, and exact read-only reopen
on fresh 512 MiB file-backed members. OpenZFS used the settings in
the clean comparison above. The TideFS build used `tidefs/tidefs@c7c5c66e2`
with the candidate Pool and Store code and a test-only mode switch.

| Clean comparison (median over three runs per arm) | Grow on append | Pre-size | OpenZFS |
| --- | ---: | ---: | ---: |
| Time through file `fsync` (s) | 1.061 | 1.090 | 0.222 |
| Buffered write p95 (ms) | 8.662 | 9.758 | 0.372 |
| `fsync` alone (ms) | 491.0 | 479.5 | 20.9 |
| Time through export (s) | 2.213 | 2.082 | 0.610 |

Variation exceeded 5%. The candidate did not show a reliable
end-to-end improvement over the control and took about 4.9 times as
long as OpenZFS through `fsync`. Keep the release path unchanged. The
earlier capacity reduction remains a reason to consider sizing as
part of a measured memory-budget change, not as a throughput fix.

| Best-effort test artifact | SHA-256 |
| --- | --- |
| Instrumented CLI | `8e88ace16585c758c4aac7c31a2a130a8aaee6114fbeee697c4dc61dd1a571b7` |
| Fixture | `d8dbd93518858e3d6c6521a7c6568daee8bec330d485814fc3e04addb4e82cb5` |
| Clean and cut log | `5a1613f4ae964c072dc7c9eab7136717e3fe85abd4c9ea72212971b7fd53c738` |

## Retry an unselected control append

The raw singleton's ordinary publisher recovers the selected root, but
retrying a byte-identical root payload after reopen appends a new control
pair. This is a Pool diagnostic, not a mounted ingest run.

Use the release `tidefs-local-object-store` test build on Linux
`7.0.0-44-generic`. At each attempt use a newly opened owner. Publish the
same 1,024-byte test payload as the canonical root. On attempts 1 and 2,
use the existing receipt verification fault after the prepare barrier and
before the selector path. Check live mutation fencing, then cold-open
read-only. Complete attempt 3 without the fault. The test checks the
separate member births, remaining append capacity, selected receipt and
exact guard bytes. It does not kill a mounted owner or simulate power loss.

The private test `diagnose_raw_singleton_control_retry_occupancy` passed
on a regular file and two fresh 64 MiB Linux loop members. Both loop
traces agreed. Count calls on the exact member fd between the
`control-retry` begin and end markers; the final explicit `sync_all` and
cold reopen are outside those windows.

| Attempt | Root / receipt birth | Append space consumed | Selected on cold reopen |
| --- | ---: | ---: | --- |
| Initial fault | 9 / 10 | 2,029 bytes | Predecessor |
| Same-byte retry, fault | 12 / 13 | 2,029 bytes | Predecessor |
| Same-byte retry, success | 15 / 16 | 2,029 bytes | Successor |

Each attempt wrote a new generation marker and a single 1,837-byte
prepared prefix including the 96-byte terminator. The first two made no
selector writes. The third wrote the three 80-byte selector slots; those
did not consume append space. Each reopen returned the exact unrelated
guard. This is not a bound for a filesystem closure, a media-stall result,
or evidence that occupied ranges can be reused safely on the next import.

Decoding the 64-byte `TFSPGH1` marker writes in both retained traces
separates generation publication from the prepare. The setup ceiling was
4,096. The three attempts wrote ceilings of 8,192, 12,288, and 16,384,
respectively, even though neither failed attempt selected a successor.
These are reservation ceilings, not the receipt generations or Store
births in the table. The marker cost was already included in the measured
2,029 bytes; do not charge it twice. See
[the recovered ingest contract](../../../docs/design/recovered-ingest-drain.md#bind-receipt-authority-before-acknowledging-the-stream).

| Pinned artifact | Revision or SHA-256 |
| --- | --- |
| Private test source | `tidefs/tidefs@dd5cb011b` |
| Test-only diff against `tidefs/tidefs@fc71fa118` | `e106d8c944a005e7a73876224d66d20222c7281d2a2bd5caa9f6e9b05ce07210` |
| Release test binary | `15fda809b5b6546dfd404f15cdd97bb2008a81ccd722dffd16d8c8a8c7f25a0a` |
| Trace summary | `d2c6049d0e09c4cb2d62970856799df40144c310efc6ec7d7aec5dd8a6eb1219` |
