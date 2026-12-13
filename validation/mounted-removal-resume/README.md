# Resume an interrupted mounted device removal

Run this fixture as root in a disposable Linux FUSE guest. It needs Python 3,
a C compiler, and `/dev/fuse`. It creates two private regular-file members.

```sh
python3 validation/mounted-removal-resume/run.py /path/to/tidefsctl
```

The fixture uses `pool import --foreground`, syncs a 5 MiB file, and retains
a snapshot. It kills the disposable
owner after the removal intent sync reaches disk on both members, before
receipt evacuation. The command must not acknowledge removal. Explicit
read-only import and writable import with the wrong root authentication key
must refuse and leave the removal markers intact. Writable import with the
right key must finish removal; the survivor alone must reopen read-only with
exact file bytes and clean Pool and snapshot scrub results.

Pass `--reference /path/to/old/tidefsctl` to confirm that a reference build
refuses writable import on the same pending-removal media before the fixed
build recovers it. This is a process cut, not a power-loss test.

Pass `--retire 0` to retire the primary member. Add `--cut-projection` to
kill the owner after the survivor has synced the exact root usage record
but before it writes the space-accounting manifest. The test checks for both
physical record headers at the cut, then checks the same refusal and recovery
paths. Use `--live` to verify that removal leaves both label copies on each
member unchanged when the root is detached or a second filesystem is mounted.
The live owner can still reclaim storage outside those labels. Removal then
succeeds with only the writable root mounted. Use `--check-label-scan` to run a
separate uninterrupted removal. After export, the label scan must report
the retired member as excluded without publishing its old identity. The
surviving label remains selected, and the scan changes neither image.
Both modes verify the surviving file and snapshot on read-only reopen.
`--chunks 160` uses a 20 MiB file and two 256 MiB members.

To interrupt receipt publication, pass `--cut-receipt`. The fixture waits
for the removal intent to sync on both members, then kills the owner after
a survivor placement receipt append completes its `fdatasync`, before
receipt readback or detach. Use `--retire 0` or `--retire 1` to exercise
each direction.
