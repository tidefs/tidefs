# Resume an interrupted mounted device removal

Run this fixture as root in a disposable Linux FUSE guest. It needs Python 3,
a C compiler, and `/dev/fuse`. It creates two private regular-file members.

```sh
python3 validation/mounted-removal-resume/run.py /path/to/tidefsctl
```

The fixture syncs a 5 MiB file and retains a snapshot. It kills the disposable
owner after the removal intent sync reaches disk on both members, before
receipt evacuation. The command must not acknowledge removal. Explicit
read-only mount and writable mount with the wrong root authentication key
must refuse and leave the removal markers intact. Writable mount with the
right key must finish removal; the survivor alone must reopen read-only with
exact file bytes and clean Pool and snapshot scrub results.

Pass `--reference /path/to/old/tidefsctl` to confirm that the old build
refuses ordinary mount on the same pending-removal media before the fixed
build recovers it. This is a process cut, not a power-loss test.
