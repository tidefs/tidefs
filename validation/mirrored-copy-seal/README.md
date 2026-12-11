# Mounted sparse copy across a mirror seal failure

Run this test as root in an isolated Linux x86-64 QA guest with FUSE, loop
support, Python 3, util-linux, GNU binutils, and a C compiler. Use the installed,
unstripped default Nix `tidefsctl`. Set `SCRATCH` to an existing private
scratch directory outside the checkout with room for two 1 GiB loop images.

```sh
unshare --mount --propagation private python3 -I \
  validation/mirrored-copy-seal/run.py "$CLI" "$SCRATCH"
```

The runner mounts an ordinary two-member raw mirror and creates a sparse
source and empty destination. It calls Linux `copy_file_range` through
FUSE. The test interposer returns a single `EIO` at the batch seal barrier
for one disposable member. It binds the barrier to the actual copy stack
and member, not the ordinal of an arbitrary sync. A missing or ambiguous
symbol, missing injection marker, or successful reply in that case fails
this test.

After killing and joining the mount owner, a fresh read-only mount must
find the original source and the same empty destination inode. A retry in
a fresh writable owner must copy exactly. The runner syncs that destination
and cuts its owner, then checks the exact bytes, file sizes, inode numbers,
and hole boundaries after reopen. A separate successful copy without
injection must also survive the same cut. In that success arm, a separate
glibc probe counts allocations of at least 64 KiB with the chunk encoder on
the stack and payload `memcpy` calls from the encoder during `copy_file_range`.
The two 128 KiB data chunks must use two 131,116-byte allocation requests and
two 131,072-byte copies total. The probe does not count small metadata work,
calls in other layers, or latency. Require `MOUNTED-BOUNDED-COPY-SEAL-PASS`.

For a matched pre-batch installation, add `--serial-reference`. In that
mode both copies must succeed and the interposer must not fire. Neither mode
checks a whole-machine or physical power cut, nor does it measure throughput.
