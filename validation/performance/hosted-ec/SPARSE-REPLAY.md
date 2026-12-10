# Sparse Pool replay key admission

Before publishing a replayed write, TideFS probes deterministic content keys
for conflicting prior state. The preceding implementation probed every chunk
index through the new logical EOF, even where a sparse file had no content.
It also used the mount's current chunk size, while sparse patch publication
uses the predecessor manifest's chunk size.

The private candidate decodes the receipted predecessor once and passes that
same layout to admission and publication. Admission probes the parent and
possible new chunks: patched chunks, materialized inline predecessor chunks,
and existing non-hole chunks that must change length. It may probe a patched
chunk that ultimately stays zero. Publication checks membership in the
admitted set as well as payload identity, and still uses the strict Pool
operation that refuses to overwrite different or ambiguous data. A conflict
still advances the target content generation; no root-selection or format
rule changes in this slice. The [Rocq model](../../../proofs/local-root/SparseReplayAdmission.v)
checks the union of possible emission classes, not the whole replay path.

## Isolated Linux results

A subprocess committed `base` and durably recorded nine new bytes at 16 GiB.
It exited without selecting them. The fixture placed a receiptless object
at the intended far leaf's first target key. Both builds preserved that
object, advanced the target version, and recovered the exact prefix, holes,
payload, logical size, and 13-byte logical and accounted physical ledgers.
Three runs per build alternated order on the same host with 64 KiB chunks.

| Build | Candidate identity probes per run | Probe-loop time (µs) |
| --- | ---: | ---: |
| Preceding `390ab1f1d` | 524,292 | 1,191,939 / 1,073,269 / 1,194,926 |
| Candidate `ecf40dd4f` | 6 | 25 / 48 / 25 |

Timing measures the identity-probe loop only. The six probes cover the
parent, growing short predecessor chunk, and far leaf for each of two
candidate generations. They are not a bound for a dense file or repeated
version conflicts.

A separate test on fresh 2+1 file devices seeded the same intent through the
filesystem library, then used real FUSE import. Read-only import first saw
transaction 6, four bytes of data, and one pending intent. Writable import
selected transaction 7 and retired the log. It and the final read-only
import both showed a file of 17,179,869,193 logical bytes. Exact range reads
verified the prefix, zero hole near the far write, and nine-byte payload;
`st_blocks` was 1 and both accounting counters were 13. This test did not
inject a conflict on the mounted media or originate a data intent via FUSE.

## Ordinary mounted workload bracket

The [same four-client workload](RESULT.md) alternated the preceding and new
TideFS candidates and OpenZFS RAIDZ1, three runs each. All runs verified both
2 MiB passes after read-only reopen. It did not trigger intent replay.

| Role | Durable write MiB/s (three runs) | Median MiB/s | Median write p95 ms |
| --- | ---: | ---: | ---: |
| Preceding | 0.250 / 0.239 / 0.289 | 0.250 | 2,315 |
| Sparse replay candidate | 0.226 / 0.270 / 0.266 | 0.266 | 2,734 |
| OpenZFS | 2.683 / 7.705 / 2.491 | 2.683 | 346 |

Write CPU steal ranged from 32.1% to 36.8%; run variation exceeded 5%.
No foreground performance qualification follows from this bracket.

The runtime remains private. Work to hydrate the allocator, hold and encode
large replay groups, or step across occupied generations is still not fully
bounded. The ledger stack's capacity, quota, receive, and media-transition
gates also remain open.

| Artifact | Revision or SHA-256 |
| --- | --- |
| Uninstrumented candidate | `ecf40dd4f473c4360a2d2903cac09748cd080584` |
| Candidate CLI | `fe194a17f18f86d02c4764fb1249c82b3c6d40577792cca3bfa7d1d3b0c6667e` |
| Mounted fixture and runner | `570107ccd12158f7e7baeeacbd6592df3dff2dc7` |
| Alternating probe rows | `b7b25212f653e8137a7cbdbe13dd5034e07e0d9c07053d47c1b4eb2193d362cc` |
| Mounted sparse result | `9a0462eed2ba5b9a3b517392ffe3fef361a7d521f9588305a607c752829eb3b4` |
| Ordinary comparison | `d8effd833d8e1bada82ca6f7c73ecab70118fceee7f7599a0da677c34217c018` |

The [collision budget follow-up](REPLAY-COLLISION-BUDGET.md) tests the limit
on extra candidate generations; it does not cap total replay work.
