# Filesystem accounting can lag the selected EC root

An owner-process cut after root selection but before the separate counter
write left stale usage on a healthy 2+1 Pool. After truncation, the file
reopened empty, but `filesystem get` still reported 128 KiB for both
`space.logical_used` and `space.accounted_physical`. Reservation grants
and releases did not have this problem: recovery uses the reservation
index selected with the Pool root.

## Mounted reproduction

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

## Publication constraint

`commit_space_delta` runs after root selection. It commits the pending
delta in memory, writes the mutable dataset `space_counters` object,
then queues absolute logical and reserved counts in the primary store's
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
