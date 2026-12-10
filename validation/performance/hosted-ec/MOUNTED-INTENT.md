# Mounted recovery of durable write intents

Linux FUSE mounts of a root filesystem and a named child recovered exact
file data and accounting from the [private replay candidate](INTENT-REPLAY-LEDGER.md).
Each case used a fresh Pool on three 256 MiB regular-file devices with
2+1 erasure coding in a private mount namespace. For the child cases,
a second disposable 2+1 Pool stayed mounted under a separate owner and used
the same host I/O provider. Eight reads of its independent witness file
matched exactly across the three cases. This checks isolation around
recovery, not concurrent throughput or executor capacity sharing.

## Procedure and results

An offline fixture used the filesystem library to commit `base`, reserve
8 bytes beyond EOF, and durably log two overlapping writes. It exited
without running normal filesystem close or publishing the intents in a root.
The real CLI recovered the root through `pool import --foreground` and the
child through `pool mount <pool>/child`. FUSE reads, `st_blocks`, and CLI
counters were checked against an offline view of the authenticated selected
root and pending intent count. This exercises mounted recovery, not an
ordinary FUSE write emitting a data intent.

| Observation | Selected transaction | File bytes | Logical / accounted physical / reserved | Pending intents |
| --- | ---: | --- | --- | ---: |
| Read-only import before any recovery | 6 | `base` | 4 / 4 / 8 | 2 |
| Owner exits after replay materializes the write, before staging the selecting filesystem transaction | 6 | `base` | 4 / 4 / 8 | 2 |
| Owner exits immediately after selecting the new root, before retiring intents | 7 | `baabcde12345` | 12 / 12 / 4 | 2 |
| Writable import completes and a read-only import checks it again | 7 | `baabcde12345` | 12 / 12 / 4 | 0 |

All six runs matched: a clean control and two cuts for each dataset.
Read-only import did not recover or retire intents. After the postselection
cut, writable import retired the already-covered intents **without selecting
another root**. The preselection cut left intent data materialized, not a
staged successor superblock. These were owner-process exits, not power cuts,
and no operator media was touched.

The [Rocq model](../../../proofs/local-root/ReplayRetirement.v) separates the
selection and retirement rules; it assumes ordered generations and does not
model the FUSE or Pool implementation. The instrumented binaries and fixtures
remain private. This result does not qualify bounded work at larger replay
scales, quota/capacity enforcement, receive, or a media transition.

| Artifact | Revision or SHA-256 |
| --- | --- |
| Instrumented CLI source | `27c7c52f51ea8d247c1b9ba90b98d16b9ef3f33e` |
| Instrumented CLI binary | `54940835a3b62dd77881b52eeaad882cdd0e1597e779d0b8e5af44df371cb8ab` |
| Root fixture and runner | `27c7c52f5`, `97df662fa` |
| Child fixture and runner | `aaecd686f329288c9c6d160e8dfa3548fdcbbce2` |
| Root result rows | `029cb2a2c3a15fe6c8a2f5b18d6b8a6365dba96b13149cea8de2317051afcbfc` |
| Child result rows | `9207a35727e8a9578b061e46f08e196997234f948e09d54f2a1559b63db536c5` |

The [sparse replay follow-up](SPARSE-REPLAY.md) checks key admission work
for a small durable write at a high offset.
