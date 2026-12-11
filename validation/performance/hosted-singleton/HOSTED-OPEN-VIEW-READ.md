# Shared host reads from a mounted open view

A private Linux trial sent ordinary mounted reads to a host read service
shared by distinct Pool owners. It proved progress in both directions
while the opposite lane was blocked and concurrent reads on one mount.
It was slower than native TideFS in the matched read workload, so the
runtime stays private.

## What ran

A buffered `pread()` on a read-only handle in a writable, no-atime FUSE
mount used the existing open view of a clean file. The trial qualifies a
128 KiB request with one plain content chunk on the direct raw
singleton. The owner pins the raw generation and selects the exact
manifest and receipt. The host worker reads the bounded body and receipt
frames on the read lane; it does not select data or grant reply authority.
The adapter collects the terminal result, verifies the frames, receipt
and filesystem chunk, then checks the exact open view and handle before
replying. Neither mount starts its own host-I/O workers. The existing
native path remains for unqualified requests. This does not qualify
production worker admission, native fallbacks, other layouts, clustered
mounts, or read-only imports for hosted reads.

## Mounted progress and lifetime

- With one worker per lane and Pool A's write worker held inside the
  member operation, reads from both A and B reached their member frames
  on the shared read lane and completed. B's write could not reach its
  member until A was released. Reversing the hold let both writes and
  their `fsync()` calls complete while B's read waited for the sole read
  worker. Two distinct Pool owner processes used the same host service.
  Both pairs of files and both guards reopened byte-exact.
- With two read workers, a second ordinary read on the same mount
  reached its member and returned exact bytes while the first was held.
  The daemon completed a truncate on the first file before the worker
  was released. The original FUSE `READ` reply then carried `ESTALE`,
  not bytes from the withdrawn view. The kernel could return EOF to the
  application after the truncate. Read-only reopen verified the empty
  file, the unchanged second file and guard, and the unchanged member.
- When the mount was stopped with a read still held, the owner exited in
  0.519 s and withheld label export. A replacement owner could not import
  while the host worker held the delegated import description. After
  worker exit, cold reopen recovered the exact file and guard.

The Rocq model separates release of a physical pin from reply authority.
It does not prove Linux socket semantics or the Rust implementation.

## Matched measurement

The same TideFS binary timed 16 ordinary 128 KiB first reads on a fresh
writable import of a disposable 512 MiB file-backed singleton, with the
route off or on. The OpenZFS 2.2.2 control used the same file workload,
128 KiB records and no atime. Three untraced runs per arm and client
count were interleaved. All 18 timing runs and four separate traces
verified the full 2 MiB set and verified it again on read-only reopen.
The hosted traces positively matched all 16 payload reads in each arm
at the worker; native traces recorded none. Import does not imply a
cold host page cache.

| Clients | Mode | Median MiB/s | Median file p95 |
| ---: | --- | ---: | ---: |
| 1 | Native TideFS | 79.238 | 10.50 ms |
| 1 | Hosted TideFS | 37.585 | 22.82 ms |
| 1 | OpenZFS | 264.712 | 0.73 ms |
| 2 | Native TideFS | 140.863 | 2.47 ms |
| 2 | Hosted TideFS | 86.866 | 9.44 ms |
| 2 | OpenZFS | 428.611 | 0.86 ms |

Before selecting a read transport for production, attribute the added
latency to admission reads, the worker and socket handoff, output
copying, verification, or FUSE wake and reply. The hold proves useful
progress under contention; it does not explain the unheld regression.
Next comparisons should measure those stages separately and retain the
same stale-view and shutdown tests. Independent same-mount write worker
execution, ordinary wide read admission and the full runtime goals
remain open.

| Item | Revision or SHA-256 |
| --- | --- |
| Private runtime | `54a3772a08e6ca9404eaf192dcb9c0e0a3ce7f8d` |
| Opposite-lane hold fixture | `98fe5c4840fbfc8dcbe3b4cb3356f7d86dd1e1e2` |
| Withdrawn-view hold fixture | `ee1f0565cd8796d7a688a2f84fdaef32a4ed5e50` |
| Nonterminal shutdown fixture | `7deaccd8bed087b1b93b121093ee373f27aeec28` |
| Read comparison fixture | `2e50e3dc534bccdd263c8c484f9d1fb3c8de8a45` |
| Linux `tidefsctl` | `d095c90e6d250bffed7d6a6623d53ec95aad89113222e22deb20d1ba1914a0c0` |
| Linux `tidefs-host-io` | `e82cddb012a37ed40c97a2f9375de26912302ca682e68e523c25d5ca034fda68` |
| Retained log and trace manifest | `12eccb21c0031694f5693612edf3e7c06c0021163ea734b08ae7df36ea40bc95` |
