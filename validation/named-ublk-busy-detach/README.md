# Busy numeric detach on an ordinary named ublk volume

Run this test as root only on an isolated Linux QA guest with no other ublk
attachments or concurrent ublk tests. It uses a private mount namespace,
`/dev/ublk-control`, one 768 MiB disposable loop member, Bash, Python 3, and
util-linux. Set `CLI` to the installed `tidefsctl` and `SCRATCH` to an
existing private directory outside the checkout:

```sh
unshare --mount --propagation private bash \
  validation/named-ublk-busy-detach/run.sh "$CLI" "$SCRATCH"
```

The test writes and syncs two sectors of a named 64 MiB block volume, then
holds a Linux opener while invoking numeric `block detach`. The refusal must
leave the original disk sequence, capacity, and exact data intact. The same
disk must accept and sync another write. After releasing the opener, the
attach owner must exit cleanly and the Pool must report `EXPORTED`. A fresh
attachment must return every byte in the tested range before clean export.

The runner prints the case directory. In `result.log`, require
`NAMED-UBLK-BUSY-NUMERIC-DETACH-PASS` and `CASE-EXIT=0`. On failure the runner
retains its scratch image and never attempts numeric cleanup of a serving
slot. This test is not a crash, delegated handoff, or throughput test.
