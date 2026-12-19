# Mixed `syncfs` publication census

This branch adds an append-spending trace to the mounted workload from
[the matched comparison](../matched/README.md). Build `tidefsctl` from
`8a347278650973aee81f2e524fcd998ceb60e95e` or this fixture commit. The
runner enables spending events only in the edit owner and leaves selector
reuse disabled. Each arm uses a fresh 2 GiB raw virtio member and the
same Linux 7.3.8 forwarding kernel as that comparison. No OpenZFS
binaries are needed. Keep the environment and KVM isolation from the
matched comparison.

Copy `census.py`, `init`, `observer.c`, `run.py`, `spending.py` and `workload.c` from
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

The spending parser pairs the Store events with the same FUSE request IDs.
It counts encoded append records separately from transient ledger credit.
For each coalesced transfer it checks that the records cover the exact
reported range except for the one 96-byte stopping header. Device counters
still include selector writes and work outside the Store records. Do not
use these rows as physical upper bounds or low-space acceptance evidence.

`2026-12-19-spending.jsonl` holds one fresh run per mode. Both passed exact
cold read-only verification and scrub. Each row lists the measured ELF,
kernel, initramfs and live and cold console archive SHA-256 digests.

The parent fixture revision `58cf122d8413ede1e63c9512674862a3e2a3fdcc`
used the uninstrumented matched-comparison ELF plus the preload observer.
Its unchanged `2026-12-19-census.jsonl` holds a separate pair with exact
cold verification and scrub. Those console archive digests are:

| Arm | Console archive SHA-256 |
| --- | --- |
| Plain | `22fa43f5706be0b7084843d6eccd91f0871b1f0485ea2c8064b1368297618255` |
| Cached | `87ae2d7b644768dcc80b19ecac058aa2e00e1cbc444998506d0c6e5c0f02f443` |
