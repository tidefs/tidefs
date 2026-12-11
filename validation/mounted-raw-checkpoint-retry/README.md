# Mounted raw checkpoint read retry

Run as root on a disposable Linux QA machine with FUSE, loop devices, and
an empty scratch directory backed by at least 64 MiB of space. Use the
release `tidefsctl` built for that machine; the runner uses Python 3 and a C
compiler. Each invocation creates a new 64 MiB loop member, an ordinary
strict FUSE mount, and a fresh read-only mount after killing the writer.

```sh
python3 validation/mounted-raw-checkpoint-retry/run.py /path/to/tidefsctl /path/to/scratch
python3 validation/mounted-raw-checkpoint-retry/run.py /path/to/tidefsctl /path/to/scratch --staged
```

The first run injects EIO instead of a complete read of the **selected**
inventory before staging. The owner must select a successor without
reopening, acknowledge a different write, and recover the exact bytes
and an independent guard after SIGKILL. Run with `--expect-fence` on the
old binary to reproduce the spurious fence. `--staged` instead fails
readback of a **newly staged** inventory, before selecting it. The writer
must refuse another fsync with EIO, leave the prior epoch selected, and
recover the exact acknowledged bytes and guard on cold import.

The interposer runs in the writable import only and targets the fixture's
loop member. This is a process-failure test with controlled read faults,
not a VM power-loss test or a test of sustained capacity reuse.
