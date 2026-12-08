# Host RAM reservation for mounted read caches

An ordinary Linux FUSE Pool owner can reserve one 40 MiB envelope from a
host policy: 32 MiB for whole-file payload copies and 8 MiB for inode ARC
record weights. The respective per-dataset limits are 16 MiB and 4 MiB.
The host limit is the number of slots times 40 MiB, even when some owners
use only part of their reservation. It does not account for process RSS,
the kernel page cache, dirty data, transient replies, or the live namespace.

Before mounting any participating Pool, create `/run/tidefs/cache-ram` on a
host-local filesystem, set `limit` to the number of owner slots (`0..=32`),
and create empty regular files `slot-0` through `slot-(limit - 1)`. The parent,
policy directory, limit file, and slot files must be owned by root and not
writable by group or others. Do not use symlinks or hard links for slots.
All participating owners must see the same policy and slot inodes. Stop all
participating mounts before enabling, disabling or editing the policy. Never
replace a slot inode while an owner is running. Recreate the policy before
mounting after a reboot if `/run` is volatile.

`pool status --json` reports `mounted_cache_host_admission` as `reserved`,
`bypassed`, or `not_configured`. Valid but full, zero, or broken policy means
no retention for that mount; reads return authoritative data as before. If
the policy is absent, existing owner-local limits apply. A live bypassed
owner does not retake an available slot until remounted. Nonparticipating
mount namespaces, older versions, snapshot exports, clustered FUSE,
rebuild-only mounts, native mounts and block owners are outside this policy.

## Verify on Linux FUSE

Run as root in a disposable Linux guest with `/dev/fuse`, `findmnt`,
`unshare`, Python 3, and an existing `/run/tidefs` directory. The private
tmpfs avoids touching the host's policy or Pool manifests.

```sh
unshare --mount --propagation private sh -ec '
  mount -t tmpfs -o mode=0755,size=4m tmpfs /run/tidefs
  exec python3 validation/mounted-ram-admission/run.py "$1" "$2"
' sh "$tidefsctl" "$scratch"
```

The runner checks exact bytes and both cache charges on two simultaneous
Pool owners; lock release on clean export and on `SIGKILL` with data still
resident; and exact reopen on both members. It also checks missing slots,
malformed policy, a zero limit and absence of policy. These checks do not
measure performance or establish limits across clustered owners.
