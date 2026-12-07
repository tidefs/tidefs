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
