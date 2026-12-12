# Verify FUSE zero-range allocation and refusal

On a disposable Linux host with FUSE and an installed `tidefsctl`, run:

```sh
python3 validation/fuse-zero-range-growth/run.py "$CLI" "$SCRATCH"
```

The fixture uses a 64 MiB pool. It tests `FALLOC_FL_ZERO_RANGE` with and
without `FALLOC_FL_KEEP_SIZE`, both across EOF and entirely past it.
Unfunded requests must return `ENOSPC` and preserve size, allocation, data,
and an earlier sibling write. Funded requests must charge the full range
without double charging a retry; only the requests without `KEEP_SIZE`
may extend EOF. After clean export and reopen, the fixture verifies the
contents, block counts, and sparse gap. It tests a real FUSE mount, not
physical power loss.

Use `--allocate-eio` to inject a member read error during ordinary allocation
past an existing short tail. This arm also requires a C compiler and dynamic
linker support for `LD_PRELOAD`. After the syscall returns `EIO`, export and
reopen to verify there is no leaked reservation. A funded retry and a
`KEEP_SIZE` allocation check the exact block charges after another reopen.
