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
