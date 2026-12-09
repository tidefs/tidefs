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

Add `--child-sync fsync` or `--child-sync fdatasync` to the `plain`, `serial`,
or `overlap` case to test explicit sync on the open child file. The child
reports the sync reply separately, and the fixture does not let it close
until that reply is checked. In `overlap`, the root must sync before the
held child sync can reply, and both files must still match after reopen.

Add `--sparse` to `serial`, `overlap` or `plain` to write the child file at
offset 160 KiB rather than zero. After reopening, the fixture checks the
zero prefix, the exact nonzero data and the leading hole via `SEEK_HOLE` and
`SEEK_DATA`.

Run `serial --two-extents split` on the baseline and `overlap --two-extents
split` on the candidate. A whole-chunk prefix and a later extent share no
chunk. The root must sync before the held child encoder is released only
on the candidate. Use `--two-extents shared-chunk` with `serial` on the
baseline and `overlap` on the candidate to hold the encoder on the shared
chunk itself. `serial --two-extents partial-separated` checks that a partial
first chunk separated from the second extent by a chunk boundary still uses
the guarded path. Reopen checks both files, including the split case's hole.

Run `ready-serial` on the instrumented baseline and `ready-overlap` on the
instrumented candidate to pause two 384 KiB encodes at once. The baseline's
second encoder holds the owner; on the candidate `pool status` still reports
current counters while both are paused. Release the primary encoder first: its close and
fsync must finish and expose its exact bytes while the other close is still
paused. Release the remaining encoder, then verify every file after reopen.

With `--queue-cut` on the instrumenter, run `siblings-overlap`. Hold two
attached encoders and a third close at its queue entry. The primary still
syncs. Release the second encoder: it publishes and syncs before the first
is released. The third close then gets the freed credit while the first is
still held. Run `siblings-serial` on the one-credit baseline: the second
attached close must wait, but the primary can still sync. Both cases verify
the exact files after reopen.

Use the instrumenter's `--queue-cut` option with `fifo-baseline` and
`fifo-ordered` to pause an older attached close after it drops the Pool
owner. Release the active encoder, then start a newer eligible close on a
different child. The baseline lets it pass; the ordered build keeps the credit
for the older waiter. The primary can still sync its own file before the
waiter resumes. `fifo-ordered` fills both attached slots before queueing
the waiter. Verify every file after reopen.
