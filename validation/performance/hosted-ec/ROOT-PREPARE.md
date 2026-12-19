# Canonical root prepare on mounted raw 2+1

Keep the current writer. Combining each member's canonical root shard
and prepared receipt into one append removed sync calls in a traced
pair, but did not deliver a repeatable gain in untraced FUSE runs.

The candidate reused the existing Store batch writer for a bounded
replacement on all three original direct members. It retained Store
transaction tracking, pending reclaim, the strict roster barrier, exact
shard and receipt readback, and the same selector protocol. It kept the
ordinary path for genesis and ineligible spans. No on-disk change was
proposed. The private Rocq extension checked that only three verified
prepares authorize selection; it did not refine the Rust or prove I/O.
No process or power-loss cut was run for this candidate.

The TideFS binaries in this trial used our VM's low-memory build options:
`opt-level=0` and `no-prepopulate-passes` for local object store, Pool
runtime, and local filesystem. The stock/candidate pair used identical
flags. These timings do not qualify an optimized TideFS release against
OpenZFS or rule out a gain on an optimized build.

On VM104 (Linux `7.0.0-44-generic`), two series each alternated a
verified build from `4fba7798b4`, that same build with only the candidate
Pool and Store code, and OpenZFS 2.4.1 RAIDZ1. Use the existing
[`compare.py`](compare.py) on fresh 512 MiB members, four clients,
16 x 128 KiB writes plus file and directory `fsync`, and clean export
and read-only reopen. Every run verified both 2 MiB read passes. RAIDZ1
used `ashift=12`, BLAKE3, no compression, standard sync and flushes on.

| Series | Role | Durable write MiB/s (runs) | Median MiB/s | p95 ms (runs) | Median p95 ms |
| --- | --- | --- | ---: | --- | ---: |
| 1 | Control | 10.58 / 10.63 / 10.82 | 10.63 | 47.66 / 48.18 / 47.33 | 47.66 |
| 1 | Candidate | 8.73 / 9.85 / 11.15 | 9.85 | 70.59 / 74.49 / 46.05 | 70.59 |
| 1 | OpenZFS | 234.63 / 271.28 / 248.86 | 248.86 | 2.31 / 1.97 / 2.12 | 2.12 |
| 2 | Control | 6.89 / 10.50 / 10.84 | 10.50 | 104.66 / 48.03 / 46.70 | 48.03 |
| 2 | Candidate | 11.04 / 10.79 / 11.43 | 11.04 | 46.04 / 46.99 / 44.36 | 46.04 |
| 2 | OpenZFS | 277.05 / 251.88 / 279.69 | 277.05 | 1.96 / 2.09 / 1.87 | 1.96 |

A separate writable-owner `strace` pair found 18 serial canonical
prepares in the control and three serial plus 15 bundled in the
candidate (five bundled per member). Counting `fsync` and `fdatasync`
on only the three member descriptors gave 510 and 480 calls over each
owner's lifetime, including startup and export. This identifies the
syscalls removed, not elapsed time saved or physical flushes. The
remaining calls and the noisy timing rule out claiming parity or a
repeatable improvement. No runtime change landed.

| Artifact | SHA-256 |
| --- | --- |
| Control CLI | `d360a44316b16a40460628db0f837110a3bd98d9e42d1d6891ebaf3133968f35` |
| Candidate CLI | `04d8c1e1cf05e456817a0f1f61e654fdac0109adfb182552a3a7406f1f3e837d` |
| Series 1 log | `e6138daddf15aef06c9446344f1681baf87524a5e976786075769f2d3cb35df0` |
| Series 2 log | `ab1f20f673c57c40329f7683ae236cd24a400b24f8c5d99721eacf73f71e973e` |
| Control writable-owner trace | `0e3228d77b1fc9185d34ea7b77c1854f1f305d616e03aed20ab1c6052bf6bebf` |
| Candidate writable-owner trace | `d7f4218e3dcaf95d7d179c9a255031c4be45e355028669cbfcc12fab5b3ef5c6` |
