# Compare the mounted `generic/001` copy chain on two mirrors

Use an otherwise idle, disposable Linux QA host with FUSE, loop devices,
Linux RAID1, `mdadm`, ext4 utilities, and more than 5 GiB free in a private
scratch directory outside the checkout. The directory path must not contain
whitespace or shell metacharacters. Do not run this on a host with another
RAID array or a concurrent storage test. Set `CLI` to the installed
`tidefsctl`, `XFSTESTS` to the pinned repository Nix package (`.#xfstests`),
and `SCRATCH` to that directory. Record how you installed the exact CLI and
how you conditioned storage before the series.

Run at least three alternating pairs in one quiet window on the same host:

```sh
for backend in ext4 tidefs ext4 tidefs ext4 tidefs; do
  sudo unshare --mount --propagation private bash \
    validation/mirrored-generic001/run.sh "$backend" "$CLI" "$XFSTESTS" "$SCRATCH" \
    || exit
done
```

Each invocation prints its case directory. In `result.log`, require both
`MATCHED-MIRRORED-ROW-001-ADMITTED` and `CASE-EXIT=0`. The runner checks the
pinned row and its independent copy verdict. It mounts each filesystem on a
fresh pair of fully allocated 1 GiB loop members. The xfstests mount namespace
allows the row to unmount its copy without consuming the operator mount.
Report separately the row time (`ROW_WALL_NS`), live `sync -f`
(`FSDRAIN_NS`), and clean export or unmount (`CLEAN_CLOSE_NS`). To count
`FSDRAIN_NS` as a drain, first verify on the same TideFS build and kernel that
the mount negotiates `FUSE_HAS_SYNCFS` and that `sync -f` delivers the owner
barrier. A successful syscall on a kernel that does not forward `syncfs`
only times the syscall. Do not qualify performance from those cases, even
if the later clean export succeeds.

For each backend, take the median of the per-case sum of row and verified
drain. Compare the TideFS median to the ext4 RAID1 median against the 1.25×
limit. A missing, incomplete, or nonquiet case does not count. This comparison
does not establish parity with OpenZFS or qualify other rows.
