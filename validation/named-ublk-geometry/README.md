# Offline resize of an ordinary named volume through Linux ublk

Run this check as root on an authorized Linux QA host with no other ublk
attachments or ublk tests running. It needs `/dev/ublk-control`, free loop
storage for one 768 MiB disposable image, Bash, Python 3, and util-linux tools
including `blkdiscard`.
Set `CLI` to the installed `tidefsctl` and `SCRATCH` to an existing private
scratch directory outside the checkout:

```sh
unshare --mount --propagation private bash \
  validation/named-ublk-geometry/run.sh "$CLI" "$SCRATCH"
```

The test writes three marked 4 KiB sectors and flushes through the real
ublk device. With the device open, it requires the live owner's explicit
resize refusal and checks that kernel capacity, disk incarnation, and data
are unchanged. After clean detach, it verifies that shrink refuses a mapped
tail without changing any member bytes. It reattaches to verify the old
geometry and synced data, then discards the tail through the Linux block
device. After export, it shrinks, checks end of device on a new attachment,
then regrows and checks every byte in the new geometry, including the zeroed
discarded range. Each attachment must export cleanly. The runner prints the
case directory. Its log must end with `NAMED-UBLK-OFFLINE-GEOMETRY-PASS` and
`CASE-EXIT=0`.

This test does not qualify online resize, general discard behavior, crash
durability, clustered carriers, or performance.

## Discard and refill a nearly full raw singleton

On the same authorized Linux QA host, use a CLI built with `block-volume`
and run the two modes serially. The mounted mode also requires FUSE and
an existing `/run/tidefs` (the runner uses a private tmpfs there).

```sh
for carrier in standalone mounted; do
  unshare --mount --propagation private bash \
    validation/named-ublk-geometry/discard-refill.sh "$CLI" "$SCRATCH" "$carrier"
  unshare --mount --propagation private bash \
    validation/named-ublk-geometry/discard-refill.sh "$CLI" "$SCRATCH" "$carrier" --restart-after-discard
done
```

The test uses one disposable 256 MiB loop member per case. It keeps an
independently synced 256 KiB guard, fills with incompressible O_DIRECT
writes, then performs 256 KiB Linux discards with an `fsync` after each
and no pacing delay between requests. After ten seconds idle, every
accepted discard must read as zero and the same descriptor must refill
at least as far as the first fill. It kills the writer and compares the
entire volume, including the guard and untouched tail: standalone uses
Linux user recovery on the same disk incarnation; mounted opens a new
read-only Pool owner and block-device incarnation. Look for
`NAMED-UBLK-DISCARD-REFILL-PASS` and `CASE-EXIT=0` in each `result.log`.
The restart mode also kills the first owner after the final discard sync,
without an idle delay. It checks the zeros and refills through a recovered
writable owner, then performs the same second cut and cold readback.
To reproduce the near-full mounted failure with a durable file reservation,
run the grant case serially for both coherency profiles:

```sh
for profile in strict writeback; do
  unshare --mount --propagation private bash \
    validation/named-ublk-geometry/discard-refill.sh "$CLI" "$SCRATCH" mounted \
    --restart-after-discard --with-file-grant "--coherency=$profile"
done
```

This mode syncs a 4 MiB unwritten file before filling the volume. It requires
at least 232 MiB on the first fill, every discard FLUSH, and a refill to at
least the same offset after owner loss. It checks the reservation and its
zero bytes before refill, converts and syncs it before the second cut, then
compares the entire volume and file and checks that read-only import did not
change the member. On the affected path the second discard FLUSH returns
`ENOSPC`. The runner checks the last synced contents but still exits nonzero.

This is process-recovery evidence, not a physical power-cut or performance
qualification. It does not cover mirrors, held snapshots, or mapped zeroout.
