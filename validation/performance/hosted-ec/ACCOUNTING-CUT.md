# Filesystem accounting and the selected root

## Before the selected ledger

An owner-process cut after root selection but before the separate counter
write left stale usage on a healthy 2+1 Pool. After truncation, the file
reopened empty, but `filesystem get` still reported 128 KiB for both
`space.logical_used` and `space.accounted_physical`. Reservation grants
and releases did not have this problem: recovery uses the reservation
index selected with the Pool root.

### Mounted reproduction

On the isolated Linux guest, each case used a fresh mounted 2+1 Pool on
three preallocated 256 MiB files, two host read workers and two host write
workers. Each case had a clean export control and an owner-process exit.
The private binary `501c20ec405e7028a626aa66d54caf723f7a0ef6` exits after
re-reading and verifying the newly selected filesystem commit
(`CommitGroupAfterCommit`), before quota and counter persistence. The
Linux fixture `b07d0aa72fcc09dbfe985a434e20fac8a217a1ff` checks the exit
status and transaction marker, mounts read-only, compares exact file
contents, and reads the public CLI properties. No power-loss semantics
are implied by this owner-process exit.

| Mutation | File length / allocated space, clean and cut (KiB) | Logical / accounted physical, clean (KiB) | Logical / accounted physical, cut (KiB) | Reserved, both (KiB) |
| --- | ---: | ---: | ---: | ---: |
| Write 128 KiB to empty file | 128 / 128 | 128 / 128 | 128 / 0 | 0 |
| Truncate 128 KiB file to zero | 0 / 0 | 0 / 0 | 128 / 128 | 0 |
| Reserve 128 KiB in empty file | 128 / 128 | 0 / 0 | 0 / 0 | 128 |
| Punch out the 128 KiB reservation, retaining file size | 128 / 0 | 0 / 0 | 0 / 0 | 0 |

Allocation here is `st_blocks * 512`. All eight runs compared the exact
expected file bytes. Orphan and snapshot-pinned counters did not change.
`space.accounted_physical` is a dataset ledger counter, not measured Pool
device allocation.

Raw result SHA-256:
`58b44bb1346a3b41b202d51c7a90825a85fb68a64f4279535561d7ddbb5f3e5f`.

### Publication constraint

The old `commit_space_delta` ran after root selection. It committed the pending
delta in memory, wrote the mutable dataset `space_counters` object,
then queued absolute logical and reserved counts in the primary store's
`SpaceBook` for a later sync. This is not the same commit as the
canonical filesystem root. On reopen, `restore_space_accounting` reads
the separate counter row, takes the maximum of its logical count and the
`SpaceBook` count, and replaces the reserved count from the selected
Pool root. Neither independent row is tied to the selected filesystem
transaction. Moving the same mutable write earlier could let a
predecessor reopen with the successor's usage. Taking a maximum cannot
distinguish a valid decrement from a stale row. Logical and reserved
usage also feed dataset capacity, so usage is not only a reporting
concern; this fixture did not measure a specific admission failure.

Bind the checked accounting snapshot to the authenticated filesystem
transaction, preferably inside its already required authenticated
metadata rather than as another mutable object followed by another
barrier. Compute it before selecting a root, with the same checked
arithmetic as the live delta application, then install that exact
snapshot in memory after selection. The existing saturating projection
serves pending admission queries and does not apply the physical counter
delta; it is not suitable for this purpose. Keep the reservation index
under the same Pool selector and require equality between the snapshot's
reserved count and that index. The latest `SpaceBook` row must not
override root-bound counters. Decide separately which other `SpaceBook`
consumers still need a derivative update.

A selected root that requires this ledger must refuse absent or invalid
evidence. Before choosing the encoding, inventory every producer,
reader and repair consumer, including intent replay (which currently
restores counters before replay but does not update the ledger directly),
receive, named attachment, and writable recovery. Apply the repository's
[unreleased authority rules](../../../docs/UNRELEASED_AUTHORITY_POLICY.md):
regenerate disposable media, do not add a format version or an automatic
fallback, and identify any named operator data and an approved transition
before proposing a cutover. The
[Rocq model](../../../proofs/local-root/SelectedFilesystemAccounting.v)
shows why stale rows overcharge a selected shrink and why only the
selected ledger can authorize the proposed recovery branch. It does not
model the format, authentication algorithm, or delta calculation.

Require exact file bytes, logical/accounted physical counts, reserved
counts and capacity admission after both predecessor and successor
cuts. Include growth, shrink, reserve/consume/release, replay, and a
named sibling. Reject a selected root missing its required snapshot;
never combine root and ledger from different generations. Only then
measure the eliminated write and its impact on matched durable `fsync`.

## Confirmation on the default singleton mount

The filesystem transaction superblock now carries the checked usage counters.
Mounted recovery, capacity projection, snapshot rollback and receive use that
selected ledger. The reserved count must also match the reservation index
selected by the Pool. The filesystem no longer writes an independent usage
object after selecting its root. The Store's own accounting API is unchanged.
The new frame rejects superblocks without the required counters. Use fresh
disposable media with this prerelease format; keep the prior binary for any
existing development Pool. No in-place conversion or fallback was tested or
added.

On installed Linux FUSE, QA-only process exits bracketed the actual selection
and verified typed readback of growth and shrink by 128 KiB. Both binary
variants used fresh 1 GiB single-member images. The old binary repeated the
stale usage from the EC reproduction. The candidate matched the predecessor
before selection and the successor after selection; two fresh mounted passes
checked names, sizes, allocation, bytes and CLI counters. The selected growth
reported `(131072, 131072, 0)` and the selected shrink `(0, 0, 0)` in bytes
(logical, accounted physical, reserved). Separate named-dataset tests checked
all three cut/control cases for reservation, consumption and release. The
child followed the selected root; the parent's 4 KiB file and usage were
unchanged. These exits happened before the operation returned, not after an
acknowledgement.

A separate uninstrumented mounted snapshot regression used the pinned pair
`tidefs@589e1f7c` and `tidefs@60b724aa`. After a 1 MiB file with 4 KiB of data
and the rest reserved was snapshotted, the quota changed from 4 MiB to 2 MiB.
Truncation and rollback restored the snapshot bytes and the 1,044,480-byte
reservation. The control reported zero accounted physical bytes and accepted
an additional 2 MiB reservation despite the CLI's 2 MiB quota. The candidate
reported 4,096 accounted physical bytes and returned `EDQUOT` for that same
request. A 4 KiB write into the existing reservation succeeded. After file
and directory `fsync`, an immediate owner kill and a fresh read-only mount,
both passes verified the exact 1 MiB file, 8,192 bytes of data, 1,040,384 bytes
reserved and the current 2 MiB quota.

The [selection model](../../../proofs/local-root/SelectedFilesystemAccounting.v)
and the [replay model](../../../proofs/local-root/AcknowledgedIntentAccounting.v)
check the modeled invariants, not the on-disk implementation. Filesystem tests
exercise required framing, stale and invalid selected evidence, capacity and
reservation reconciliation, live preselection failure/retry and cold replay.
Replay accounts authenticated acknowledged edits without applying today's quota
as if they were new writes. Ordinary writes still enforce quota. The existing
engine intent admission policy is not changed by this patch. Replication tests
cover incremental send/receive and exact reopen separately from the FUSE cuts.

Two interleaved brackets used the same first 1,024 Linux 7.0 source files on
fresh sparse 12 GiB single-member images on Linux/ext4. All twelve untraced
runs used the installed default FUSE binary, acknowledged 1,024 file and 40
directory syncs, then killed the owner by pidfd. A fresh mount read exact
names, attributes, symlink target and 6,195,882 bytes on both passes for all
1,064 entries. This tests owner loss, not power loss or a new kernel.

| Pair | Control / candidate median pre-cut time (s) | Control / candidate median file-fsync p95 (ms) |
| --- | ---: | ---: |
| `tidefs@7f81c291` / `tidefs@8f203236` | 42.45 / 42.75 | 55.02 / 63.41 |
| `tidefs@589e1f7c` / `tidefs@60b724aa` | 48.50 / 45.70 | 68.39 / 61.78 |

The timing direction changed across pairs. This is a recovery and admission
fix, not evidence of a repeatable speedup, whole-archive usability, or parity
with OpenZFS. The installed confirmation above is for the default singleton;
it does not rerun the historical EC worker comparison.

On the same second pair, a separate syscall trace isolated the postselection
reclaim drain. Both binaries completed 837 member `fsync` calls in that full
Store sync path. The candidate had no `fdatasync` under that span, versus
2,513 on the control, 837 of them inside Store usage persistence. Both traced
runs recovered the exact source prefix. The trace counts syscalls, not
physical flushes; it is not a timing sample.

In a separate mounted fault test, a single injected `EIO` at a full
`fsync` on the exact member reached the file `fsync` caller. After immediate
owner kill and fresh mount, both passes recovered the previously acknowledged
file and its 4,096 bytes. The cut did not qualify the failed write as durable.

| Evidence | SHA-256 |
| --- | --- |
| Paired pre/post selection and clean controls | `86f01513365a971e113cc23bdfa5f64e6a47e58210f20ce54b4365810c846b9c` |
| Named-dataset reservation cuts and clean controls | `265a5a531825a48d575114214cfb37029e55c905ff2859cf4bed9fea4eacd298` |
| Snapshot rollback and quota control | `69752bb0c570b5e5f3e08c8e2f8ed085901d670985811dda1e1a1d3121461264` |
| Snapshot rollback, spending and fresh reopen | `b314c35d90946362029792a0ed8eb9a6827a7ac01c69b1e44a0eb00385409c75` |
| First untraced bracket | `fe8619db9d85c2a5712d4cdf440aa9fe8f9c07985626ab1afd916d5f8339743a` |
| Second untraced bracket | `a6b67da3d9e3fdedaa4f4258f6c83608568126aa8268b4ee5a8517910470b5b6` |
| Attributed syscall trace pair | `199640aad89c774071c9022837552d64f02ddfa9215a1bf33a1eb39c6c522b51` |
| Full member barrier refusal and reopen | `98bdb8b6ee9bb13d82b676504054eca3f61071396e6f494d770a2db643df7478` |
