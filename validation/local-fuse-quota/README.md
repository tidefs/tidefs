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
is 128 MiB. The fixture checks the samples after the final export so a bad
report does not skip the quota and recovery checks.

**Open failure on `0c2830283`.** The offline Nix install on Linux
`7.0.0-44-generic` reported 328,413,184 bytes on all three paths before
the write and 327,274,496 after reopen. Both exceeded 134,217,728. The
fixture exited 1. It had already verified the full 1 MiB accepted prefix,
`EDQUOT` on the child and `ENOSPC` on the oversized root reservation.
Changing only the sizes to 256, 192 and 192 MiB passed at 324,227,072 and
323,088,384 bytes. The default and `--loop --inherited` controls passed.

A separate root-only check rotated the large file through all three
positions. In every order the reports agreed at 328,421,376 bytes on
first mount and 328,314,880 after syncing a random 64 KiB file and its
directory, exporting and reopening. The file matched. With two members
of 576 and 64 MiB, the corresponding values were 64,462,848 and 64,376,832,
both below 64 MiB. This isolates an overstatement of available space. It
does not establish that the allocator accepted an unfunded write.
