# Existing raw singleton usage row trial

Keep the current tracked writer. A private trial removed most of the
extra Store transactions opened by `SpaceBook`, but did not lower total
owner member syncs in the four-client trace. The three timed pairs showed
mixed results, and OpenZFS remained much faster. No runtime change landed.

## What the candidate changed

Only the final sync of a mounted filesystem on a qualified direct raw
singleton could take the trial path. It first drained the ordinary Store
group as before. With one dirty row already in the manifest, it verified
the prior row, issued the same synchronous raw append, verified the
successor at the exact frontier, and did not open a new group. A new
manifest, a wider layout, or a busy or unverified prefix kept the tracked
path. An uncertain append retained accounting debt, fenced further live
mutation, and returned an error instead of retrying as a tracked write.
The candidate did not change filesystem counter selection.

## Ordinary mounted workload

Both TideFS arms ran the same release binary using foreground Linux FUSE
and a fresh 512 MiB file-backed singleton, without a host provider. Only
the candidate arm enabled the usage-row switch. Each trace wrote and
synced 16 precreated 64 KiB files in total and synced the directory.
Each row compared 1 MiB twice on clean read-only reopen.

| Clients | Arm | Single-prefix checks eligible / total | Dependency-drain anchor `fdatasync` | All timed owner member syncs |
| --- | --- | ---: | ---: | ---: |
| 1 | Tracked writer | 1 / 16 | 15 | 222 |
| 1 | Candidate | 15 / 16 | 1 | 194 |
| 4 | Tracked writer | 1 / 8 | 7 | 114 |
| 4 | Candidate | 8 / 9 | 1 | 115 |

Concurrent commits grouped files differently, so the four-client traces
had different numbers of selections. The result is a causal reduction at
one call site, not a reduction in total work at four clients. The row
itself still issued `fdatasync` in both arms. The cold manifest path and
other tracked mutations can still open a group; the guard remains in
force.

Three interleaved uninstrumented four-client runs per arm and three
OpenZFS 2.2.2 runs used the same workload. All nine reopened with exact
bytes. Guest steal ranged from 33% to 39% (rounded).

| Role | Median MiB/s (min–max) | Median file p95 |
| --- | ---: | ---: |
| Tracked writer | 0.482 (0.468–0.515) | 830 ms |
| Candidate | 0.527 (0.438–0.661) | 685 ms |
| OpenZFS | 6.790 (3.483–9.863) | 54 ms |

Two pairs favored the candidate on both measures; the last pair regressed
on both. This small, noisy sample does not qualify the change.

## Failure and reopen

A separate real FUSE fixture first wrote a 64 KiB file and a 64 KiB guard,
then shrank the file to 8 KiB. It targeted the exact existing-row
`fdatasync` by matching two call-site PCs from the pinned CLI against the
member descriptor. In both failure rows the selector copies already agreed
on the successor. Injecting `EIO` before calling `fdatasync` made `fsync`,
its retry, and close return `EIO`. Killing the owner immediately after a
successful real `fdatasync` left `fsync` without a success reply. The
tracked and candidate controls succeeded before owner loss.

All four rows recovered the exact 8 KiB file prefix and untouched guard,
read twice on read-only and again on writable import. The live controls
and both reopen modes agreed on the CLI values: `space.logical_used`,
`space.accounted_physical`, and `space.used` fell from 131,072 to 73,728
bytes, with zero reservation throughout. Read-only inspection did not
change either selector. The injected `EIO` did not discard dirty pages
from the host cache. These are process tests, not proof of power-loss,
short-write, first-copy, or preselection recovery.

## Reproduction pins

Run `compare.py` in a disposable private Linux mount namespace. Use
`native 1` or `native 4` and `--routing --phase-trace <dir> --sync-stacks`
with `TIDEFS_TEST_TRACE_EXISTING_USAGE_ROW=1` for the diagnostic rows.
Set `TIDEFS_TEST_EXISTING_RAW_USAGE_ROW=1` only for the candidate. Unset
trace options for timings and use `zfs 4` for the reference. The private
failure fixture takes the pinned CLI and a fresh output directory.

| Item | Revision or SHA-256 |
| --- | --- |
| Source base | `88e393415` |
| Trial and compare fixture | `b9736c8dded4da935b08645d647d83e83d2d6965` |
| Abstract qualification/refusal model | `ca4258a50bbde3d0f937e33307a2e88e5e461092` |
| Failure fixture | `831c3df79e7d275b0a1ad5628847a92c22ba776c` |
| CLI | `68409d5677cee7631900e2ee434638c5979b282f64322ce10938dcd937b0d05c` |
| Retained log manifest | `124011646cb5e389274a4a6d39d752c51cac13820b3a959f1d731b8bd82ee94b` |
