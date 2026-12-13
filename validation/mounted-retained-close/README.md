# Retained dirty close trial

This trial changes the error boundary for eligible mounted closes. The
ordinary path stays in force unless the disposable mount owner has
`TIDEFS_QA_RETAIN_DIRTY_CLOSE=1`. Do not deploy the trial.

The trial retains the already-admitted file image and its existing Pool
space claim across FUSE `FLUSH` and `RELEASE`. It does not allocate new
credit, create a durable receipt, or select a root. It targets complete
single-chunk writes to empty, linked files on the root filesystem of a
healthy local raw singleton. Explicit sync still runs the ordinary
preflush and commit. Other operations can trigger materialization before
explicit sync; a close reply does not say whether that has happened.

On disposable SSD-backed Linux, the live reader saw the new bytes after
close. A cut before explicit sync recovered the previously synced empty
file. A cut after file and directory sync recovered the exact new bytes.
In both cases the independently synced guard survived. With the injected
member barrier failure, ordinary close returned `EIO`. Retained close
succeeded, then file sync, its retry, and directory sync returned `EIO`.
The fresh mount recovered the empty target and guard. A first version
that changed only `FLUSH` let the last-handle `RELEASE` issue the failed
barrier after close returned; the final build covers both callbacks.

| Pair | Ordinary through explicit sync | Retained close through explicit sync | Guest flushes, ordinary / retained |
| --- | ---: | ---: | ---: |
| 1 | 11.077 s | 7.237 s | 2,514 / 134 |
| 2 | 10.405 s | 7.062 s | 2,514 / 134 |
| 3 | 10.450 s | 6.879 s | 2,515 / 134 |

All six read-only imports after owner loss verified 2,483 files twice,
including names and attributes. These pairs used the same executable
with the trial off and on. They are not an equal-close-contract speedup,
matched OpenZFS or Ceph comparisons, or power-loss evidence. The trial
has not qualified saturated multi-dataset credit, background error
reporting, mixed namespace mutations, or shutdown under pressure.

## Export without a prior file sync

After a successful retained close, clean writable export persisted the
exact new file and left the Pool labels `EXPORTED`. With a one-shot
member barrier failure on the same dirty image, both `pool export` and
the mounted owner exited unsuccessfully. The failure occurred during
FUSE teardown, and the owner withheld label export. Read-only import
recovered the empty predecessor and the synced guard. Stopping that
read-only owner left the labels `ACTIVE`; a fresh writable owner verified
the same files and could then export cleanly. Both export cases passed
twice on the SSD-backed Linux guest. No changes to the runtime were needed.

## Sync of a different file

A clean guard's `fsync` did not touch the retained file. Syncing a dirty
peer did: the filesystem commits the dirty group after materializing
the requested inode. Without injection, syncing the peer selected both
files. Neither file was explicitly synced again before the owner kill.
With a barrier fault on the retained file, the peer's `fsync` returned
`EIO`. Retrying either file's sync returned `EIO`. Read-only recovery
then returned both empty predecessors and the exact synced guard.
The success and error cases each passed twice in the full rerun.

This test shows that the error can reach an unrelated caller. It does
not establish that an idle process or the original writer will see the
error. Keep the trial off by default. A supported policy must define
which callers can observe a failed group and how the failure stays
observable after the original handle has closed.

## Exhaust the file permit limit

The fixture precreates 2,049 empty files and syncs their directory. It
then writes and closes 2,048 distinct 4 KiB files without explicit sync.
The first file's marker does not appear on the member during that fill.
This reaches the pinned build's 2,048-permit ceiling at 8 MiB of payload,
below its dirty-byte limit. The next write must drain the prior group
before taking a permit.

| Mode | Verified result |
| --- | --- |
| `pressure-before` | An owner kill at the limit recovered all 2,049 empty files and the synced guard. |
| `pressure-drain` | The next write drained the prior group. An owner kill recovered exactly the first 2,048 writes, but not the new unsynced write. |
| `pressure-export` | Writable export after the next write persisted all 2,049 writes. |
| `pressure-error` | A member sync fault in the prior group made the next write return `EIO` without accepting its bytes. Sync retry also returned `EIO`; recovery found all files empty with the synced guard intact. |

Both repetitions of each mode passed. The test covers local permit
pressure, not the dirty-byte ceiling, physical out-of-space, or
cross-dataset credit sharing.

## Create a snapshot of retained data

`snapshot create` drained the retained file before selecting the
snapshot. After killing the owner, a fresh read-only mount returned the
exact target and guard bytes from both the live filesystem and
`snapshot extract`.

With the member barrier fault on the retained file, creation failed
before publishing the snapshot. The retry was refused without direct
device fallback, and the target's `fsync` returned `EIO`. The fresh
read-only mount recovered the empty target and the synced guard, and
`snapshot extract` reported that the snapshot did not exist. Each case
passed twice. The fixture injects the failure in the source drain, not
in the later snapshot publication.

To reproduce, build the trial CLI and the member-error interposer in
`validation/mounted-close-member-write-failure/fail.c`. Use the usual
private mount namespace and dedicated ext4 scratch: run `run.py` with
`CLI SCRATCH FAIL_SO stock-error before-sync after-sync sync-error export export-error peer-sync peer-sync-error`.
Add `pressure-before pressure-drain pressure-export pressure-error` to
run the permit checks. Use `snapshot snapshot-error` for snapshot creation.
For the archive use `../source-tree-slice/compare.py` with the trial CLI
as the stock executable and `--retained-close-pairs --owner-cuts`.

| Item | Revision or SHA-256 |
| --- | --- |
| Runtime source | `tidefs/tidefs@bfa0e4b77` |
| Trial CLI | `94d2a5fc6d5eb991b7786728ee981e0d506b208d1f0d145bad5af368c993755e` |
| Focused Linux owner cuts and error cases | `b01beaeb455e46e3518a411daea7d1bdc92546a0f79abde08699c040eec90dad` |
| Paired archive runs and recovery | `2e86849e6a0f9f7db02a2b756cfee09a4c91c8715aefda0a47aaa9dbf1ab7daa` |
| Rocq assumptions | `f0532d0e8a885018e887fe9f2fc1415078fabe8f12825919a931ee3c625a3996` |
| Linux export cases and close/sync regressions | `f5ac8a35ae57c6679614e8996efb9a8f6032a61ffb673330ec1bcc1367216796` |
| Linux peer sync and full focused regression run | `8dfa94c1b37a1f1a7a215f520c12ab0ba57d0edfdad830ffb6c36cdca7beeef9` |
| Linux permit saturation and full regression | `275a764c947d75ec2256f32872298082a23ab3dd144d9a11e28e6a7a34532ce6` |
| Linux snapshot creation and focused regression | `08475a5b753c1f89a874bffdc6d45f86350df68c4ef689085898bbb984f328a7` |
