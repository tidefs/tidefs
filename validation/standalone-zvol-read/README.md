# Sustained warm reads on standalone ublk and OpenZFS

Run the comparison in a disposable Linux guest with ublk, OpenZFS, Python 3,
and ext4 scratch space. Use a block-enabled TideFS CLI pinned by SHA-256.

```sh
TIDEFS_TEST_ISOLATED_UBLK=1 unshare --mount --propagation private \
  python3 -I -B -u validation/standalone-zvol-read/run.py \
  /absolute/path/to/tidefsctl CLI_SHA256 /absolute/path/to/new-scratch
```

The runner seeds and syncs identical data on two 64 MiB block volumes with
separate 256 MiB loop members. It reopens each carrier and warms the entire
512 KiB working set before each run. Each batch checks 65,536 aligned 4 KiB
`O_DIRECT` reads at queue depth one in the same seeded order. Throughput
includes byte comparison; p95 measures the read call. The runner reports
guest CPU steal and loop-device read counters, including warm-up. It stops
its own ublk owner, exports its own zpool, and detaches both loops. A batch
with the wrong bytes fails; exit status 1 with a complete timing summary
means the warm comparison did not meet the timing target.

Add `--trace-named` to count member `pread64` calls and bytes for five
individually verified reads in a separate run. This mode requires `strace`
and does not report latency or physical media traffic.

## First comparison

Linux `7.0.0-44-generic`, six shared vCPUs, OpenZFS userspace `2.2.2` and
kernel module `2.4.1`. The zvol used 4 KiB volume blocks, checksums on,
compression off, `primarycache=all`, and `sync=standard`. TideFS used an
optimized Cargo CLI from `tidefs/tidefs@617bdd1ee` (SHA-256
`aad11d9876badeaa6e552e73409b064335507bcb4a5d02a75f30a1d18deb44ea`).
Order was zvol/TideFS, TideFS/zvol, then zvol/TideFS. All reads were exact.

| Carrier | Trial IOPS | Trial p95 (ms) | Trial guest steal |
| --- | --- | --- | --- |
| OpenZFS zvol | 8,537 / 8,944 / 8,461 | 0.151 / 0.131 / 0.137 | 7.5% / 7.4% / 6.3% |
| TideFS named ublk | 1,720 / 1,733 / 1,790 | 0.684 / 0.697 / 0.682 | 2.9% / 3.9% / 3.0% |

TideFS delivered 20.3% of the zvol's median throughput at 5.00 times its
median p95. Worst deviations from the median were 4.8% in IOPS and 10.3%
in p95 for the zvol, and 3.3% and 1.9% for TideFS. The zvol tail exceeded
the 5% noise allowance, so the comparison did not qualify new cache policy.

For all five traced 4 KiB reads, TideFS requested 68,908 member bytes in
eight calls, including a 65,664-byte read for the full allocation record.
The untraced TideFS runs each counted just nine loop reads including warm-up.
The results show member-read amplification on this warm path, not physical
I/O amplification. They do not measure write durability or clustered reads.

## Verify positioned buffer reuse

On Linux with glibc, build the test-only allocation probe:

```sh
cc -Wall -Wextra -Werror -fPIC -shared \
  -DTIDEFS_PROBE_BYTES=65536 -DTIDEFS_COUNT_CALLOC \
  -o /tmp/named-alloc.so validation/auxiliary-pack-zvol/frame-alloc.c
```

Run the comparison command with `--trace-named --allocation-probe
/tmp/named-alloc.so`, once per pinned CLI with a fresh scratch directory.
This checks matching `malloc` and `calloc` calls, not every allocation.
It also damages a byte in the selected allocation outside the requested
4 KiB. The same live device must refuse the read and return exact bytes
after restoration. A fresh attachment then verifies the whole working set.

The control (`tidefs/tidefs@542da9f63`) allocated a second 64 KiB payload
in each of five reads. The candidate (`tidefs/tidefs@e66519786`) did not.
Both requested the same eight member reads and 68,908 bytes per sample.
Three alternating warm pairs on the same member gave median IOPS of
1,714 and 1,937, and median p95 of 0.707 and 0.655 ms. The candidate was
slower in the last pair, and control p95 ranged from 0.618 to 2.285 ms.
The trace demonstrates less copying, not a qualified performance gain.
