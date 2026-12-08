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
