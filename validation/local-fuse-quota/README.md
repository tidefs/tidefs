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

## Three copies on four uneven members

Run the [fixture](run.py) with `--uneven-triple`, then repeat with
`--uneven-triple --inherited` to kill the owner before import. The three
reports described [below](#two-copies-on-uneven-members) must agree. On
512, 256, 64 and 64 MiB members, each `replicated=3` write needs at
least one of the 64 MiB members. Even before overhead the limit is
128 MiB. Subtracting just the largest member would miss the failure.

On Linux `7.0.0-44-generic` with Rust 1.88 dev builds of `tidefsctl` and
`block-volume`, `5ca47fc92` reported 305,438,720 bytes and granted
160 MiB. Reopen preserved that reservation and reported another 92,114,944
bytes free. With the [distinct target limit](../../docs/POOL_WIDE_REDUNDANCY_PLACEMENT_CONTRACT.md#how-much-space-can-each-dataset-use),
all three reports showed 128,913,408 bytes before the clean case. Both
cases returned `ENOSPC` and kept zero size and blocks through reopen.
The child recovered its exact 1 MiB and still returned `EDQUOT`.

As a positive control, change only the four sizes to 224 MiB each and
require success, size 167,772,160 and `st_blocks` 327,680 before and after
reopen. This passed with clean export. Neither the control nor the bound
establishes how much of a grant can be written under competing load.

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

**With the two-copy credit cap.** On Linux `7.0.0-44-generic` the Rust
1.88 dev build with `tidefsctl/block-volume` reported 128,917,504 bytes
on all three paths before the write and 127,356,928 after reopen.
The 160 MiB request returned `ENOSPC`. Size and block count were zero
on both sides of export. The child recovered its exact 1 MiB and still
returned `EDQUOT`. The same test on `1190ef365` had reported 328,413,184
bytes and accepted the request. The [balanced control](#spending-the-reservation)
on 256, 192 and 192 MiB members still accepted 160 MiB and retained the
full reservation across export. Smaller grants on uneven members still
need a conversion plan.

**Original failure on `0c2830283`.** The offline Nix install on Linux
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
sync an empty file, reserve the indicated size from offset zero, then sync the file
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
| 512, 64, 64 | 80 MiB | `pwrite` returned `ENOSPC` at offset 76,546,048 | 73 MiB exact, 7 MiB zero |
| 256, 192, 192 | 80 MiB | None | 80 MiB exact |

All guards matched and all exports succeeded. No write returned a short
count or failed at `fsync`. The 160 MiB grant could never fit on the uneven
Pool. The 80 MiB grant was below the 128 MiB ceiling and still failed.
These were clean reopens, not power loss.

### Where the second copy went

On the uneven 80 MiB run, root availability fell from 328,323,072 to
222,359,552 bytes across preallocation, before `fsync`. Even that debit
of 105,963,520 bytes was less than the combined length of the small files.
After the final export, every one of the 4,672 distinct 16 KiB chunks
matched two records on different members. With A the large file and B,C
the small ones, 1,623 pairs used A,B, 1,723 used A,C and 1,326 used B,C.
The last group took two slots outside A instead of one.

| Space on B and C after export | Bytes |
| --- | ---: |
| One framed copy of each synced chunk | 77,798,144 |
| Extra copy when both targets were small | 22,080,552 |
| Placement receipt records | 6,206,652 |
| Other records and gaps between records | 20,956,554 |
| Zero tails before the end labels | 6,061,714 |
| **Total between the start of records and the end labels** | **133,103,616** |

The last 7 MiB would need at least 7,460,096 bytes there at the same
framing, before receipts or publication. Even ignoring reserves, changing
only the *next* targets could not finish in those tails. A had 466,124,349
tail bytes. Earlier choices matter, but this count does not prove a
different schedule would finish, identify the individual refusal check,
or rule out reclaim. The separate 160 MiB run stopped at a different
offset. Neither offset is an acceptance threshold.

To reproduce the count on `0c2830283`, inspect the exported images from
byte 294,912 to the last 256 KiB label. Count nonoverlapping version 3
[`VLOSREC1` records](../../crates/tidefs-local-object-store/src/record_wire.rs)
with matching footer and trailer magic. Each chunk has a 44-byte
`VFSCHNK1` prefix and 224 bytes of record framing. Match its full body
against the generated bytes above. Count `TFSPRC3` receipts separately.
Check that the range after the last record up to each label is zero.
This measures occupied ranges, not selected roots or reusable space.
