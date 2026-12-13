# Local FUSE quota refusal

Run `python3 -I validation/local-fuse-quota/run.py /path/to/installed/tidefsctl`
on a disposable Linux guest with `/dev/fuse`, a private `/run/tidefs`, and
`TMPDIR` on a filesystem that accepts TideFS file-backed members.

The fixture mounts a limited filesystem and an unlimited sibling under one
Pool owner. It checks that a logical quota returns `EDQUOT` on preallocation
and write, while an oversized reservation on the sibling returns `ENOSPC`.
The accepted bytes and the quota refusal must survive export and reopen.

On an authorized guest with Linux loop and FUSE support, add
`--loop --inherited` to test a real block member. This creates a fresh loop
from a temporary sparse image, gives the quota to the child's parent, then
kills the owner after acknowledged sync. Fresh import must preserve the
exact accepted bytes, repeat `EDQUOT` on the child, and return `ENOSPC` on the
unlimited filesystem. The default file-member case still uses clean export.

## Two copies on uneven members

Run the same [fixture](run.py) with `--uneven-mirror` instead of `--loop`.
It creates a `replicated=2` Pool on fresh 512, 64 and 64 MiB files. Before
writing the limited child and again after export and reimport, it samples
the unlimited root. Each `MIRROR-AVAILABLE` line gives bytes from Linux
`statvfs`, `dataset list --json` and `pool status --json` (`carrier_statfs`),
in that order. On this idle Pool all three should agree and be positive.
Every new uncompressed unit needs at least one copy outside the largest
member. Even without labels, metadata or reserves the [upper bound](../../docs/POOL_WIDE_REDUNDANCY_PLACEMENT_CONTRACT.md#how-much-space-can-each-dataset-use)
is 128 MiB. Between samples the fixture asks for a 160 MiB reservation on
an empty root file. Require `ENOSPC` and zero size and blocks through
reopen. Check both the grant and the samples after the final export so a
bad report does not skip quota and recovery checks.

**Open failure on `0c2830283`.** The offline Nix install on Linux
`7.0.0-44-generic` reported 328,413,184 bytes on all three paths before
the write. `posix_fallocate` accepted 160 MiB. After `fsync`, export and
reimport the file still had size 167,772,160 and `st_blocks` 327,680.
All three paths reported another 115,322,880 bytes available. The fixture
exited 1 after verifying the full 1 MiB child prefix, `EDQUOT` on the child
and `ENOSPC` for a 512 MiB root reservation. With only the new request
changed to 512 MiB the file stayed empty through reopen and the space
check still failed.

Before adding the 160 MiB request, the report-only fixture at `fd75fd31e`
measured 327,274,496 bytes after reopen. Changing only the member sizes to
256, 192 and 192 MiB passed at 324,227,072 and 323,088,384 bytes. The
default and `--loop --inherited` controls passed.

A separate root-only check rotated the large file through all three
positions. In every order the reports agreed at 328,421,376 bytes on
first mount and 328,314,880 after syncing a random 64 KiB file and its
directory, exporting and reopening. The file matched. With two members
of 576 and 64 MiB, the corresponding values were 64,462,848 and 64,376,832,
both below 64 MiB.

### Spending the reservation

The fast check above stops at the grant. To test conversion on the same
installed build, use two fresh two-copy Pools with no child quota. Keep
the total at 640 MiB. On each, sync a random 64 KiB guard file, create and
sync an empty file, reserve 160 MiB from offset zero, then sync the file
and directory. Export and import with a new owner. Confirm the size, block
count and zero reads at the start, middle and end. Write successive 1 MiB
chunks with `pwrite` and `fsync` after each. Generate each chunk with
`hashlib.shake_256(b'fill-distinct-' + str(offset).encode()).digest(1 << 20)`
using the byte offset. Stop at the first error or short write. Export and
import again. Compare every synced byte, the guard and the unwritten tail.

| Members (MiB) | Granted | First failure | Verified after final import |
| --- | ---: | --- | --- |
| 512, 64, 64 | 160 MiB | `pwrite` returned `ENOSPC` at offset 70,254,592 | 67 MiB exact, 93 MiB zero |
| 256, 192, 192 | 160 MiB | None | 160 MiB exact |

Both guards matched and all exports succeeded. No write returned a short
count or failed at `fsync`. The uneven grant could never fit. The bound
does not explain the exact point where writes stopped. This was clean
reopen, not power loss.
