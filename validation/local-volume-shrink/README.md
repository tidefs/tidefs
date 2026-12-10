# Local volume shrink refuses mapped tail blocks

In an isolated Linux test guest with working FUSE and ublk, run as root:

```sh
python3 validation/local-volume-shrink/run.py /path/to/installed/tidefsctl
```

The fixture syncs a prefix and a tail through ublk. It detaches the disk and
exports the Pool before shrinking offline. It tests a partial final chunk and
a shrink across the 256 MiB radix boundary. Refused shrink must leave every
member byte unchanged. Reattach and verify the original size and data. After
an explicit `BLKDISCARD`, shrink and regrow must preserve the prefix and leave
the discarded tail zero. `--expect-truncation` reproduces tail loss on the
unfixed package. This does not test physical power loss or clustered resize.
