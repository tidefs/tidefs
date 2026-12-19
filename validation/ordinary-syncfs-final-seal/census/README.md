# Mixed `syncfs` publication census

This diagnostic uses the same mounted workload and frozen `tidefsctl` as
[the matched comparison](../matched/README.md). It does not enable
selector reuse. Each arm uses a fresh 2 GiB raw virtio member and the
same Linux 7.3.8 forwarding kernel as that comparison. No OpenZFS
binaries are needed. Keep the environment and KVM isolation from the
matched comparison.

Copy `census.py`, `init`, `observer.c`, `run.py` and `workload.c` from
here and `elf.py` and `stamp.c` from `../matched` into a private run
directory. Choose a new output directory under it:

```sh
sudo python3 -Bu run.py "$cli" "$kernel/bzImage" /usr/bin/busybox \
  "$output" --arm plain --arm cached
```

The preload observer only runs in the edit owner. It timestamps FUSE
request receipt and reply submission, libc `fsync`/`fdatasync` on the
exact partition and positioned writes matching the three 216-byte
choice slots in the pinned format. It records no member body or file
payload. The workload keeps the monotonic turn boundaries in memory
and prints them after closing both writers. The parser pairs request
IDs and joins nonoverlapping member write intervals to each request.
A complete choice transition means one witness and both normal writes
with the same generation and receipt sequence. This is not a claim
about individual device flush completion or power-loss durability.
The device counters include all work through export, including calls
not visible to the owner-side libc hooks. Do not compare traced timings.

`2026-12-19-census.jsonl` holds one fresh run per mode, each followed by
exact cold read-only verification and scrub. Both runs completed; the
original `.run` and `.cold` console archives have these SHA-256 digests:

| Arm | Console archive SHA-256 |
| --- | --- |
| Plain | `22fa43f5706be0b7084843d6eccd91f0871b1f0485ea2c8064b1368297618255` |
| Cached | `87ae2d7b644768dcc80b19ecac058aa2e00e1cbc444998506d0c6e5c0f02f443` |
