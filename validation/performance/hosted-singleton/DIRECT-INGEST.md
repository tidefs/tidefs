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
