# Two-grain mounted file drain on raw 2+1

Keep the current one-grain group. Extending the same Pool seal to files
with two grains reduced member sync calls but did not make explicit
`fsync` measurably faster on this workload.

The private candidate grouped complete, already-buffered images whose
committed predecessors were empty. It used the existing 4 MiB group
budget and only widened the limit on a healthy writable direct raw
2+1 roster. Each manifest used its own leaf checksums and placement
receipt generations from the same strict Pool batch. The root and final
barriers were unchanged. Rocq checked the slicing and all-leaves predicate
under the modeled exact seal; it did not refine Rust or prove I/O. No
owner cut or damaged-group test ran on this candidate.

The TideFS binaries in this trial used our VM's low-memory build options:
`opt-level=0` and `no-prepopulate-passes` for local object store, Pool
runtime, and local filesystem. The stock/candidate pair used identical
flags. These timings do not qualify an optimized TideFS release against
OpenZFS or rule out a gain on an optimized build.

## Matched FUSE and RAIDZ1

On VM104 (Linux `7.0.0-44-generic`), use the
[existing comparison](compare.py) with eight precreated empty files,
eight clients, 1 MiB per file, and `TIDEFS_CONTENT_CHUNK_SIZE=524288`.
Each client writes its whole file and waits for the other seven writes
before issuing `fsync`; the main thread syncs the directory after all
clients finish. The timer includes that wait and directory sync. Keep
fresh 512 MiB preallocated members, unchanged OpenZFS 2.4.1 options,
and clean export and read-only reopen. Each trial verified 8 MiB
on each of two passes. The first read did not flush host caches.

Control `4fba7798b4` and the candidate based on `a8284e129b` have identical
build inputs except for the three source files in the candidate. The
first stock-only series (three TideFS and three RAIDZ1 runs) showed 47.14
vs 746.98 MiB/s and 169.40 vs 10.49 ms median run p95. Two more series
alternated the control, candidate and RAIDZ1:

| Series | Role | Durable write MiB/s (runs) | Median MiB/s | p95 ms (runs) | Median p95 ms |
| --- | --- | ---: | ---: | ---: | ---: |
| 1 | Control | 45.59 / 48.35 / 46.95 | 46.95 | 175.24 / 165.24 / 170.19 | 170.19 |
| 1 | Candidate | 45.72 / 47.20 / 49.38 | 47.20 | 174.71 / 169.20 / 161.74 | 169.20 |
| 1 | OpenZFS | 682.51 / 754.39 / 705.10 | 705.10 | 11.36 / 10.35 / 11.24 | 11.24 |
| 2 | Control | 46.71 / 48.15 / 47.20 | 47.20 | 170.93 / 165.94 / 169.18 | 169.18 |
| 2 | Candidate | 46.00 / 46.68 / 46.38 | 46.38 | 173.40 / 171.07 / 172.25 | 172.25 |
| 2 | OpenZFS | 719.40 / 735.73 / 754.29 | 735.73 | 10.89 / 10.68 / 10.38 | 10.68 |

A traced control wrote eight 527,104-byte data-bearing append batches on
each member. The candidate wrote one each of 527,104, 1,581,120 and
2,108,128 bytes per member. The three backing descriptors saw 261 vs
246 `fsync` or `fdatasync` calls over the writable owner's lifetime,
including startup and export. The trace confirms the path was exercised,
not a reduction in physical storage flush latency. No runtime change landed.

| Artifact | SHA-256 |
| --- | --- |
| Control CLI | `d360a44316b16a40460628db0f837110a3bd98d9e42d1d6891ebaf3133968f35` |
| Candidate CLI | `e759e16345483a8ba83c9420ed357fc3cb9602398f1435207e72062d5a65fd10` |
| Stock-only transaction log | `7c0810b4f58db8d4ef27258270b65f30c46aa9bf03c77930ee36da321b209e32` |
| Series 1 log | `57e1f1aedd2d4e9c72c3f7d2bd7332b63ceaf651c38ca2030089b7fb1b866d67` |
| Series 2 log | `27844aab7ec63af42147b23ad28c014418efe6187f2fc6f014bb0182cb8f6843` |
| Control writable-owner trace | `f6f40139b2fb129479813ff2884c37cef081441d252ac33383917dd20af59a2e` |
| Candidate writable-owner trace | `492080e17e9193b266c0d8e0ec6489827921aa4867ed452cb7b30d96ff918d07` |
