# Refuse unfunded FUSE zero-range growth without changing EOF

On a disposable Linux host with FUSE and an installed `tidefsctl`, run:

```sh
python3 validation/fuse-zero-range-growth/run.py "$CLI" "$SCRATCH"
```

The fixture gives a 64 MiB pool two unfunded `FALLOC_FL_ZERO_RANGE`
requests. One crosses EOF; the other starts past EOF. Both must return
`ENOSPC` and preserve size, allocation, data, and an earlier sibling
write. Two funded requests use the same shapes and verify the resulting
zeroes, EOF, and block charges. After clean export and reopen, the fixture
checks all files again and verifies the sparse gap. It tests a real
FUSE mount, not physical power loss.

Use `--allocate-eio` to inject a member read error during ordinary allocation
past an existing short tail. This arm also requires a C compiler and dynamic
linker support for `LD_PRELOAD`. After the syscall returns `EIO`, export and
reopen to verify there is no leaked reservation. A funded retry and a
`KEEP_SIZE` allocation check the exact block charges after another reopen.
