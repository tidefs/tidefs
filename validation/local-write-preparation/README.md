# Complete new-file preparation on Linux FUSE

Run the normal release binary first, on a disposable Linux host with FUSE:

```sh
sudo python3 validation/local-write-preparation/run.py /path/to/tidefsctl /var/tmp plain
```

The fixture writes 384 KiB to a new child file and overwrites 4 KiB in the
root. It checks both byte strings after file and directory fsync, export, and
reopen. For the causal check, use a **disposable** source copy of each revision:

```sh
python3 validation/local-write-preparation/instrument.py /path/to/source-copy
# Build tidefsctl from that copy with cargo build --release --locked -p tidefsctl.
sudo python3 validation/local-write-preparation/run.py /path/to/instrumented/tidefsctl /var/tmp overlap
```

Use `serial` with the baseline. Both modes pause on entry to the same
encoder, then start the unrelated root write and fsync. `overlap` requires the
root to finish before the child closes; `serial` requires the root to wait.
Both check exact bytes after reopen. The injected wait is absent from the
normal build. This is not a test of concurrent Pool publication, power-loss
recovery, or throughput.
