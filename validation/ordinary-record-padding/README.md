# Refuse nonzero reserved bytes in an ordinary record

As root on a disposable Linux host with FUSE and loop devices, run the
fixture in a private mount namespace. Repeat with `writeback`.

```sh
export cli=$(realpath ./target/release/tidefsctl)
export scratch=$(mktemp -d)
unshare --mount --propagation private sh -ec '
    mount -t tmpfs -o size=32m,nosuid,nodev tmpfs /run/tidefs
    python3 validation/ordinary-record-padding/run.py "$cli" "$scratch" strict
'
```

The fixture syncs a file and an unrelated guard on a new loop member,
exports it, and verifies both files in a fresh read-only mount. It changes
byte 80 of the file chunk's integrity trailer, leaving both digests and
the file payload alone. Use `--byte 111` to test the last reserved byte.
The read-only import or exact file read must refuse the damaged frame.
After restoring that byte, a fresh read-only mount must return both
complete files. Whole-member hashes check that none of the read-only
attempts writes to the member.

`--expect accepted` reproduces the old behavior; it is not acceptance for
a new build. This test exercises the FUSE path, not native Kbuild or power
loss. The native reader already refused nonzero bytes at these offsets;
the userspace Store now also refuses them.
