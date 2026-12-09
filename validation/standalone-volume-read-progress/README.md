# Standalone named-volume read progress

Run this fixture as root in a disposable Linux 7.0 or newer guest with
`/dev/ublk-control`, a C compiler, Python 3, and a block-enabled `tidefsctl`.
The scratch directory must be private and on an ordinary local filesystem.
The fixture creates and removes only its own file member and ublk devices.

```sh
python3 validation/standalone-volume-read-progress/run.py \
  /path/to/tidefsctl /var/tmp
```

The fixture creates two named volumes under one standalone Pool owner and
writes a distinct 64 KiB allocation to each. After a clean stop, a test-only
interposer holds the first payload-sized member read for a 4 KiB `O_DIRECT`
request on the primary volume. A 4 KiB direct read is then issued on the
sibling volume through its separately opened Linux device.

The baseline prints `standalone sibling read waited behind the Pool owner`.
A candidate that releases the shared Pool runtime after selecting and pinning
the authenticated payload must instead run with `--require-overlap` and print
`standalone sibling read completed during held payload`. Both reads must
return exact bytes, both attachments must stop cleanly, and a fresh reopen
must verify both complete 64 KiB allocations.

This checks sibling progress during one verified member read. It does not
measure throughput or latency, retain data across requests, change mapping or
digest checks, cover writes during the held read, or exercise mounted and
clustered carriers.
