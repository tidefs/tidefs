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

## Separate the owner hold from the member pin

In three alternating pairs on Linux FUSE, `pool scrub --json` scanned an
8 MiB file and a separate 256 KiB guard on a read-only singleton mount.
Each run used a fresh file member. A foreground client read the guard with
`O_DIRECT`; the no-hold open-and-read control took 2.58–3.30 ms.

| Scrub hold | Already-open guard read | Fresh open and guard read |
| --- | --- | --- |
| At the first manifest read, after the syscall returned | Exact before release in all three runs (1.75–1.88 ms) | Waited for release in all three runs |
| On a scrub worker, before its payload read | Waited for release in all three runs | Waited for release in all three runs |

The probe offered the already-open read first and gave each request up to
500 ms before releasing the scrub. The worker arm can therefore include
dispatch wait behind the already-open request for the fresh open. Every
run reported all 68 blocks clean without repair, and a fresh read-only
import returned both files byte-for-byte after file and directory `fsync`
in setup.

The owner stays borrowed in both arms. The worker wave also takes an
exclusive member pin, which refuses a new detached read pin even though
the held worker has not submitted its payload read. A separate worker
alone does not remove either wait. Try sharing pins only for verified
read-only work that cannot cross raw reuse or checkpoint admission. Keep
fresh-open progress and real device-queue interference as separate tests.
This was a userspace hold, not a device stall or throughput comparison.

Linux `7.0.0-44-generic`, release build `tidefs/tidefs@846628646`.
Trial log SHA-256:
`b4a99f3b032763a0456cb4e863243501450c818b72de0066a01de8bff5aeae4a`.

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
