# Mounted scrub worker validation

Run this fixture as root in a disposable Linux guest with `/dev/fuse`,
`findmnt`, Python 3, and a release `tidefsctl`. It creates a private file
member and mount under the system temporary directory. Do not use a live Pool.

To check the worker build, run:

```sh
python3 validation/mounted-scrub-workers/run.py /path/to/tidefsctl workers --damage
```

The fixture fsyncs an 8 MiB file and reopens the Pool read-only. It checks
that workers start on the first eligible scrub, marks exactly two physical
chunk payloads, and requires the live CLI to report both chunks in file
order without modifying the member. It restores the bytes and verifies the
file and a subsequent clean scan.

To compare timing with the serial build, omit `--damage` and pass `serial`
with the reference binary or `workers` with the candidate. Alternate the
builds on the same guest. Each invocation checks five full scans and
reports their individual durations and median. This is not a repair or
OpenZFS comparison.

## Verify compressed reads and scrub

With a release binary built with `data-policy`, pass `--codec zstd` or
`--codec lz4`. The fixture verifies that the member contains frames for
that codec, scans through the live owner, then compares the full file,
including a partial last chunk, after cold reopen. In codec mode the
fixture reports thread names but does not check the scrub worker count.
Add `--kill-after-sync` to kill the writer after file and directory fsync
instead of exporting it. Run in a private mount namespace so the test uses
its own `/run/tidefs`. For example:

```sh
sudo unshare --mount --propagation private sh -ec '
  mount -t tmpfs -o mode=0755,size=4m tmpfs /run/tidefs
  exec python3 validation/mounted-scrub-workers/run.py "$1" workers \
    --codec zstd --kill-after-sync
' sh /absolute/path/to/tidefsctl
```

The compressed fixture does not inject codec faults. The separate
`--damage` mode corrupts uncompressed member bytes and checks that scrub
reports the damage without writing back.
