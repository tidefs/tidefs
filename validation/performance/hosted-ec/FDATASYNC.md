# Hosted EC dependency writes for application `fdatasync`

The preceding candidate used the shared host write lane for eligible full
file syncs, but dispatched application `fdatasync` inline. The new
candidate reuses the bounded dependency preparation for an eligible
single data-only ticket. It does not collect other tickets behind that
head into a full-sync batch. The completion still runs the existing
adapter and data-only filesystem sync paths. Neither the provider nor a
prepared dependency can acknowledge the request. The
[Rocq model](../../../proofs/local-root/HostedDataOnlySync.v) checks the
single-ticket and final-acknowledgement predicates.

## Disposable Linux FUSE

The fixture used ordinary `fdatasync` on a fresh buffered file on a
healthy direct 2+1 Pool. The baseline held a member `fdatasync` inside
the Pool owner and blocked an unrelated same-mount read. With two host
write workers, the candidate held that dependency in the provider while
another member reached its barrier, an unrelated same-mount read fetched
both exact data shards, and a separate Pool completed its `fdatasync`.
The held request did not acknowledge early. Both Pools reopened exactly.

An injected dependency error and an owner kill before the held dependency
completed recovered the predecessor, with the peer's acknowledged bytes
intact. The owner-kill test also refused import while the provider still
held custody. A separate interposer fault targeted the final member
`fsync` under `fdatasync_inode` and outside `do_commit_inner`. That
postselection fault returned `EIO` and refused retry until reopen; both
selected successors reopened exactly. The full `fsync` control passed.
These are owner-process cuts, not whole-host power-loss tests.

## Matched mounted comparison

Three alternating runs per role with four clients used one `fdatasync`
per 128 KiB file and a final directory `fsync`. Both 2 MiB passes after
clean writable reopen verified exact bytes. Durable-write medians:

| Role | MiB/s | p95 ms |
| --- | ---: | ---: |
| Baseline | 0.250 | 2,976 |
| Candidate | 0.323 | 1,864 |
| OpenZFS RAIDZ1 | 5.723 | 116 |

Write CPU steal was 32.8–37.2%. This verifies routing and exact recovery,
not a stable throughput gain or OpenZFS parity. The runtime remains
private. Final root publication still runs in the owner, and the test
does not show a second same-Pool writer installing its body during an
outstanding dependency or publishing past it.

| Artifact | Revision or SHA-256 |
| --- | --- |
| Baseline | `c8f33d2623fa497496ae57ccbec931284120504e` |
| Runtime | `a79b9110d2371e54adca4e9a6caa4b980c14a4ca` |
| FUSE fixture | `65b668269758b8e6891d38c551e1b286823212d9` |
| Comparison runner | `e5a65a0540165ddc96bcaae05066bfff5de5f3ba` |
| Candidate CLI | `a84737df53f60fd491af8d41874377573f549b2957f16038c582a6fad2af7d62` |
| Baseline hold | `a815411cfa1682a141ce7db17fa09183da6bf5bf7ed26d24f6358f8448387a0e` |
| Hosted hold | `c3d02f5b3f06c175340f2c1a3d958cb567ea6d1278b77287fb02d76a1ff0b23c` |
| Dependency fault | `a6d9522c7f71303aa6536fd676de0d9e5ff1b50f99ea708732380a71b94f9982` |
| Owner cut | `333c9ce9e7a38b1da16423997a05e23f760356c7ecaa9c489d471b9ece0a8847` |
| Final scoped fault | `7a30d6676eed9cb629ea113ee307f32670dd10ef8e4c0a5cce842c82da4073a3` |
| Matched comparison | `7b09c26e15311bbdf050e9e2204c1698ba196acb4922ba2efba9830aa256d20f` |
