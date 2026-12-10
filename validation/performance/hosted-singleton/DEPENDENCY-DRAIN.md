# The hosted FUSE owner can release its guard during the dependency barrier

The private raw singleton build moved the dependency drain's initial
member `fsync` to the existing shared write service. A disjoint ordinary
write on the same mount reached stable media while the barrier was held.
Neither the select operation nor the disjoint write acknowledged early.
Another Pool completed its write and `fsync` through the same provider.

This targets the sync isolated by [the dependency hold](DEPENDENCY-HOLD.md),
not the later [checkpoint record batch](CHECKPOINT-PREPARE.md). It does not
remove a sync or change the media format.

## Ownership and ordering

The owner stages the normal reclaim delta and captures the resulting raw
frontier. One bounded continuation owns the append exclusion and the live
member/import custody. The shared write service receives the member and
import descriptors for a dedicated `fsync` operation. It does not append,
advance the frontier, update reclaim state, or select a root. Only the
owner can accept a terminal success, after checking the exact ticket,
member, span, append cursor, record sequence and predecessor choice.

The owner then runs the existing Store tail, including reclaim acceptance,
intent and commit-anchor work, before building the root for the resulting
frontier. The original file `fsync` still waits for checkpoint preparation,
selector acceptance and the existing final sync. This is limited to the
qualified raw singleton with no selector repair or span transition at
handoff. Other geometries keep the serial barrier. The
[Rocq model](../../../proofs/local-root/HostedDependencyDrain.v) checks the
acceptance predicate and separates a stable member result from completion
of the owner tail. It does not model Linux, raw replay, or media behavior.

## Mounted controls

On disposable Linux, the fixture held the full member `fsync` in a shared
write worker before the syscall. It checked the real selector write offsets
separately. While held, a fresh `O_RDWR` open and the second file's 64 KiB
write reached FUSE. The second body crossed its own member barrier and
readback, but did not publish its receipt or return from WRITE. Both
selector copies were byte-identical to the predecessor. A guard
`O_TRUNC` was refused, and the separate Pool completed its `fsync`.

| Ending | Observed result |
| --- | --- |
| Release | The selector started only after release. Both files completed explicit `fsync`; owner kill followed by a read-only mount recovered their exact bytes and the guard. |
| Owner killed while the member barrier was held | Takeover was refused until the held provider died. Neither new file replayed. The exact predecessor, guard and peer bytes survived. |
| Provider killed while the member barrier was held | The original `fsync` and retry returned `EIO`; a fresh writable open was fenced. No selector write started. The exact predecessor and acknowledged peer bytes survived. |

These are process cuts, not power cuts. They do not show independent
`fsync` acknowledgement or cold read progress during the held barrier.

## Recovery after acceptance and during selection

Three further process cuts used the same mounted workload and both hosted
continuations. The owner-side gate ran after it accepted the exact member
barrier result and before any Store tail work, including anchor installation.
The selector gates stopped the shared write worker at the actual 80-byte
copy writes. The fixture read both slots and checked the acknowledged peer
and guard bytes after reopening, without a clean export of the subject Pool.

| Owner killed at | Selector state at the cut | Exact read-only reopen |
| --- | --- | --- |
| Accepted dependency barrier, before Store tail | Both predecessor copies; no selector attempt | Predecessor; A and B both empty |
| Before the first selector write | Both predecessor copies | Predecessor; A and B both empty |
| Before the second selector write | One durable successor copy, one predecessor | Successor; A's complete bytes, B empty |

A's `fsync` and B's WRITE did not reply in any row. At the owner gate, B
was waiting in the kernel and never reached FUSE or the member. This is
an intentional owner hold, not a measurement of how long the Store tail
normally runs. At both selector holds, B reached FUSE and its body was
stable and read back, but its receipt did not publish. Takeover was
refused until the provider holding selector custody died. At the owner
gate there was no outstanding delegated write and no need to kill the
provider to reopen. The peer Pool wrote and completed `fsync` in all three
rows. The single-copy recovery result does not mean one copy is sufficient
to acknowledge a successful live `fsync`.

The first owner-gate run did not arm its separate marker. That run did not
reach the intended cut and is excluded; the rerun armed the marker and
verified all three cuts on the same binaries.

## Matched performance

Both TideFS roles used the same binary and enabled clean `FLUSH` and the
later checkpoint prepare continuation. Only the dependency drain handoff
differed. The four clients each used ordinary open, 64 KiB write, full
file `fsync` and close on the sixteen precreated files. All timed runs
reopened read-only and compared 1 MiB twice. The reference was OpenZFS
2.2.2 on the same disposable guest and workload.

| Role | Exact runs | Median MiB/s | Median file p95 |
| --- | ---: | ---: | ---: |
| Dependency drain on | 3/3 | 0.216 | 1,736 ms |
| Dependency drain off | 3/3 | 0.199 | 2,226 ms |
| OpenZFS | 3/3 | 12.903 | 26 ms |

Two separate diagnostic rows also reopened exactly. With handoff on,
eight queued drains matched eight actual provider `fsync` calls, and no
owner `fsync` remained at the original call site. With it off, nine
selections still made nine `fsync` calls at that owner site and no provider
`fsync`. This establishes where the barrier ran, not a reduction in syncs
per selection. The uninstrumented timing ranges overlapped and guest
steal was 33–39%. The OpenZFS gate remains open; no runtime landed.

### Remaining owner syncs

In the existing handoff-on diagnostic row, the owner spent 1,852 ms in
observed sync syscall windows during a 4,559 ms durable-write interval.
The row included the following disjoint groups, classified by their
nearest matching named phase in the owner stacks:

| Owner phase | Syncs | Wall time in syncs |
| --- | ---: | ---: |
| Filesystem commit tail | 31 | 526 ms |
| Final inode sync | 40 | 429 ms |
| Prepublication batches | 16 | 407 ms |
| Store tail after dependency barrier | 16 | 202 ms |
| Other or unclassified | 40 | 287 ms |

The provider had 664 ms of sync windows, which can overlap the owner
windows. These are one instrumented row's syscall windows, not CPU time
or a prediction of savings. They point to the filesystem commit and final
inode sync tails as the next places to isolate causally. They do not show
that either tail is redundant.

## Reproduction pins

Run `validation/host-foreground-io/run.py` at the hold fixture with the
pinned CLI and provider in the private `/run/tidefs` namespace. The three
scenarios are `detached-file-mounted-selector-drain-release`,
`detached-file-mounted-selector-drain-cut`, and
`detached-file-mounted-selector-drain-provider-loss`. For the bracket use
`compare.py` at the pinned revision with `selector 4 --clean-flush`,
`TIDEFS_TEST_DEFER_CHECKPOINT_PREPARE=1` in both roles, and
`TIDEFS_TEST_DEFER_DEPENDENCY_DRAIN=1` only in the enabled role. Use
`zfs 4` for the reference. The two diagnostic rows add `--routing`,
`--phase-trace <new-directory>`, and `--sync-stacks`.

| Pinned evidence | Revision or SHA-256 |
| --- | --- |
| Private runtime | `cb971de25411fe09ddee6f48acab2ae52871d9b8` |
| Hold fixture | `7a216d350b15a15ca2e99b825fead81b721f6dd3` |
| Matched workload | `5a8efad84` |
| CLI | `0611ba4a193544a62499f68ddc2f596533655b41104035078f08c54c54ecdf98` |
| Provider | `11b5c68e02778c43b04a31f79cfd26f875c8e92a8edff4270c9c7820564ab1ec` |
| Retained log manifest | `d7b85c88d77076b8624328ab915e3e10ee7a82992e185ab59ec8fd2ffd132169` |

For the three additional cuts, use scenarios
`detached-file-mounted-selector-drain-accepted-cut`,
`detached-file-mounted-selector-drain-first-cut`, and
`detached-file-mounted-selector-drain-second-cut` instead. These pins add
a private owner-side test gate, not a runtime change on `master`.

| Pinned follow-up evidence | Revision or SHA-256 |
| --- | --- |
| Private runtime with test gate | `a41b7a698b6bf381cfc791f5b3ba189b172927ba` |
| Cut fixture | `e5fb31b9c13a3721ba665ad94d6a28e58bf70f96` |
| CLI | `9ad123aa4778a6d56f7cf8580020dbe5b9350465a732fd5a81621e6d0ce7106f` |
| Provider | `5bf5b4300611f0976fa2b1f0f3d758da5085ca97533bd02907edf1ec8905e3ca` |
| Retained cut log manifest | `dec6faaa7c56da794328610296d1090750710d13706d4503df0f5ed6910ab563` |
