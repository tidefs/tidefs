# Mounted raw checkpoint transfer retry

Run as root on a disposable Linux QA machine with FUSE, loop devices, and
an empty scratch directory backed by at least 64 MiB of space. Use the
release `tidefsctl` built for that machine; the runner uses Python 3 and a C
compiler. Each invocation creates a new 64 MiB loop member, an ordinary
strict FUSE mount, and a fresh read-only mount after killing the writer.

```sh
python3 validation/mounted-raw-checkpoint-retry/run.py /path/to/tidefsctl /path/to/scratch
python3 validation/mounted-raw-checkpoint-retry/run.py /path/to/tidefsctl /path/to/scratch --short-stage
python3 validation/mounted-raw-checkpoint-retry/run.py /path/to/tidefsctl /path/to/scratch --staged
```

The first run injects EIO instead of a complete read of the **selected**
inventory before staging. The owner must select a successor without
reopening, acknowledge a different write, and recover the exact bytes
and an independent guard after SIGKILL. Run with `--expect-fence` on the
old binary to reproduce the spurious fence.

`--short-stage` waits for an inventory-backed predecessor, then writes
only 64 of the 144 bytes in the successor descriptor. The same owner
must retry the complete handoff, acknowledge another fsync, and recover
exact data and the guard after SIGKILL. This does not retry the first
inventory or a serial seal. Use `--expect-fence --short-stage` on the
old binary to reproduce the mounted fence.

`--staged` instead fails
readback of a **newly staged** inventory, before selecting it. The writer
must refuse another fsync with EIO, leave the prior epoch selected, and
recover the exact acknowledged bytes and guard on cold import.

The interposer runs in the writable import only and targets the fixture's
loop member. This is a process-failure test with controlled transfer faults,
not a VM power-loss test or a test of sustained capacity reuse.

This fault fixture uses an ordinary checkpoint predecessor. `--short-stage`
waits for a full inventory; neither the arm point nor the same-owner retry
witness counts a selected delta as a full checkpoint. A held full inventory
is reported separately and is valid for this userspace fixture. The existing
short-write, retry, fence and cold exact-byte expectations are unchanged.
