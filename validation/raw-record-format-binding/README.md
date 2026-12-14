# Bind live Pool reads to current record framing

Run this fixture as root on a disposable Linux host with FUSE and loop devices.
Use a private mount namespace and repeat it for `writeback`.

```sh
scratch=$(mktemp -d)
unshare --mount --propagation private sh -ec '
  mount -t tmpfs -o size=32m,nosuid,nodev tmpfs /run/tidefs
  python3 validation/raw-record-format-binding/run.py \
    "$(realpath target/release/tidefsctl)" "$1" strict
' -- "$scratch"
```

The fixture mounts a fresh raw Pool, syncs a target and an unrelated guard,
and reads both with direct FUSE I/O. While that owner still holds its admitted
index, the fixture rewrites only the target frame's header and footer as a
self-consistent V2 record with the same key, sequence, payload length and
checksum. V2 has no production-integrity trailer. The target read must return
`EIO`; after exact restoration, both files must match again.

`--expect accepted` reproduces the previous behavior. The Rocq model proves
that an exact Pool location still requires current framing and that current
framing preserves the existing integrity decision. It does not prove the Rust
refinement, FUSE behavior, positioned I/O, or media stability. This fixture
covers userspace FUSE on one loop member, not native Kbuild or power loss.
