# Mounted checksum worker sizing

This fixture verifies that a local FUSE owner with
`--active-worker-limit 2` uses two checksum readback workers for an
eligible write rather than running the batch inline. It compares release
binaries from before and after the change on the same guest. Use a disposable
Linux FUSE guest with at least four CPUs and a scratch filesystem.

```sh
sudo unshare --mount --propagation private sh -ec '
  mount -t tmpfs -o mode=0755,size=4m tmpfs /run/tidefs
  exec python3 validation/mounted-checksum-workers/run.py "$1" "$2" /var/tmp
' sh /absolute/path/to/baseline/tidefsctl /absolute/path/to/candidate/tidefsctl
```

The fixture alternates three 12 MiB Zstd write, file fsync, and directory
fsync runs per build. It checks worker names and exact bytes after a cold
reopen. It also checks the candidate after killing the owner after both
syncs, with a zero limit, and with no configured limit. This tests recovery
after acknowledged writes, not power loss during a device barrier. Timings
are diagnostic, not an OpenZFS comparison.

Pass `--demand-sizing` to compare builds before and after demand sizing.
The 1 MiB write uses four checksum workers on the baseline and two on the
candidate. The 12 MiB write still uses four without a configured limit.
The candidate also checks the zero limit and cold reopen after killing the
owner with a completed 1 MiB or 12 MiB write.

Pass `--spare-slots` to compare builds before and after readback learned
to use fewer available slots. Use the private namespace in the example.
With two of four host slots held by the fixture, the baseline verifies
inline and the candidate uses two workers. The candidate also checks
three, one, and zero available slots, including cold reopen after killing
the owner after both syncs. The locks simulate slot occupancy, not a
competing CPU or storage workload.
