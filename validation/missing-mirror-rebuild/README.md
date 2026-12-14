# Local missing-mirror rebuild across an owner cut

Run in disposable Linux with `/dev/fuse`, mount/unmount permissions, `cc`,
`findmnt`, `fusermount3`, and an installed dynamically linked `tidefsctl`.
The runner creates all members under a new private scratch directory. It does
not accept an existing Pool, member path, or process ID.

```sh
python3 validation/missing-mirror-rebuild/run.py "$cli" "$scratch" blank
python3 validation/missing-mirror-rebuild/run.py "$cli" "$scratch" prefix
```

`blank` stops the owner immediately before its first positioned write to the
candidate and checks that the candidate is still blank. `prefix` stops it
after the fixture's 16th successful candidate `fsync`, during placement receipt
rebuild and before topology publication. The runner observes the stop, kills
the stopped owner, and checks that the command did not acknowledge completion.
The interposer affects only the first recovery owner. It adds no product
failpoint and does not intercept the retry. This is process loss, not a Linux
kernel reset or hardware power cut.

Both rows require exact reads on the fresh recovery-only mount **before**
retry, pending lifecycle evidence for the same candidate, refusal of a
different blank replacement without mutation, and a successful retry using
the same GUID. A normal writable mount must verify the live bytes, extract
exact retained snapshot bytes, pass scrub, and preserve a new write on reopen.
The harness leaves sparse members and logs in the scratch directory.

## Signed FUSE repeat on 333038d3e

Both owner cuts passed with the CLI from the [signed, disconnected receiver](../offline-transfer/README.md#offline-verified-333038d3e)
for `tidefs/tidefs@333038d3e` on host Linux `6.8.0-147-generic`. The first
rebuild did not acknowledge completion. In both cases the recovery-only
mount read the exact live file before retry, refused a different blank
candidate without changing the members, and completed the retry with the
persisted candidate GUID and 58 verified receipts. A writable successor
read the exact live file and retained snapshot, passed scrub, and synced a
new file that matched after export and read-only reimport.

Rocq checked the three `MissingRebuild` models on this revision. They
cover predecessor evidence, read admission, and the scoped recovery
writer. Their results do not establish device persistence or the Linux
carrier behavior observed above. The test stopped the owner process,
not the kernel or physical drives.

| Artifact | SHA-256 |
| --- | --- |
| Blank-candidate cut | `5f8dfb80421d6b8817c6ad57999b5821464a28db2f5dc5c58fb4a77d6bc37848` |
| Receipt-prefix cut | `8c4f69555345b468e791143d2df9bd126332d0638a8e1b22bd28affbbae5026d` |
| Rocq log | `b53f5e9a5fae4875584d1a750dd926c27fd1a79d64d5bff209c400018fc0676e` |
