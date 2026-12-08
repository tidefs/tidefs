# Mounted repair workers

Run this fixture as root in a disposable Linux guest with `/dev/fuse`,
`findmnt`, Python 3, and a release `tidefsctl`. It creates a mirrored Pool
on two private sparse images. It does not use any existing Pool.

```sh
python3 validation/mounted-repair-workers/run.py /path/to/tidefsctl 2
```

The fixture checks that a clean repair request refuses without starting
workers. It then damages one exact copy of a file chunk and checks that
scrub reports a fault without repairing it. Live repair must use the
clean mirror target, advance the receipt, and reconcile both the live
manifest and the retained snapshot. A read-only reopen verifies the file
bytes and both scrub reports. The test samples the scrub/repair thread
names before and after the request; it does not claim that repair writeback
runs on those workers.

For paired timing, alternate the candidate and an otherwise matching
reference build on the same guest. Pass `0` for the serial reference.
