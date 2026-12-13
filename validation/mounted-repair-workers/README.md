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

## Pool status with one damaged copy

On the installed `c7fbe3dd4` CLI, `pool status` described membership,
not data integrity. In two runs, both members remained present and
`health` stayed `Online` even after `pool scrub` exited 1 with one
unreadable block out of nine. Neither the live text nor the JSON status
showed that finding. Repair later classified `SingleReplicaCorruption`.

To repeat this diagnostic on the two private images, extend the ordinary
run without a cut:

1. After setup export, take text and `--json` status with both `--devices`
   paths. Change the same byte on member 1 as the live damage step. Repeat
   status, restore that byte, sync and verify both original member hashes.
   The offline replies were unchanged: `EXPORTED`, `replicated=2`, `ONLINE`.
2. With the new writable owner, take both formats without device paths
   before damage, after damage and after the failed scrub. Member hashes
   matched across each pair of requests. The live source was `live-owner`.
3. After successful repair and recheck, export and reopen read-only. Both
   runs read back the 1 MiB file and passed Pool and snapshot scrubs.

An initial run stopped on a hash change immediately after live repair.
In the two repeats, member 0 changed between successive hashes both with
and **without** intervening status requests. That interval cannot establish
whether status wrote anything. Check immutability on quiescent images.

SHA-256 of installed CLI, no-request control log and status log:
`a18dc97aceb4e08aec428165e88d896a3eb272feac384d9e827b4b3f580ef031`,
`edf44d8ca7aa83d712b9e82831e787cfa7f52a1fdf9ba3de932b10ec5572f589`,
`b10b3c9ef3ac9bbc24d895e78d668bdb91014c1b9a3aeab2f0010d437a51a30e`.

## One bad volume copy beside a clean file

On the same installed CLI, `pool scrub` exited **0** with three clean
blocks while `volume scrub` exited **1** with a mirror target error.
Both text and JSON agreed. `pool status` reported two present members
and `Online`. This follows the [documented scopes](../../README.md):
the mounted file check does not cover the attached volume.

This separate diagnostic used the [named ublk setup](../local-volume-snapshot-identity/run.py)
on Linux `7.0.0-44-generic`. To repeat on disposable images:

1. Use two fresh 128 MiB file members with `replicated=2`. Sync a 256 KiB
   file through FUSE and a distinct 4 KiB page at offset zero through
   an 8 MiB named volume. Detach, export, import and reattach. Require
   both scrubs to pass before injecting damage.
2. Find the unique page on each image. Flip one bit at byte 611 on the
   first member and sync. Run `pool scrub` then `volume scrub` with the
   disk still attached. Repeat on fresh images with the second member
   damaged and the commands reversed. Both times the damaged image hashes
   stayed unchanged across the checks. Neither command attempted repair.
3. Undo the injected byte change and verify both original image hashes.
   Both scrubs passed again. After another export and import the file,
   page and following zero page matched. This was not a repair test.

Log SHA-256, first and second member faults respectively:
`4703a0991cd6cdd9263c185c1d0c403fc73c634a6b9795e3563b168e6312adf5`,
`544e39f88760db24860868688141c66481bb97431b7e5deccf2775cc79837453`.
