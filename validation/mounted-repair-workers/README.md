# Mounted repair workers

Run this fixture as root in a disposable Linux guest with `/dev/fuse`,
`findmnt`, Python 3, and a release `tidefsctl`. It creates a mirrored Pool
on two private sparse images. It does not use any existing Pool.

```sh
python3 validation/mounted-repair-workers/run.py /path/to/tidefsctl
```

The fixture uses `pool import --foreground`. It exports the setup owner
and imports a fresh writable owner before hashing the member images, so
setup writes cannot race the baseline. It checks that a clean repair
request refuses without starting workers or changing either member. It then
damages one exact copy of a file chunk and checks that scrub detects the fault
without changing either member. Live repair must use the
clean mirror target, advance the receipt, and reconcile both the live
manifest and the retained snapshot. A read-only reopen verifies the file
bytes, the typed nonwriting refusal of repair, and both scrub reports. The test samples the scrub/repair thread
names before and after the request; it does not claim that repair writeback
runs on those workers.

Worker admission is not a condition of the correctness check. To check a
specific execution path, append `2` to require two verification workers or
`0` to require inline verification. For paired timing, alternate the candidate
and an otherwise matching reference build on the same guest.

Run with `--cut-before-receipt` and a C compiler to kill the owner after it
syncs an exact replacement payload, but before writing its placement receipt.
Read-only import must refuse without changing either member. Writable import
must finish recovery without rewriting the clean source or the repaired target.
After export, a fresh read-only import must return the exact live file and
retained snapshot. This is a process cut, not a physical power cut.

To cut while the copies disagree, use `--cut-after-first-receipt-sync`.
The observer stops on the original successful sync of the first ordinary
receipt append; unlike a canonical root receipt, this record has no separate
selector. The fixture checks that exactly one copy advanced before recovery
and that writable import converges both copies on that same generation.

To cut twice, use `--cut-during-recovery`. The first cut leaves one advanced
receipt. The second cuts writable import after the missing copy syncs, before
publishing a mount. At both boundaries, read-only import must refuse without
changing either member. The final writable import must preserve both receipts
and payloads while finishing manifest reconciliation.
