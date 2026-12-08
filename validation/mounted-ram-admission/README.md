# Host RAM reservation for mounted read caches

An ordinary Linux FUSE Pool owner can reserve one 40 MiB envelope from a
host policy: 32 MiB for whole-file payload copies and 8 MiB for inode ARC
record weights. The respective per-dataset limits are 16 MiB and 4 MiB.
Managed Linux `block attach-reader` attachments use the same policy. An
attachment reserves one 128 KiB subdivision, not a whole slot. A slot can
hold a FUSE Pool or up to 320 peer readers, never both. On one host, at most
one attachment can reserve peer payload for a given Pool and dataset.
The host limit is the number of slots times 40 MiB, even when a reservation
is only partly used. It does not account for process RSS,
the kernel page cache, dirty data, transient replies, or the live namespace.

Before mounting any participating Pool, create `/run/tidefs/cache-ram` on a
host-local filesystem, set `limit` to the number of owner slots (`0..=32`),
and create empty regular files `slot-0` through `slot-(limit - 1)`. The parent,
policy directory, limit file, and slot files must be owned by root and not
writable by group or others. Do not use symlinks or hard links. Managed
readers need permission to open both `limit` and the slot files read-write
for Linux range locks; they do not write to the files. All participants
must see the same policy and slot inodes. Stop all participating mounts and
attachments before enabling, disabling or editing the policy. Never
replace a slot inode while an owner is running. Recreate the policy before
mounting after a reboot if `/run` is volatile.

`pool status --json` reports `mounted_cache_host_admission` as `reserved`,
`bypassed`, or `not_configured`. Valid but full, zero, or broken policy means
no retention for that mount; reads return authoritative data as before. If
the policy is absent, existing owner-local limits apply. A live bypassed
owner does not retake an available slot until remounted. Managed readers
log admission and use the same zero-retention path when denied. A hash
collision between different dataset identities can also deny retention;
it cannot let a second attachment bypass the dataset cap. An explicitly
zero-frame reader does not reserve anything. Neither admission nor local
reservation release changes quorum, grant return, or frame validation.
Nonparticipating mount namespaces, older versions, snapshot exports,
clustered FUSE, rebuild-only mounts, native mounts and other block paths
are outside this policy. It is not a cluster-wide limit.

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

Add `--replacement protect` to the Python command to test the clean
payload policy. The runner fills all 256 entries, drops a reused file's
clean Linux pages while keeping its descriptor open, then reads one more
file. The retained byte total distinguishes eviction of an untouched file
from eviction of the shorter reused file. It also checks the overwrite on
the original descriptor and after reopen. `--replacement insertion-order`
checks the old victim on a control binary.

## Verify shared admission with a managed block reader

Use the [clustered ublk runner](../clustered-ublk-cut/README.md) with an
installed CLI package, an RXE guest image kit, a kernel with built-in FUSE,
and `fusermount3` on the test host. Use separate output directories and add
the following options to the RXE invocation, replacing `fuse-first` with
`fuse-second` in the second run:

```text
--blocks 3 --member-mib 192 --warm-minority-read --reader-cache-frames 2 --reader-host-ram fuse-first
```

The FUSE owner and read-only ublk attachment share one guest and one slot.
The runner checks exact bytes on both carriers, counts RXE payload traffic
and verifies voter responses. It then verifies clean grant returns and a
FUSE reopen with retention. The mixed modes stop before the minority cut;
`--reader-host-ram free` and `full` still run that cut. The mixed modes do
not measure latency or demonstrate a distributed memory limit.
