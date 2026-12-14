# Remote snapshot send confirmation

Run this check on an isolated Linux guest with FUSE, `/dev/full`, and permission
to mount and unmount test filesystems. Build `tidefsctl` with `block-volume` and
`remote-snapshot`. Use `tidefs-storage-node` from the same revision.

```sh
python3 validation/remote-snapshot-receipt/run.py \
  /path/to/tidefsctl /path/to/tidefs-storage-node /path/to/new-artifact-directory
```

The test uses loopback and a disposable key. It sends a VFSSEND2 stream to a
fresh receiver for each case and reopens the received filesystem to verify
the exact file contents. With stdout redirected to `/dev/full`, the sender
must exit 1, report the receiver's acknowledgement on stderr, and still write
the requested local copy. If the local file already exists, the sender must
leave it unchanged and also report the copy error. The source member must be
unchanged in all cases. This test does not qualify network security or recovery
from an interrupted transfer.
