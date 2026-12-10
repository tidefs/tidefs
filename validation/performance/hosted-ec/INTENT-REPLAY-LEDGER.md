# Intent replay and selected filesystem accounting

The [first prototype](SELECTED-LEDGER.md) bound the ledger to the selected
root but failed to update it during intent replay. The private follow-up
uses the same extent overlap classification for ordinary writes and replay.
Each receipted replay write updates the extent map before the next write
measures overlap. Only bytes not already covered by data are charged;
bytes converted from unwritten extents are also removed from reservations.
Cold replay stages those maps with the new ledger. The live fold uses its
existing allocator and does not apply metadata intents a second time.
A truncate that adopts a newer content version changes its allocation only
after validating the version's Pool receipts. The
[Rocq model](../../../proofs/local-root/ReplayRangeAccounting.v) checks the
range arithmetic under overlap, not the storage implementation.

## Linux evidence

| Check | Result |
| --- | --- |
| Cold recovery after process exit with a durable growing write intent | Exact 22 file bytes; selected ledger 22 logical and 22 accounted physical, up from 18 each |
| Existing data, a hole, and an unwritten reservation under overlapping writes | Live fold and cold recovery both select the expected 12 file bytes, 12 logical and 12 accounted physical, and 4 reserved; exact on the second cold reopen |
| Receipted truncate replay, applied twice | Exact 3 file bytes after each application; extent usage and projected counters remain 3 data and 0 reserved |
| Clean FUSE growth, truncate, reserve, and release, each on fresh 2+1 EC media | All four read-only reopens matched exact bytes, allocated blocks and CLI counters |

The first three rows exercise the actual library Pool replay path on disposable
media, not replay initiated by FUSE. The last row exercises ordinary FUSE
operations, not replay. The Linux replay filter returned 47 passed and one
failure. The failing test requests a same-mount retry after the injected
intent retirement error. The owner returns `MutationRequiresReopen`, also
reproduced on the preceding prototype with only a test-producer build fix.
The candidate does not relax that fence. The separate reopen case retires
the already covered intent without republishing the root.

Candidate `390ab1f1d4d7bec4ebfc49bf673bea32de1156da`; Linux CLI SHA-256
`7c38ad50819a0138d16e7da19017abac53684aa891d0268e414939a8c0bea094`.
The runtime remains private. The [mounted follow-up](MOUNTED-INTENT.md)
checks recovery on root and named child datasets. Capacity and quota
enforcement, receive, and the media transition still need qualification.
No new OpenZFS or latency result is claimed here.

| Raw record | SHA-256 |
| --- | --- |
| Candidate replay filter | `4f237b05249800b3f5ded0d639abba9238432daf57ba726040f22cb01c790669` |
| Preceding prototype, same-mount fence | `d3bab63032307dbc9f212e0d3db81b21b4605d3bbe450056f443e9167804f8b8` |
| Current candidate, four mounted controls | `e92b2f1c77c262d4c516e63bae246e7903c2736fe133fb2dad40e0bed19f7e03` |
