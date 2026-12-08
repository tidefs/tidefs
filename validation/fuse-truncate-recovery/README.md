# Buffered truncate and owner-loss recovery on Linux FUSE

On an authorized Linux QA host, set `CLI` to the installed `tidefsctl` and
`SCRATCH` to an existing, empty, private directory outside the checkout. Run
with mount namespace privileges, `/dev/fuse`, Python 3, `findmnt`, and
`fusermount3` available:

```sh
unshare --mount --propagation private python3 -I \
  validation/fuse-truncate-recovery/run.py "$CLI" "$SCRATCH"
```

The runner creates a private pool on a disposable 256 MiB sparse file. One
open descriptor syncs a 16 KiB file, writes at offset 8192 without syncing,
shrinks to 4096 bytes, then writes four bytes at offset 1024. It checks the
live EOF and bytes and syncs the file and directory. It kills only the owner
it started, verifies the kill before closing the descriptor, and checks the
exact 4096 bytes on a fresh read-only mount before clean export. The scratch
files and owner logs remain for diagnosis after the test unmounts.

Exit zero with `FUSE-TRUNCATE-ACK-RECOVERY-PASS` is the acceptance result.
Exit 42 reports `EIO` at the named operation with the expected live bytes
still visible; it is a product failure, not a pass. Other nonzero exits
are not accepted. The [sparse truncate model](../../proofs/xfstests/README.md#sparse-write-and-truncate-generic014)
checks the logical byte and EOF rules. The runner checks one real admission
and owner-loss history. It does not test power loss, member failure, or
performance.
