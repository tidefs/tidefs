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
