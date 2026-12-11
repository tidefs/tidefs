# Standalone named-volume read progress

Run this fixture as root in a disposable Linux 7.0 or newer guest with
`/dev/ublk-control`, a C compiler, Python 3, and a block-enabled `tidefsctl`.
The scratch directory must be private and on an ordinary local filesystem.
The fixture creates and removes only its own loop member and ublk devices.

```sh
python3 validation/standalone-volume-read-progress/run.py \
  /path/to/tidefsctl /var/tmp --primary-blocks 8 --require-overlap
```

The fixture creates two named volumes under one standalone Pool owner and
writes a distinct 64 KiB allocation to each. After a clean stop, a test-only
interposer holds the first payload-sized member read for a 32 KiB `O_DIRECT`
request on the primary volume. A 4 KiB direct read is then issued on the
sibling volume through its separately opened Linux device. To check the
single-block path, omit `--primary-blocks 8` and keep `--require-overlap`.

An implementation that releases the shared Pool mutex after pinning the
exact allocation prints `standalone sibling read completed during held
payload`. A control build without the range-read path must run the 32 KiB
case without `--require-overlap` and print `standalone sibling read waited
behind the Pool owner`. Both reads must return exact bytes, both attachments
must stop cleanly, and a fresh reopen must verify both 64 KiB allocations.

To hold the first read of the primary allocation's exact receipt instead,
add `--hold-allocation-receipt`. The fixture finds the receipt by the key
in the seeded allocation's frame, not by read size. On the tested
`tidefs/tidefs@1bf853c60` build, the sibling completes during the 4 KiB
hold (`--require-overlap`), but waits during the 32 KiB hold
(`--primary-blocks 8`, without `--require-overlap`). With the payload held
instead of the receipt, the sibling completes at both sizes.

This checks sibling progress during one verified member read. It does not
measure throughput or latency, retain data across requests, change mapping or
digest checks, cover writes during the held read, or exercise mounted and
clustered carriers.
