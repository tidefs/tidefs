# Bound occupied replay generation searches

The private candidate gives one pass over the selected intent log a shared
budget of 16 extra candidate-generation advances. A clean candidate does
not consume that budget. If the next candidate still conflicts after all
advances are used, writable recovery returns `ReplayIdentitySearchExhausted`.
It neither overwrites an occupied key nor retires the durable intents.
Read-only import still uses the selected predecessor.

The live commit path replays into a private state and extent allocator
candidate. On exhaustion it discards that candidate, fences further mounted
mutation, and prevents rollback from clearing the durable prefix. Earlier
replay generations may have written unselected bodies before a later
conflict; the limit is not a storage cleanup operation. The
[Rocq model](../../../proofs/local-root/ReplayCollisionBudget.v) checks a
finite consecutive search and preservation on refusal. It does not model
I/O, generation arithmetic across groups, or reclaim.

## Disposable Linux checks

Two library tests used two logged writes in different generations. The
first generation could materialize; the second exhausted the budget. The
live commit returned the typed refusal and left both old files visible.
Repeated cold writable recovery refused, and read-only reopens selected
the same root, returned both original files and showed both intents pending.
The live test also checked the exact contents at all 17 occupied keys.

The real CLI tried writable and read-only FUSE imports on fresh 2+1 file
media. An offline fixture committed four bytes, logged nine bytes at 16 GiB,
and seeded occupied parent keys. It checked the selected root, ledger and
pending log separately from mounted range reads.

| Occupied candidates | Writable import | Selected transaction | Pending intents | Logical / accounted physical |
| ---: | --- | ---: | ---: | ---: |
| 16 | Recovered exact sparse data and retired the intent | 23 (from 6) | 0 | 13 / 13 |
| 17 | Both attempts refused before mounting | 6 (unchanged) | 1 | 4 / 4 |

Read-only imports on the refused Pool matched the original bytes. All 17
conflicting objects were still present with their original contents. The
successful run verified the prefix, zero hole near the write, exact far
payload and EOF, and a final read-only import. The seed used the library
intent API, not an ordinary FUSE write. No operator data was touched.

The runtime remains private. The cap bounds extra searches per replay pass,
not work per generation, allocator hydration, or the number of repeated
operator import attempts. No automatic recovery beyond this limit is
qualified; use a separately verified repair policy before any destructive
reclamation of conflicting state. No foreground speedup is claimed.

| Artifact | Revision or SHA-256 |
| --- | --- |
| Runtime and library tests | `d1a233b6d8e4982f92d3a903594e8b4f22b28621` |
| Mounted fixture and runner | `d3b7bd7a51b70e730767d7903afdb1de8eb02abd` |
| CLI binary | `f71382221f392ed58461d7bc89990ca2ac1062145aa83a570601f13d2eeb080e` |
| Library test log | `a280a47c4a80070b06295f1bfdc0e69b67dd1fc6afcbb86a04f2fc3f9917f8c1` |
| Mounted result rows | `51c3f6a51e829dea6b4ea65f6a0581e4f2358253040162bdce6bfa15e7ec37c9` |

The [extent-map follow-up](REPLAY-EXTENT-MAPS.md) narrows the allocator
candidate without changing the collision bound.
