# Extent-map work during Pool intent replay

The private candidate copies only the extent maps named by the selected
live data intents. The copy starts at the live allocator's full identity
floor, not the maximum in its subset. Failure discards the candidate and
its counters. Success replaces only those maps. Data locator allocation
refuses arithmetic overflow instead of wrapping.

Cold replay still scans all authenticated extent rows to find the exclusive
upper bound of DATA and PENDING_DATA locators. It copies and restores only
the maps needed by selected data or file metadata intents, and stages only
changed maps. It does not skip manifest authentication, eliminate the scan,
or remove full allocator hydration when assembling the mounted owner.
The [Rocq model](../../../proofs/local-root/ReplayExtentLocality.v) checks
subset replacement and locator nonoverlap given that floor.

## Linux recovery evidence

A subprocess committed one target and 48 other files, then durably logged
an append to the target and exited. Cold replay kept the 48 maps exactly
unchanged and allocated the new extent at or above the untouched extent
floor. On separate fresh 2+1 file devices the same library seed was recovered
by the real Linux FUSE import. The initial read-only mount saw `base` and
one pending intent. Writable recovery selected transaction 103 instead of
102, retired the intent, and returned `basereplay`. Logical and accounted
physical usage both changed from 388 to 394 bytes. The new locator started
at 389, the exclusive end of the highest untouched locator. All 48 witness
ranges were exact, and the digest of their offsets, locators, lengths and
extent checksums was unchanged across read-only reopens. FUSE did not
originate the data intent.

All 33 allocator tests passed, including a failed subset edit and locator
overflow. The runtime replay filter passed 50 and failed one: the
[existing same-mount retry expectation](INTENT-REPLAY-LEDGER.md) still
conflicts with the reopen fence. The targeted 48-neighbor library test ran
separately and passed. The runtime remains private.

## Ordinary mounted workload bracket

The [same four-client workload](RESULT.md) alternated the preceding and new
TideFS candidates and OpenZFS RAIDZ1, three runs each. All runs verified both
2 MiB passes after read-only reopen. No replay was exercised in this bracket.

| Role | Durable write MiB/s (three runs) | Median MiB/s | Median write p95 ms |
| --- | ---: | ---: | ---: |
| Preceding | 0.240 / 0.236 / 0.276 | 0.240 | 2,620 |
| Extent-map candidate | 0.317 / 0.386 / 0.274 | 0.317 | 2,090 |
| OpenZFS | 12.340 / 3.058 / 4.700 | 4.700 | 244 |

Write CPU steal was 33.8–47.5% and run spread exceeded 5%. The candidate
also had a lower median first-read throughput in this bracket (3.891 vs.
8.718 MiB/s). These timings do not qualify a performance improvement or
regression. Remaining gates include total replay work, quota and capacity,
receive, and the media transition.

| Artifact | Revision or SHA-256 |
| --- | --- |
| Runtime source; replay sweep | `7ca80a7b4c39b685853eb3ac7345175fb847a17b` |
| Targeted tests | `50828683af81455f464cf531e6a884ca03b2a299` |
| Mounted fixture and runner | `725e0cc752967050b805a67c71cfcf76b30c921e` |
| Candidate CLI | `b76094c56a83c18b8140a5497735ad1c6bf0736cbe6e61874c3c2bdb5824cf1a` |
| Mounted record | `7a721bd3494e0e62094af12e02618f45d84e691631d26be7c56de41912251ed4` |
| Ordinary comparison | `e94dea9f3667d93132014214df79462207369268e35c71e5dafbef5a022a3a8b` |

The [payload admission follow-up](INTENT-PAYLOAD-ADMISSION.md) bounds one
source of replay work before it can enter the durable log.
