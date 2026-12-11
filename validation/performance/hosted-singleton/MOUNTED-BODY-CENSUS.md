# Read the selected filesystem body census

A private read-only probe found six exact current chunk placements
across four roots written through ordinary Linux FUSE: the root and a
named filesystem, each with a snapshot named `saved`. The root's live
file and old snapshot had disjoint chunk placements. The named
filesystem and its snapshot shared the same chunks, without aliasing the
root filesystem's same-name snapshot.

The fixture used a disposable 128 MiB raw singleton. It wrote, synced,
snapshotted, rolled back, unmounted, and exported through the real CLI
and mounted files. The probe ran only after the owner exited, and the
whole member image remained byte-identical across the probe. After the
fixture damaged an old-only chunk, the probe refused the whole census.
The ordinary live file still read exactly and the named filesystem's
snapshot still scrubbed clean. The probe did not modify the damaged image.

The separate 64 MiB Linux reopen test verified that a filesystem snapshot
and clone shared one set of protected chunk identities, that the live
overwrite had a distinct set, and that a bookmark did not add a protected
root. A wrong authentication key refused. The clone case used the
filesystem engine, not a mounted clone CLI operation.

## Authority and limit

The probe takes the selected Pool catalog, loads the current authenticated
filesystem state, and matches data-retaining snapshot records to their
exact typed roots and source bytes. It authenticates each transaction
manifest and checks the content layout against current Pool receipts. It
records the placement generation and exact raw payload/receipt identity,
not just the object key. A remaining unmatched retained entry is a
refusal. The proof models coverage of all manifest edges of a complete
root set; it does not prove that the implementation discovers that set.

This is a cold test of existing receipted chunk records. It does not
move a body or enable an allocator. It refuses legacy raw root-slot
history, outstanding filesystem intents, dedup redirects, volumes, and
unsupported composition. It says nothing about an allocation gate with
one selector copy or an in-flight write worker. Do not put this full walk
on the foreground path. Bind the real detached locator to the same
receipt and physical frame, and make its protection survive selector
repair and terminal worker custody before a live owner can reuse bytes.
The [private locator trial](CURRENT-BODY-LOCATOR.md) tests the first link
through ordinary Pool reads; it does not yet feed this census.

| Item | Revision or SHA-256 |
| --- | --- |
| Raw carrier base | `13370dd9e` |
| Private census and mounted fixture | `9af215189c1e3ed1870d83f281d7402ca4b62b97` |
| Rocq census model | `a3e1a0424` |
| Linux CLI | `6b685a2c9934f3c4fe5766a5b87bf554ce6cbe2dab0f07d2a78b6f5cc87badbd` |
| Linux probe | `06f5dc506f6bb4c312f4e58ba47676a0f988a5ce08ed4dc46029bac0c9507f4a` |
| Three retained Linux logs (manifest) | `57f6523af19c26f15b11fe32862d9f3bba7b6303d039ca1096c9f1ef0f2a51bb` |
