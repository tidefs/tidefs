# Spend a reservation after a synced sibling

Use a disposable Linux QA guest with FUSE, `findmnt`, `fusermount3`, Python 3,
an installed `tidefsctl` and a private scratch directory. The test leaves one
96 MiB member and its import logs per invocation. Use a private mount namespace
and an isolated `/run` so the test cannot use another pool owner's socket:

```sh
for step in 1048576 4096; do
  unshare --mount --propagation private sh -ec '
    mount -t tmpfs -o mode=755 tmpfs /run
    exec python3 -I validation/fuse-reservation-spend/run.py "$@"
  ' sh "$CLI" "$SCRATCH" "$step" || exit 1
done
```

Each arm syncs a 64 MiB sibling, exports and reopens, then uses
`posix_fallocate` to reserve 16 MiB for a second file. After another clean
reopen it spends the grant with aligned direct writes, syncing every write.
It kills the mount owner with the writer descriptors still open, without a
directory sync or a clean export after the final file sync.
If a write returns `ENOSPC`, the test still kills its owner and checks the
acknowledged prefix, zero suffix, remaining reservation and complete sibling
on read-only import. Passing requires the **entire grant** and exact cold
readback. `FUSE-RESERVATION-SPEND-PASS` identifies the passing write size.
This tests FUSE owner loss on a singleton file-backed member, not hardware
power loss or throughput.

To compare two binaries, append `--compare-cli "$CANDIDATE_CLI"` to the
Python invocation. The first binary creates and exports the grant once.
Each binary then imports a separate, SHA-256-checked copy of that member.
Allow space for three 96 MiB members. The test reports both synced prefixes
before failing if either writer hit `ENOSPC`; a longer prefix is not a pass.

To check competing grants in one filesystem, pass `--split`. The same 16 MiB
is now reserved by two files, 8 MiB each. Writes alternate between the two
files, and read-only recovery checks each prefix and zero tail separately.
The pass condition is unchanged: both grants must be spent in full.

Add `--vary` to alternate between the requested size and twice that size on
**each** file. For example, `4096 --split --vary` writes 4 KiB to both files,
then 8 KiB to both, and repeats until both grants are spent. Every write must
sync, including the first time its size changes. The final write is clipped
to the remaining grant. Use `--compare-cli` to exercise a grant issued before
the new writer was installed.

Use `--child` instead of `--split` to put the second grant in a child
filesystem. It is mounted by the same pool owner. The test checks each
filesystem's `space.reserved` independently before spending and after
read-only recovery. For example, `4096 --child --vary` must recover both
8 MiB files, their zero remaining balances and the original 64 MiB sibling.
