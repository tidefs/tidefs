# The final inode member barrier can wait outside the FUSE owner

The private hosted singleton moved only the initial member `fsync` of
its final inode Store sync to the existing shared write lane. While the
worker was held, an ordinary disjoint WRITE on the same mount reached
stable media but did not publish its receipt or reply. The original
`fsync` also did not reply. A peer Pool completed its `fsync` through
the same provider.

This targets the owner stall isolated in [the filesystem tail
trace](FILESYSTEM-TAIL.md), after both selector copies and the filesystem
commit tail. It does not remove any sync, select new accounting, or
change the Store anchor or media format.

## Where the owner resumes

The owner prepares the final Store reclaim delta as before. On the
qualified raw singleton, one continuation holds append exclusion and
captures the exact member, span, raw frontier, selected receipt and Pool
generation. The worker holds the member and import descriptors and calls
`fsync`; it cannot advance the frontier or acknowledge an inode. A
successful result returns to the owner, which checks the continuation
and finishes the existing Store tail, including commit and usage work,
before acknowledging. A lost result fences mutation rather than letting
a clean retry succeed. Other geometries retain the serial path. The
[Rocq model](../../../proofs/local-root/HostedFinalMemberBarrier.v)
checks the live reply rule, not Linux or raw replay.

## Mounted controls

On disposable Linux, the fixture stopped the provider at the actual
member `fsync`, after two matching successor selector copies (generation
+1). While held, a fresh `O_RDWR` and a disjoint 64 KiB WRITE reached
FUSE, the body crossed its own member barrier and readback, and
`O_TRUNC` on the guard was refused. In the same-binary control, with the
handoff disabled and an owner hold before the final Store sync, the
disjoint WRITE did not reach FUSE. Neither held request replied early.

| Ending | Exact read-only reopen |
| --- | --- |
| Release, explicit `fsync` for both files, then kill the owner | Both files and the guard exact. CLI logical and accounted physical usage each 393,216 bytes, zero reservation. |
| Owner killed with the provider held | Takeover refused until the provider died. The selected file and guard were exact; the disjoint file was empty. CLI logical and accounted physical usage each 327,680 bytes, zero reservation. |
| Provider killed while held | The original `fsync` and retry returned `EIO` and a fresh writable open was fenced. The selected file and guard were exact; the disjoint file was empty. CLI logical and accounted physical usage each 327,680 bytes, zero reservation. |

Acknowledged peer bytes reopened exactly in all three rows. These are
process cuts on one raw geometry, not power cuts or evidence for quota,
reservation, or accounting workloads beyond these writes. The initial
fixture omitted the CLI's `--json` flag and failed at the accounting
check; the corrected run repeated all three rows.

## Matched performance

Both TideFS roles used the same binary with clean `FLUSH`, hosted
dependency drain and hosted checkpoint prepare enabled. Only the final
member handoff differed. The workload used four clients and 16
precreated files: ordinary open, 64 KiB WRITE, full `fsync` and close,
followed by directory sync and two exact reads after read-only reopen.
The reference used OpenZFS 2.2.2.

| Role | Exact runs | Median MiB/s | Median file p95 |
| --- | ---: | ---: | ---: |
| Final member handoff on | 3/3 | 0.232 | 1,585 ms |
| Final member handoff off | 3/3 | 0.194 | 2,170 ms |
| OpenZFS | 3/3 | 4.235 | 131 ms |

Two separate diagnostic rows reopened byte-exact. With the handoff on,
nine dependency and nine final barrier submissions matched 18 provider
`fsync` calls. None of the nine initial final-member waits remained on
the owner, but all nine concluding Store `fsync` calls did. With the
handoff off, the eight initial final-member calls ran on the owner,
and the eight provider `fsync` calls were dependency calls. This shows
where the syscall ran, not a reduction in syncs per selection. Untraced
TideFS throughput ranges overlapped and guest steal ranged from 33% to
46% across all roles. The OpenZFS gate remains open and the runtime
remains private.

## Reproduction pins

Run `validation/host-foreground-io/run.py` at the hold fixture with the
pinned CLI and provider in a disposable Linux namespace with a private
`/run/tidefs` tmpfs. The enabled rows are
`detached-file-mounted-selector-drain-host-final-release`,
`detached-file-mounted-selector-drain-host-final-cut` and
`detached-file-mounted-selector-drain-host-final-provider-loss`. The
control is `detached-file-mounted-selector-drain-final-cut`.

For the bracket, use `compare.py` at the workload revision with
`selector 4 --clean-flush`, `TIDEFS_TEST_DEFER_DEPENDENCY_DRAIN=1` and
`TIDEFS_TEST_DEFER_CHECKPOINT_PREPARE=1` in both roles. Enable
`TIDEFS_TEST_DEFER_FINAL_MEMBER_SYNC=1` only in the enabled role. Use
`zfs 4` for the reference. Add `--routing --phase-trace <new-directory>
--sync-stacks` to the separate diagnostic rows.

| Pinned evidence | Revision or SHA-256 |
| --- | --- |
| Private runtime | `fcc5b8f43da503f7272c59381cd0a54efc2a3e07` |
| Hold fixture | `2c6481f50ba71f25458b1da7c63f22ebc554fd5c` |
| Workload and sync trace | `5a8efad84` |
| CLI | `b1e4836566f2202305a9bedd224106c6ab9b36159be591382246c094a2e12217` |
| Provider | `82f8ae0d591a52ba317bb6b7a4776fdcda7f694017f41fc9c6e6d248949fd71f` |
| Retained log manifest | `83966e82f221b71fa108a9916fbcdb637de3ebd5a487805b6acd0a0d78852634` |
