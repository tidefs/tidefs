# Local volume snapshot identity

Run `python3 -I -u validation/local-volume-snapshot-identity/run.py /path/to/installed/bin/tidefsctl`
as root in an isolated Linux guest with ublk, FUSE, and disposable ext4
scratch space (`TMPDIR`). Use a private `/run/tidefs` for live owner records.
The fixture creates a sparse file-backed Pool. It never uses an existing
block device as a Pool member.

The fixture takes three snapshots at the same name, destroying each before
the next cut. It checks each GUID and source generation through `snapshot get`.
It also renames the source, exports and reimports the Pool, then verifies that
the retained snapshot still has the same GUID and restores the synced bytes
through ublk. The three cuts must have distinct GUIDs.

To reproduce the old behavior, run with `--expect-name-reuse` against the
old package. The test then requires all three GUIDs to match. This fixture
does not qualify filesystem snapshot identity, clustered checkpoints, or
physical power-loss recovery.

## Share the dirty-data allowance across FUSE and ublk

Run `python3 -IB validation/local-volume-snapshot-identity/run.py "$CLI" --dirty-window`
only in a disposable guest with a fresh private tmpfs on `/run`, no
`/run/tidefs`, and a block-enabled CLI. The fixture creates the private
service directory and leaves it for guest teardown. It sets `dirty-mib`
to 4 before the first import. `pool status --json` reports `pool_dirty`
with `current_bytes` and `limit_bytes` for the whole import, not a
per-dataset allowance or measured RSS.

Hold a direct file and a direct block descriptor open. Write one MiB to
each, in both orders. Replace the first volume MiB, then add a second.
Only the combined charge reaches the three MiB drain point. Require the
volume to settle without a client barrier while the file remains charged.
Read both views, FLUSH, sync the file, check for zero debt and verify
the exact file and volume contents after export and fresh import. This
case checks ordinary recovery, not a cut during a media write.

## Use a volume and clone before the first filesystem

Run both modes with Python 3.11 or later in the isolated guest above:

```sh
python3 -I -u validation/local-volume-snapshot-identity/run.py "$CLI" --volume-first explicit
python3 -I -u validation/local-volume-snapshot-identity/run.py "$CLI" --volume-first mount
```

Each starts a fresh two-member mirror (128 MiB regular files) **without**
the filesystem authentication key. Sync the first page of an 8 MiB volume
through standalone ublk. Export, snapshot the volume offline and clone to
`<pool>/copy`. Read the original page and sync a different one through the
standalone clone. After export, list exactly those three objects. Refuse
another clone to `<pool>/root/copy` for lack of a parent. The listing and
refusal together must leave both whole-member SHA-256 digests unchanged.

Supply the key. `explicit` creates the root filesystem offline before
import; `mount` lets the first writable FUSE mount create it. Create the
previously refused clone through the live owner and sync a guard file.
Export and reopen. Check all four non-root IDs, snapshot properties, the
guard file and both pages of each ublk view. Only the first clone should
have the changed page. The second page should still read as zeros.

Both modes, the default identity case and `--equal-payload-scrub` passed
on Linux `7.0.0-44-generic` with a block-enabled development build of
`tidefs/tidefs@9c9f76917`
(CLI SHA-256 `7b5f027a13606d31b25c0ef5d68fc15a605763244650c7ba220d46781ee37d18`).
This checks names, identity and content through clean reopen. The Pool
chose the mirror width. It does not test per-dataset placement or cuts.

## Spend a file reservation beside a named volume

Run both cases in the isolated guest above. Each uses three fresh member
files totaling 640 MiB and the same two-copy Pool policy.

```sh
python3 -I -u validation/local-volume-snapshot-identity/run.py "$CLI" --file-grant balanced
python3 -I -u validation/local-volume-snapshot-identity/run.py "$CLI" --file-grant uneven
```

1. Write and sync one page through ublk. Snapshot the volume and clone
   the snapshot. Reserve 80 MiB through FUSE, sync the file and export.
2. Import, overwrite and sync the source page, and leave the volume
   attached. Fill the file with [distinct 1 MiB writes](../local-fuse-quota/README.md#spending-the-reservation),
   syncing each. Detach and export.
3. Import again. Check the catalog, snapshot identity, new source page,
   old clone page and adjacent zeros. Check every synced file byte and
   any unwritten tail. After these checks, a failed conversion still
   exits nonzero. `FILE-CONVERSION` reports bytes returned by `pwrite`,
   bytes synced and the error, if any.

The balanced case must grant and recover all 80 MiB. On uneven members
only an initial `ENOSPC` may substitute for a full conversion. The file
must then remain empty with zero blocks through both imports. The volume
and clone checks still run. A refusal alone does not establish that the
allocator used all available space.

**Uneven members with the new target choice.** On Linux `7.0.0-44-generic`
with a Rust 1.88 dev build of `tidefsctl` and `block-volume`, `dc8723d68`
granted 80 MiB but returned `ENOSPC` after 66 MiB. The last import found
66 MiB exact and 14 MiB zero. With [one copy on the dominant tail](../../docs/POOL_WIDE_REDUNDANCY_PLACEMENT_CONTRACT.md#which-targets-keep-the-remaining-grants-payable),
`--file-grant uneven` returned, synced and recovered all 83,886,080 bytes.
Both runs recovered the overwrite and the clone's original page. This
checks a 4 KiB volume overwrite and 1 MiB file syncs. It does not cover
the [shorter sync intervals](#change-only-the-file-sync-interval) below.

Both earlier installed builds granted 80 MiB on both layouts. The second run used
the default offline Nix package and fixture from the same commit, `67ef41f22`.

| Build | Members (MiB) | First `pwrite` error (byte offset) | Verified after final import |
| --- | --- | --- | --- |
| `0c2830283` | 256, 192, 192 | None | 80 MiB exact |
| `0c2830283` | 512, 64, 64 | `ENOSPC` at 71,303,168 | 68 MiB exact, 12 MiB zero |
| `67ef41f22` | 256, 192, 192 | None | 80 MiB exact |
| `67ef41f22` | 512, 64, 64 | `ENOSPC` at 65,011,712 | 62 MiB exact, 18 MiB zero |

All four cases preserved the volume, snapshot identity and clone. The
[file-only run](../local-fuse-quota/README.md#where-the-second-copy-went)
also failed on uneven members. Each run created a fresh Pool. The offsets
do not isolate the cost of the volume or show a regression between builds.
This checks clean reopen, not crash recovery or
independent placement policies.

### Replay the same reservation with and without a volume write

On the default offline Linux install of `3e9f6fc58`, the uneven Pool
failed to honor the 80 MiB reservation **even with the volume idle**.
Rewriting the whole volume reduced the synced file prefix by another
6 MiB. All three balanced runs recovered all 80 MiB.

For this comparison, vary the [file-grant procedure](#spend-a-file-reservation-beside-a-named-volume)
after the first export. Save the three members. Before starting each case,
restore all three to their original paths and check their SHA-256 hashes
against the saved images. Keep the source attached during file conversion. Either
leave it idle, overwrite and sync the first 4 KiB, or rewrite its full
8 MiB with distinct data, syncing each MiB. Run in that order on balanced
members and in reverse order on uneven members. Export and verify each
case on a fresh import before restoring the images for the next case.
These are variations of the test, not extra CLI options.

| Volume activity on 512, 64, 64 MiB | File synced before `ENOSPC` | Still reserved on reopen | File chunks on both small members | Unused tail on small members combined |
| --- | ---: | ---: | ---: | ---: |
| Idle | 63 MiB | 17 MiB | 1,413 of 4,032 | 20,483,004 B |
| 4 KiB | 63 MiB | 17 MiB | 1,413 of 4,032 | 20,469,884 B |
| 8 MiB | 57 MiB | 23 MiB | 1,275 of 3,648 | 22,039,716 B |

Each failure came from `pwrite` before returning any bytes for the next
MiB. All six final imports verified the synced file bytes, zero remainder,
`space.reserved`, catalog IDs, snapshot identity and every byte of the
source and clone. All exports succeeded. This was not a crash test.

After final export, the [member scan](../local-fuse-quota/README.md#where-the-second-copy-went)
found each distinct 16 KiB file chunk in two framed records on different
members. In the 8 MiB run, placing both copies on the small members used
21,231,300 bytes there beyond one copy per chunk. Every remaining chunk
needs at least one copy outside the large member. Even before framing,
the 23 MiB still owed exceeds the two unused tails by 2,077,532 bytes.
This rules out finishing from those tails alone. It does not measure
reclaimable space or establish the first check that refused the write.

#### Retry the first unwritten page after import

On the same `3e9f6fc58` install, **none of the six retries wrote a
byte**. For each uneven case above, make two independent copies of all
three members after the final export. Check each copy against the input
hashes. Import one copy per trial, verify the prefix and zero tail, and
attach the source volume without writing to it. At the first unwritten
offset, retry the same 1 MiB on one copy and just its first 4 KiB on the
other. Do not release space or request a new reservation.

Both sizes failed with `ENOSPC` from `pwrite` at 63 MiB in the idle and
one-page histories and at 57 MiB after the full volume rewrite. `fsync`
and close succeeded after each refusal. `space.reserved` stayed at 17 MiB
in the first two histories and 23 MiB in the third, from before the retry
through the next import. `statvfs` showed no space for new work. All six
trials exported cleanly and verified the complete file, volume, clone,
catalog IDs and snapshot identity on reopen. A correct balance on disk
does not establish that the owner can spend it.

#### Which check refused the first page?

**One member could not fund the next receipt.** A diagnostic build of
`3e9f6fc58` replayed the three 4 KiB retries on fresh copies of the same
images. It used `tidefsctl/block-volume` in the Cargo dev profile with
logging at the existing decisions. The caller logs, including input hashes,
errors and reopen checks, matched the installed runs byte for byte. The
internal observations below come from that build, not the installed binary.

`reserve_buffered_write` priced a 16 KiB chunk for the 4 KiB write.
`change_buffered_claim` credited the entire unwritten suffix for staging.
Both the remaining protected floor in `PayloadClaim::resize` and other
writers' claims were zero. Charging the grant twice did not cause this
refusal.

| Prior volume write | Buffered claim (B) | Member 1 append bytes left | Short of one receipt (B) |
| --- | ---: | ---: | ---: |
| None | 181,939 | 1,750,248 | 338,640 |
| 4 KiB | 181,939 | 1,759,124 | 329,764 |
| 8 MiB | 166,579 | 1,946,106 | 142,782 |

In `raw_data_append_credit`, all three members were eligible for two
copies. Members 0 and 2 had room for the chunk. Member 1 still needed
2,079,744 bytes for metadata and recovery (`66,551,808 / 32`), 8,575
for a generation marker and 569 for a receipt, or 2,088,888 bytes before
any payload. Even omitting the marker would not cover the reserve.
The failed receipt check set Pool credit to zero. `check_payload_capacity`
returned `PhysicalNoSpace` before choosing targets. The fallback in
`make_raw_grant_append_room` handles a singleton or a complete two-member
mirror, not this three-member Pool.

Choosing another payload pair at retry cannot replace a required receipt.

#### When did the remaining chunks stop fitting?

**After the 8 MiB volume rewrite, changing the file's 47th MiB alone
was already too late.** The first `pwrite` failure came after 57 MiB.
The table uses the saved `3e9f6fc58` images above. A slot holds one
framed copy. Negative margins mean too few slots for the unwritten suffix.

| Prior volume write | First deficit (MiB synced) | Slot margin before → after | Best margin changing only that MiB | First receipt deficit (MiB synced) |
| --- | ---: | ---: | ---: | ---: |
| None | 60 | +44 → −14 | +12 | 62 |
| 4 KiB | 60 | +42 → −16 | +10 | 62 |
| 8 MiB | 47 | +4 → −38 | −20 | 56 |

To reproduce, start at the 80 MiB grant. Match both `TFSPOOL1` copies
by generation and the identical `TFSPRC3` receipt sequence on all three
members. Use the end of each root's receipt on **each** member, including
the one without a root copy. Check that the root's reserved bytes and the
distinct file chunks up to those offsets account for 80 MiB. Match each
chunk's two copies to its receipt targets.

For `n` remaining 16 KiB chunks, subtract the 96-byte terminator and
the metadata and recovery reserve from each append tail. Deduct `569 × n`
bytes on **each** member for receipts. If any member falls short, stop.
Otherwise divide each remainder by 16,652, round down and cap at `n`.
The [margin](../../docs/POOL_WIDE_REDUNDANCY_PLACEMENT_CONTRACT.md#price-the-batch-before-counting-slots)
is the sum minus `2 × n`. All three balanced histories passed this check
through 80 MiB. For example, after the rewrite and 47 MiB of file writes,
the 2,112 remaining chunks needed 4,224 slots. The three members offered
2,112, 556 and 1,518 respectively, or 4,186 in total.

For the best margin, undo only that MiB's 128 payload copies. Hold all
other recorded costs fixed. Try all 2,145 ways to divide 64 chunks among
the three mirror pairs. After the volume rewrite, 18 chunks used both
small members. Moving one copy of each to the large member could recover
only 18 of the 38 missing slots. The small members also spent 404,412
bytes that MiB beyond the file chunks and their receipts.

This calculation assumes no reuse and ignores future manifests, roots,
markers and other publication costs. A positive margin cannot guarantee
completion. A negative margin rules out finishing from those tails at
these prices. The alternatives are arithmetic, not mounted trials.

### Change only the file sync interval

**The balanced Pool also broke its reservation.** Syncing every 16 KiB
write made the next `pwrite` return `ENOSPC` at offset 26,558,464, with
57,327,616 bytes still reserved. The same writes finished when synced
once per MiB or once at the end.

On the `3e9f6fc58` Linux install, start each run from a hash-checked copy
of the same [balanced grant](#replay-the-same-reservation-with-and-without-a-volume-write)
(256, 192, 192 MiB). Verify the empty range. Overwrite and sync the first
4 KiB of the source through ublk and leave it attached. Generate the same
80 MiB of file data in advance. Split each MiB into 64 sequential 16 KiB
`pwrite` calls through FUSE. Vary only the `fsync` interval, in table order.
Time from opening the file for conversion through close, then through
volume detach and Pool export. These are single diagnostic runs, not a
performance comparison at equal durability.

| File sync interval | Successful syncs | Bytes synced | Through close | Through export | Member log growth (bytes) |
| --- | ---: | ---: | ---: | ---: | ---: |
| 1 MiB | 80 | 83,886,080 | 66.409 s | 70.157 s | 224,000,805 |
| End only | 1 | 83,886,080 | 10.014 s | 11.886 s | 181,965,483 |
| 16 KiB | 1,621 | 26,558,464 | 539.107 s | 565.516 s | 500,961,000 |

No short write or `fsync` failure preceded the refusal. All three fresh
imports verified the entire synced prefix, zero tail, `space.reserved`,
catalog and snapshot IDs and every byte of the source and clone. All
exports succeeded. The failed conversion still exited nonzero. This
checks a clean restart, not a crash.

**Where the space went.** After the verification export, compare the
[framed records](#when-did-the-remaining-chunks-stop-fitting) with the
saved grant. The initial record prefixes were unchanged. Sum the advance
to the last frame on each member, including gaps and the volume edit.
Count both copies of each file chunk and content manifest by receipt.
The table gives framed bytes, not device traffic or live space.

| Sync interval | Content manifests by member (bytes, in Pool order) | Transaction manifests (`VLFSPLAN`) | Reclaim queue (`RCLM`) | Extent leaves (`VFSEMPAG`) |
| --- | --- | ---: | ---: | ---: |
| 1 MiB | 5,202,644 / 5,033,684 / 6,396,632 | 18,606,784 | 315,576 | 5,487,708 |
| End only | 164,116 / 369,192 / 205,076 | 458,296 | 1,240 | 1,258,382 |
| 16 KiB | 34,864,456 / 31,809,496 / 39,391,320 | 119,254,400 | 97,110,564 | 55,568,450 |

One final `fsync` did **not** mean one manifest. The 4,096-entry and
5,120-entry content manifests both had receipts before the same next
Pool root. At the other extreme the 1,621 successive manifests cost
`2 × sum(276 + 40 × j, j = 1..1621)` = 106,065,272 bytes, matching the
[whole-grain projection](../../docs/POOL_WIDE_REDUNDANCY_PLACEMENT_CONTRACT.md#price-a-grant-before-the-caller-chooses-when-to-sync)
up to the refusal. These four metadata categories accounted for 75.5%
of log growth in the failed run. The file chunks themselves took
53,985,784 bytes. The third member ended 2,139,361 bytes below the
protected append reserve after allowing for the terminator. This scan
does not identify the first check that refused the write or establish
which records could have been reused in time.

### Reverse the sync intervals on the same grant

**Putting the small syncs last broke the reservation.** On the same
`3e9f6fc58` install, repeat the [balanced replay](#change-only-the-file-sync-interval)
from the original three images for each run. Keep the 16 KiB writes,
their contents, the source volume overwrite and the live attachment.
Plan 710 file syncs in both runs. Sync every 16 KiB for 10 MiB and every
MiB for 70 MiB, then try the opposite order on restored images. Do not
close or reopen at the change of interval.

| Small syncs | Syncs completed | Bytes synced | Reserved after import | Content manifests | Transaction manifests | Total log growth |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| First | 710 | 83,886,080 | 0 | 33,108,720 | 37,320,312 | 324,021,513 |
| Last | 432 | 79,331,328 | 4,554,752 | 147,958,704 | 165,363,328 | 527,563,516 |

The second run finished 70 MiB and 362 more writes before `pwrite`
returned `ENOSPC`. Neither run had a short write or a failed sync. All
exports succeeded. Both new owners recovered the synced bytes, zero tail,
volume and clone contents, catalog IDs and snapshot properties. The second
run still exited 1. This was a clean restart, not a power cut.

The last three columns count bytes as above. Each completed file sync
had one new content manifest and one transaction manifest. Matching both
copies to receipts and checking the [ordered chunk rows](../../docs/design/bounded-metadata-publication.md#derive-transaction-chunk-rows-from-the-file-map)
gave 408,960 references per list across the first run, but 1,846,503
across the shorter second run. Those two manifest types grew by
242,893,000 bytes more in the failed run. All other log growth combined
was **smaller** by 39,350,997 bytes. The third member ended 985,734 bytes
below the protected append reserve after allowing for the terminator.

Even perfect placement could not finish that schedule **without reuse or
a layout change**. The [full payload and receipt budget](../../docs/design/pool-writeback-and-reuse.md#fit-both-manifests-inside-one-grant)
leaves 469,114,280 bytes for everything else. Across all 710 planned
syncs, [putting the small syncs last](../../docs/POOL_WIDE_REDUNDANCY_PLACEMENT_CONTRACT.md#put-the-small-syncs-last)
would copy 3,231,360 references per list. At two copies of 40 and 44
bytes each, the rows alone need 542,868,480 bytes. This is a projection,
not an explanation of the exact refusal offset.

### Spend a grant across the mounted mirror scan limit

**Even with the volume already synced, a complete mirror failed to honor
a 20 MiB grant.** On `71309142a` FUSE returned `ENOSPC` on write 1,230.
The new owner recovered 20,135,936 synced bytes and reported the remaining
835,584 bytes as reserved. Neither member had a selected checkpoint
inventory. This differs from the [tight overwrite run](../power-cut/README.md#bounded-inventory-handoff-on-the-tight-mirror):
the file grows into unwritten space and the volume client makes no more
writes during conversion.

Reproduce with this variation of the [file grant test](#spend-a-file-reservation-beside-a-named-volume):

1. Use two 160 MiB ext4 files and two copies. Keep the 8 MiB volume,
   saved page, snapshot and clone. Call `posix_fallocate` for 20 MiB,
   sync the file and export. Start each trial on verified copies of these
   same two images. Check the entire file reads as zeros after import.
2. Attach the source, overwrite its first 4 KiB via `O_DIRECT` and sync
   that descriptor. Keep it open. Split each distinct MiB of file data
   into 64 sequential 16 KiB writes. Sync each write on one file handle.
3. After success or refusal, close the file, check the volume, detach and
   export. With a fresh owner verify the entire source and clone, catalog
   IDs, snapshot properties, synced file prefix, zero tail and remaining
   `space.reserved`. Export again. Require all 1,280 writes and syncs.

The Linux 7.0.0-44-generic run used a Rust 1.88.0 dev build of `tidefsctl`
with `block-volume`. There were no short writes or failed syncs. All
content and export checks passed, but the incomplete conversion failed
the test. This is a clean restart, not a cut or a release timing result.

**Count retained records, not selector changes.** On each exported
member both `TFRAWSEL` copies at offsets 274,432 and 278,528 named
generation 20. Follow the pointer at byte 16 and each `TFRAWDES`
predecessor at byte 32. All 19 descriptors had zero inventory length
at byte 72. [These are ordinary span seals](../../crates/tidefs-local-object-store/src/store/raw_span_wire.rs).
The [host check](../power-cut/README.md#check-what-the-raw-selectors-name)
on `71309142a` accepted both members as evidence of selection. The
repaired check rejects both. The separate first-selector cut already
checked the length.

Walk the framed records in those spans and the final append tail. Match
each canonical root to its prepared receipt and compare both members.
The pair started with six roots and receipts per member and ended with
2,284 of each. At root 896 the file had consumed 532 chunks. Roots 1,024
and 1,025 **both** showed 596 chunks consumed and 11,206,656 bytes owed.
Counting client syncs instead of births misses the end of the scan window.

At the end of root 2,279's receipt, after 1,224 chunks, each member had
938,685 bytes above the recovery reserve after the terminator. Even
without another manifest or root, 56 more chunks and their receipts
needed `56 × (16,652 + 569) = 964,376` bytes per member. The deficit
predated the refusal by five successful writes. This bound assumes no
reuse. The images do not tell us which scans ran or why none installed.

### Delay the volume sync until after the file writes

**The same file write failed, and this time the block flush failed too.**
Start from fresh copies of the [same two members](#spend-a-grant-across-the-mounted-mirror-scan-limit)
on `71309142a`. Issue the same 4 KiB direct overwrite before the file
writes, but move the block `fsync` to just after closing the file, even
on refusal. Keep the original block descriptor open until that call.

| Observation | Sync volume first | Sync volume last |
| --- | ---: | ---: |
| File chunks at root 896 / 1,024 / 1,025 | 532 / 596 / 596 | 532 / 596 / 597 |
| File writes synced before `pwrite` returned `ENOSPC` | 1,229 | 1,229 |
| Final roots and matching receipts per member | 2,284 each | 2,283 each |
| Bytes above the reserve per member after stopping | 21,533 | 11,513 |
| Block `fsync` | Success | `ENOSPC` |
| First page of source / clone on reopen | New / saved | Saved / saved |

Both block writes returned 4,096. Only the first run acknowledged a
successful flush. The delayed run logged one failed ublk FLUSH. When the
test stopped the carriers, the final backend flush also failed for lack
of space. The owner withheld clean export. Neither run installed an
inventory. Delaying the client flush was **not necessary** for the file
failure. These observations don't identify the blocking claim.

Import hash-checked copies of the stopped pair with a fresh owner. It
admitted `ACTIVE` labels. Verify the catalog IDs and snapshot properties,
20,135,936 synced file bytes, the zero suffix and 835,584 bytes still
reserved. Read all 8 MiB of each volume. The source and clone both
matched the saved page followed by zeros. Export succeeded. A second
owner admitted `EXPORTED` labels and verified the same bytes and balance.
Its export command returned a retryable FUSE drain error. The owner logged
export during cleanup, not a second successful command.

Keep both orders in the [Pool admission test](../../docs/design/pool-writeback-and-reuse.md#drain-accepted-writes-before-the-inventory-scan).
On healthy media require all 1,280 writes and the block flush to finish
if both obligations were accepted. On an injected flush failure, require
an error, no false clean export and exact recovery of acknowledged data.

#### Run both sync orders through recovery

Run each command separately in the isolated guest above. Each creates a
fresh mirror, not a byte-identical copy of the other run's reservation.

```sh
python3 -I -u validation/local-volume-snapshot-identity/run.py "$CLI" --file-grant mirror-first
python3 -I -u validation/local-volume-snapshot-identity/run.py "$CLI" --file-grant mirror-last
python3 -I -u validation/local-volume-snapshot-identity/run.py "$CLI" --file-grant mirror-wide
python3 -I -u validation/local-volume-snapshot-identity/run.py "$CLI" --file-grant mirror-large
python3 -I -u validation/local-volume-snapshot-identity/run.py "$CLI" --file-grant mirror-stream
python3 -I -u validation/local-volume-snapshot-identity/run.py "$CLI" --file-grant mirror-late
python3 -I -u validation/local-volume-snapshot-identity/run.py "$CLI" --file-grant mirror-busy
```

Each case checks a 20 MiB reservation and reads the whole file as zeros.
All but `mirror-late` create the reservation before reopening the Pool.
Issue a direct overwrite **before** filling the file. The first
two cases and `mirror-busy` write 4 KiB. `mirror-wide` writes 128 KiB
of distinct data and `mirror-large` writes 256 KiB. `mirror-stream`
writes five adjacent 256 KiB ranges without a barrier and reads the
whole prefix back directly before the first file write. `mirror-late`
checks that no file or grant exists at import and runs the same burst.
Only after the live read does it create, allocate, sync and check the file.
`mirror-first` syncs immediately. The other cases sync after file close,
even if a file write failed. The same block descriptor
stays open across the file writes. Every 16 KiB of file data gets its own
`fsync`. No case accepts a smaller grant or an early `ENOSPC`.

`mirror-busy` repeats the delayed case with one reader on the same
direct descriptor. It checks the new page on every read, waits 10 ms
after each completion and joins before FLUSH. `BLOCK-READS` counts
successful checks. Scheduling can still leave gaps between requests.

`FILE-CONVERSION` reports bytes returned and synced separately. A fresh
owner checks the synced prefix and the zeros beyond the returned bytes.
It also checks the snapshot properties, catalog IDs, full source and
clone, and the unspent reservation when the two counts agree. If the
delayed flush fails, the test reports whether the old or new image
survived. Neither outcome changes the failed sync into a pass. Require
exit zero and `FILE-GRANT-PASS` in all seven runs.

**The volume-first case now finishes.** On `d17472a76` the dev build
again stopped at 20,135,936 bytes with 835,584 still reserved. After
[sharing the mounted checkpoint check](../../docs/design/pool-writeback-and-reuse.md#drain-accepted-writes-before-the-inventory-scan),
the optimized Linux build completed all 1,280 file syncs, detached
the volume and exported cleanly. The next owner recovered all 20 MiB,
zero outstanding bytes, the updated source and the unchanged clone.
Before removing the exported images, `selected_span` from the
[selector check](../power-cut/README.md#check-what-the-raw-selectors-name)
found a 233,795-byte inventory at generation 16 on each member.
The optimized `d3e19ed43` repeat also passed, with 367,753-byte
inventories. This checks recovery, not timing or a fixed inventory size.

**One silent block writer.** On that same `d3e19ed43` binary, `mirror-last`
returned `ENOSPC` on the file write and the later block FLUSH. Detach
failed. The next owner imported `ACTIVE`, with the old page, 20,119,552
synced file bytes and 851,968 reserved bytes. With [idle export writeback](../../docs/design/pool-writeback-and-reuse.md#drain-accepted-writes-before-the-inventory-scan),
the delayed case passed. The file synced all 20 MiB, the block descriptor
synced and detached, and the next owner imported `EXPORTED` with zero
bytes reserved, the updated source and the unchanged clone. This run
leaves the block queue idle during conversion. It does not test a busy
queue or failure during inventory selection.

**Beyond one preparation pack.** On the same optimized `c66eb0e98`
binary both 4 KiB orders passed. The 128 KiB delayed run stopped at
20,103,168 synced file bytes. The next write and block FLUSH returned
`ENOSPC`, detach failed and the new owner imported `ACTIVE`. It read
the old source and clone, the synced prefix and 868,352 zero bytes still
reserved. Neither member's final selector named an inventory.

With bounded guarded writeback the 128 KiB case spent all 20 MiB,
synced, detached and exported. The next owner imported `EXPORTED` and
verified the whole file, zero outstanding bytes, the updated source and
the saved clone. Both members had nonempty inventories after export.
This does not show that a larger flush can run without delaying FUSE.

**Beyond the shared barrier.** On the [optimized `4a14890e5` build](#wake-a-reader-during-the-first-owner-wait),
repeat `mirror-wide` with 256 KiB instead of 128 KiB for both images.
FUSE returned `ENOSPC` on the next write after 20,086,784 bytes synced.
The delayed block FLUSH succeeded. Cold import found `EXPORTED`, the new
volume data and unchanged clone, the exact synced prefix and 884,736
reserved zero bytes. Neither final selector named an inventory. This is
a failed reservation spend, not a failed block barrier.

With [guarded publication](../../docs/design/pool-writeback-and-reuse.md#drain-accepted-writes-before-the-inventory-scan),
`mirror-large` passed on `d4ab43031` in 456 s. All 1,280 writes synced.
The delayed FLUSH, detach and first export succeeded. The fresh owner
imported `EXPORTED` and verified all 20 MiB, zero bytes reserved, the new
256 KiB prefix, the saved clone and the rest of both volumes. Each final
selector named a 232,779-byte inventory. The optimized Linux CLI SHA-256
was `f39bf88947b72e8746a45dffee3bfca280221d35d66da02d2d8fd0f7c83605e3`.
This case holds one dirty export. It does not show progress if more
writes arrive before the first image drains.

**Cross the drain limit.** On the same `d4ab43031` build, extend both
images to 1,280 KiB. Issue five adjacent 256 KiB direct writes without a
barrier. Read the full range back on the same descriptor before spending
the grant. All five writes and the read passed. FUSE synced 19,906,560
bytes before `ENOSPC`. The delayed FLUSH succeeded. Cold import found
`EXPORTED`, all five new ranges, the saved clone, the synced file prefix
and 1,064,960 reserved zero bytes. Neither selector named an inventory.

`mirror-stream` passed on `7824f4b3c` in 416 s. All five writes and the
live read passed. FUSE synced all 20 MiB before the client FLUSH. FLUSH,
detach and export succeeded. The next owner admitted `EXPORTED` and
verified both 8 MiB volumes, the whole file and zero bytes reserved. Both
members selected a 235,537-byte inventory. The optimized Linux CLI SHA-256
was `78c01661eee410aecbed9d8c284eb690d3bbcd1b6b61f1a06f6dc9a8e108c1ae`.
The grant already existed when the writes started. This test does not
cover a grant issued while the block client holds a larger dirty image.

**Reserve after the burst.** On the same `7824f4b3c` build, move file
creation and allocation to immediately after the direct read. The full
20 MiB grant synced and read as zeros. FUSE then stopped at 19,906,560
synced bytes with `ENOSPC`. The delayed FLUSH, detach and export passed.
Cold import found `EXPORTED`, all five new ranges, the original clone,
the synced file prefix and 1,064,960 reserved zero bytes. Neither member
selected an inventory. This run took 457 s.

On `900abd154`, `mirror-late` passed in 417 s and `mirror-stream` in
408 s. Both runs synced all 1,280 file writes before the block FLUSH.
FLUSH, detach and first export passed. Each new owner admitted `EXPORTED`
and verified the 20 MiB file, zero bytes reserved, all five new ranges,
the rest of the source and the original clone. Both members selected an
inventory in each run (229,339 and 235,685 bytes respectively). Optimized
Linux CLI SHA-256: `14d4a2cd663ebecbbfaf767571612b50471ee369cf7a8512506ab99b8d3796b6`.

**Cost without a reservation.** Use the same two 160 MiB ext4-backed
members and an empty 8 MiB volume. With no file, snapshot or clone,
issue five adjacent 256 KiB direct writes from offset zero, then one
`fsync`. Read back, detach, export and verify on a fresh import. Repeat
on that volume with 24 writes from zero using different data. Time each
burst from the first write through `fsync`, excluding verification. All
runs below passed the read and reopen checks. Each cell lists three
runs in ms. The two builds ran on the same guest; the first pair also
had pilot runs between them.

| Build | Writes | All writes before sync | Slowest write | Sync | Total |
| --- | ---: | --- | --- | --- | --- |
| `7824f4b3c` | 5 | 3.22, 3.27, 3.27 | 0.89, 0.83, 0.92 | 200.11, 179.90, 176.46 | 203.33, 183.17, 179.73 |
| `900abd154` | 5 | 41.45, 42.20, 40.19 | 38.74, 39.61, 37.59 | 19.31, 19.78, 20.44 | 60.76, 61.98, 60.64 |
| `7824f4b3c` | 24 | 27.36, 15.24, 15.97 | 1.67, 0.96, 1.12 | 923.82, 804.43, 784.05 | 951.17, 819.67, 800.02 |
| `900abd154` | 24 | 172.61, 173.39, 175.34 | 40.98, 40.80, 41.78 | 30.88, 31.68, 31.19 | 203.49, 205.07, 206.53 |

Median total time fell from 183.17 to 60.76 ms and from 819.67 to
205.07 ms. The crossing write now waits for the previous publication.
In the longer burst the median maximum rose from 1.12 to 40.98 ms.
An unshipped version that published objects individually took 877.30 ms
with a 152.77 ms maximum in one run. This diagnostic does not establish
p95, mixed-load throughput or parity with OpenZFS.

**One busy export.** On optimized `58efbfab6`, all 42,863 direct reads
returned the new page. The file synced 20,135,936 bytes before `ENOSPC`.
The delayed block FLUSH and detach failed. Cold import found `ACTIVE`,
the old volume page, the synced file prefix and 835,584 reserved zero
bytes. Neither member's final selector named an inventory.

After the owner signaled blocked writeback, all 10,794 reads returned
the new page. The file synced all 20 MiB, FLUSH and detach succeeded,
and the next owner imported `EXPORTED` with the updated source, saved
clone and no remaining reservation. Both members had inventories. The
passing run took 440 s versus 448 s for the failed control. The lower
read count warrants a latency check before and after the dirty page
becomes committed. This test does not time individual requests.

Both orders failed on `tidefs/tidefs@d2c3755d9` (optimized block-enabled
build, Linux `7.0.0-44-generic`, ext4 member files, CLI SHA-256
`60d051f24b850117aac9bcd5cf133e6fdbd14da68700310ed9768b1adb8d88c1`).
FUSE returned `ENOSPC` on the next write in each case.

| Volume sync | Synced file bytes | Still reserved | Block `fsync` | Labels at next import | Recovered page |
| --- | ---: | ---: | --- | --- | --- |
| First | 20,135,936 | 835,584 | Success | `EXPORTED` | New |
| Last | 20,119,552 | 851,968 | `ENOSPC` | `ACTIVE` | Old |

In the second case `volume detach` reported that the final writable flush
did not complete. Both fresh owners verified the file prefix, zero tail,
catalog, snapshot, source and unchanged clone and exported cleanly. The
test still exited nonzero in both cases. These are separate fresh Pools,
so the one-chunk difference cannot be attributed to sync order alone.

#### Recover a partially spent reservation after owner loss

```sh
python3 -I -u validation/local-volume-snapshot-identity/run.py "$CLI" --file-grant mirror-loss
```

Start as in `mirror-late`. Sync 19 MiB of the file in 16 KiB steps,
one step past the previous `ENOSPC`. Sync the block descriptor, confirm
that 1 MiB is still reserved and kill the foreground Pool owner without
closing the descriptor. The attach command must fail. A direct read on
the old descriptor has three seconds to return `EIO` or EOF with zero
capacity. Do not remove the disk manually. Unmount the disconnected
FUSE mount and import the same members in the same boot.

Require `ACTIVE`, a new disk sequence number, exact source and clone
bytes, unchanged snapshot properties and dataset IDs, the synced file
prefix, a zero tail and exactly 1 MiB reserved. Spend that last MiB
without rewriting the prefix. Export and import again. Require `EXPORTED`,
all 20 MiB, zero reservation and the same volume and snapshot checks.
Require exit zero and `FILE-GRANT-PASS`.

On Linux `7.0.0-44-generic`, `2c68b0a97` passed in 404 s. The old
descriptor returned EOF at zero capacity. The next owner recovered
19,922,944 file bytes and a 1,048,576-byte reservation. All 64 remaining
file syncs succeeded. Both members selected a 231,503-byte inventory
after the final export. This tests process loss after acknowledged syncs,
not power loss during a write. Optimized Linux CLI SHA-256:
`933ddcae76fc349f09f53f9f77f8346bc540c9a9f8e43ab68fb3712e47c45c4a`.

### Where the busy reader waits

`mirror-busy` passed on `bb34de897`, but the reader stalled once the
dirty page had been published. Time just `preadv` with a monotonic clock,
excluding the byte comparison and the 10 ms pause. Across 11,475 reads
in a 468 s run, the first minute had 5,729 completions at a median of
197 µs. The seventh had 106 at a median of 558 ms. A single median over
both phases would hide the stall.

Repeat on the same revision with two separate sets of diagnostic timers.
Use the optimized block-enabled CLI, Rust 1.88, Linux `7.0.0-44-generic`
and two 160 MiB raw member files on ext4. All three runs synced every
file chunk, passed the delayed FLUSH, detached cleanly and recovered the
new page and complete file with nothing reserved. Both members selected
inventories.

1. **Reader** (451 s, 10,379 direct reads). Time the mounted arm of
   `PoolVolumeBackend::read_blocks` and each `owner.borrow()` inside it.
   A dirty hit can bypass that arm. During conversion, 747 of 771 visits
   took at least 100 ms. Those 747 spent 340.411 of 340.620 s acquiring
   the owner, including attached filesystem selection. All acquisitions
   **after the first** together cost only 8.57 ms in those visits. The
   median time outside acquisition was 265 µs.
2. **File writer** (449 s, 10,597 direct reads). In
   `SharedPoolDatasetOwner::scoped_file_change_locked`, time the operation
   under the owner separately from the following checkpoint check. The
   2,562 non-sync calls took 164.558 s, the 1,280 sync calls 275.690 s
   and their checkpoint checks 4.350 s. The non-hole loop in
   `checked_pool_content_manifest_entries` checked 819,840 entries in
   155.158 s. That cost overlaps the file operations. It is not extra.

The loop count equals `1 + … + 1280`. Even eliminating that entire cost
would leave long owner turns. An unchanged location also cannot rule out
damage in place. Keep [foreground damage refusal](../../docs/design/foreground-storage-redesign.md#preserve-file-sync-damage-refusal)
and target the first acquisition. These are elapsed times from separate
runs, not CPU profiles or an equal-durability comparison.

| CLI | SHA-256 |
| --- | --- |
| Landed | `55640b79b851495c4a0d49485b3c4097eaac40098a009b512cdb4c70801fe5ce` |
| Reader timers | `11591e1d17c0df1d5e630f15bf1f5dc7fe25a2385d1f8b01d85f71d90f53aae9` |
| Writer timers | `2098a1daa908ec9d09c0b592344724ffbaf3c8fd84a72e43f244e820f4dccc27` |

### Repeat a verified read during a file operation

`3ba472460` lets a mounted reader [borrow a verified plan](../../docs/design/locking-audit-recommendation.md#admit-a-repeated-volume-read-during-a-file-operation)
while a file operation holds the Pool owner. The [runtime](../../crates/tidefs-pool-runtime/src/volume_read_turn.rs)
keeps one plan per import, with two member handles, two paths to the
member files and no pinned raw space between requests. It keeps the
existing boxes for one checked map path and one plain allocation, not
the decoded leaf rows or payload. A repeat skips new handle acquisition
and map decoding. It still reads both copies of every map node, both
allocation receipts and the whole preferred allocation before slicing.
The cost to the writer is a slot check and, if parked, a bounded set
of current index checks. It does not wait for the reader's I/O.

[The mounted backend test](../../apps/tidefs-block-volume-adapter-daemon/tests/pool_volume_dispatch.rs)
requires two reads of a nonzero slice before releasing the owner.
Focused tests also refused a changed receipt, a relocated map, damage
on either member and a dirty leaf. Denying the second raw pin released
the first. These checks exercise the [model](../../proofs/local-root/DirtyVolumeMap.v)
under the Store's generation and positioned-read guarantees.

Run `--file-grant mirror-busy` as above. Count **late** reads starting
at least 120 seconds after the first `preadv` so the earlier dirty hits
do not dominate. Use the lower median and nearest-rank p99. Sum the
elapsed times of late calls lasting at least 100 ms. The loop waits
10 ms after each completion, so faster reads increase the work offered.
Time the entire fixture through recovery. CPU is user plus system for
waited-for children (`RUSAGE_CHILDREN`), excluding the Python verifier.

| Build | All reads | Late reads | Late median / p99 | ≥100 ms, count / time | Elapsed | Child CPU |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| `856b62aa4`, before | 12,275 | 744 | 542,677 / 842,042 µs | 744 / 416.523 s | 549 s | 489.5 s |
| Same base with change | 46,112 | 34,709 | 357 / 585 µs | 69 / 34.040 s | 527 s | 478.8 s |
| `2fb512cbc`, base of landed pair | 11,883 | 734 | 510,005 / 728,699 µs | 734 / 373.841 s | 505 s | 451.1 s |
| `21df738cd`, integrated | 50,342 | 38,974 | 388 / 15,900 µs | 99 / 52.580 s | 623 s | 562.9 s |

The control ran first before integration and last after integration.
The seventh-minute median fell below the 10 ms pause on the landed
build (397 µs versus 600,109 µs before the change).
The longest call still took 2.107 s. Check which requests missed the
offer before extending its lifetime. Keep checkpoint priority and fresh
verification.

**Total cost remains open.** Before integration the run shortened by 22 s.
After integration it took 118 s longer than the control, including
112 more child CPU seconds. These are single runs with different numbers
of reads. Repeat with matched read counts and time the writer separately.
Neither pair establishes file throughput improvement or OpenZFS parity.

All runs synced 1,280 file writes, checked every direct read against the
new page, passed delayed volume FLUSH and exported cleanly. Cold import
found the full 20 MiB file and new page with no remaining reservation.
Both members selected matching inventory offsets and lengths in each run.

| Build | Optimized CLI SHA-256 |
| --- | --- |
| `856b62aa4` | `4c8f38679d4a024a976458b045e68e4573beea24d60d2980e9e6476a1fd15686` |
| Trial tree `55fa4c9496a78b6545636f1cd7968e3c10e9dcc5` | `8aef85375b7f007ef3882b39d6cc33e326e633862a7a92fc7420962458b82253` |
| `2fb512cbc` | `71a51d55ce1182ce22a04f8ba68e2b658ce0d1fda1878f8a04b3250fb7fb05bf` |
| `21df738cd` | `3d2b2122e7e9af6cb5824b8a7620750a9b3bd051f1639b3a2d080b709e76dff7` |

### Hold the number of reads constant

Repeat the [last pair](#repeat-a-verified-read-during-a-file-operation)
with the same binaries, control first. In a diagnostic copy of `mirror-busy`,
signal the direct reader immediately before file syncs 1, 5, …, 1,277.
On each signal wait 10 ms and read the same 4 KiB page once. Do not wait
for the read before issuing the sync. Drain the reader before volume
FLUSH. Time `convert()` separately from the reader join, and `pwrite`,
`fsync` and `preadv` with the monotonic clock. In both runs the reader
finished within 1 ms of the writer or earlier. All 320 reads matched,
all 1,280 writes synced, and delayed FLUSH, export and cold recovery passed.

| Build | Writer | Writes | File syncs | Reads ≥100 ms | Last 160 reads, median / p99 |
| --- | ---: | ---: | ---: | ---: | ---: |
| `2fb512cbc` | 600.069 s | 2.661 s | 597.233 s | 187 | 570,381 / 2,444,111 µs |
| `21df738cd` | 483.383 s | 1.763 s | 481.482 s | 9 | 368 / 553,569 µs |

Matching read counts did not reproduce the longer writer time. It does
not show that the writer got faster: CPU steal accounted for 22,510
of 558,550 ticks on the control and 811 of 434,114 on the changed build.
File syncs accounted for more than 99% of both writer times. In the
changed build the last 640 syncs took 331.437 s versus 150.044 s for
the first 640. Keep that growth separate from the reader stalls.

### Recheck the plan between file operations

**The landed build missed the [stall target](../../docs/design/locking-audit-recommendation.md#recheck-a-parked-plan-between-file-operations).**
Repeat `mirror-busy` with the [same timing rules](#repeat-a-verified-read-during-a-file-operation).
On a matching parked plan the reader now checks the live path and pins
both members under the owner. It releases the owner before verification
and need not reacquire it to select the payload. This removes a second
wait, but the first acquisition can still block behind a file operation.

| Build | All reads | Late reads | Late median / p99 | ≥100 ms, count / time | Elapsed | Child CPU |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Trial on `41854d96e` | 49,963 | 38,482 | 332 / 3,377 µs | 52 / 27.758 s | 565 s | 515.6 s |
| `1d83e9a2b`, integrated | 54,432 | 43,256 | 404 / 7,868 µs | 68 / 40.979 s | 647 s | 578.4 s |

Only the trial beat both 33.941 s on the instrumented build and 52.580 s
on `21df738cd`. The longest integrated read took 1.681 s. Both runs
verified every read, synced all 1,280 writes and passed delayed FLUSH,
clean export and cold recovery of the new page and 20 MiB file. No grant
remained. Both members selected the same inventory in each run. These
runs differ in offered work and intervening commits. They do not show
a throughput win. Check how often a blocked reader misses a new offer
before changing owner admission.

| Build | Optimized CLI SHA-256 |
| --- | --- |
| Trial tree `22df1e8d96ff3ed7dc4fa010909761094649b28a` | `1a455535ba72c0cef1cdae2c7919864c3d6da38853170a1cd3a6525899d2c7e6` |
| `1d83e9a2b` | `faa04cc461ff2576f3cab5e123927c7b7681df59349732d317780936381a3fd8` |

### Wake a reader during the first owner wait

**The [bounded wake](../../docs/design/locking-audit-recommendation.md#wake-a-blocked-reader-when-the-file-owner-offers-a-plan)
passed the 33.941 s stall gate on the integrated build.** Repeat
`mirror-busy` with the [same timing rules](#repeat-a-verified-read-during-a-file-operation).
Registration and the file offer must serialize. With nonblocking slot
checks, the [mounted backend test](../../apps/tidefs-block-volume-adapter-daemon/tests/pool_volume_dispatch.rs)
timed out waiting for the two reads. With the slot lock covering those
checks, the test passed 32 consecutive repeats on each build. Runtime
also checked early notification, withdrawal, release without an offer
and a second contender. A wake alone cannot authorize a read.

| Build | All reads | Late reads | Late median / p99 | ≥100 ms, count / time | Elapsed | Child CPU |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Trial on `450ff7711` | 43,400 | 31,907 | 241 / 495 µs | 21 / 6.992 s | 463 s | 417.1 s |
| `4a14890e5`, integrated | 59,695 | 49,797 | 372 / 14,305 µs | 35 / 14.960 s | 718 s | 615.2 s |

Both runs verified every read and synced all 1,280 writes. Delayed
FLUSH, detach and export succeeded. Cold import recovered the new page,
unchanged clone and 20 MiB file with nothing reserved. Both members
selected the same inventory in each run.

Compared with `1d83e9a2b`, slow late reads took 26.019 s less in total,
but p99 rose from 7,868 to 14,305 µs and the longest read took 2.788 s.
The full run took 71 s longer and used 36.8 more child CPU seconds.
These single runs differ in offered work and intervening commits. Check
writer time and read tails at equal demand before attributing the cost
or claiming a throughput improvement. The stall gate does not measure
OpenZFS parity.

| Build | Optimized CLI SHA-256 |
| --- | --- |
| Trial tree `f4bcef4d6f4806e46c8b930b6f7e50c0f9a7d238` | `423cf752246458effbbed959edcacb81bc28f645fa5feb1776554faf25937d9a` |
| `4a14890e5` | `35e4d13da221ff41703624da8cd9f63eb619175adf394bd9823bb9c1c1bd29b6` |

### Queue pressure before a named FLUSH

Keep the file's selected 1 MiB grant and leave the accepted 4 KiB direct
volume write unflushed. On unequal 32/48 MiB members, a private QA hook
filled the raw append tail under the mounted owner immediately before the
named ublk FLUSH. The owner encoded three reclaim pages with the real
filesystem codec and tried to select them without changing the grant. The
hook supplied pressure and queue rows, not a result; it is not in the stock
binary. Compare the same path with and without the workspace term and one
nearby funded update:

| Accounting and starting credit | Queue selection | ublk FLUSH | Cold reopen |
| --- | --- | --- | --- |
| Old charge, 2,359,266 bytes | Root 7 → 8; 2,224,108 bytes left | `ENOSPC` | `ACTIVE`, old page |
| Fixed charge, 2,359,266 bytes | `NoSpace`; root and both frontiers unchanged | Completed | `EXPORTED`, new page |
| Fixed charge, 2,572,258 bytes | Root 7 → 8; 2,437,100 bytes left | Completed | `EXPORTED`, new page |

The protected floor was 2,310,139 bytes, of which 1,048,576 bytes were
shared conversion workspace. The file stayed all zero with its full grant,
and the clone retained the original page. The ordinary 20 MiB
`mirror-first` and `mirror-last` runs passed on both the unmodified baseline
and the candidate, so neither ordinary run alone distinguishes the fix.
This test does not show that the scheduler can reach the same pressure
without the hook, that earlier serial deletion is funded, or that the
allocator can sustain refill. `ReclaimRunway.UnchangedGrant` verifies the
accounting rule, not the implementation, member prices or physical I/O.

### Retirement pressure before a named FLUSH

Use the same unequal mirror and pending direct write, but start with a
selected indexed queue for 64 unreachable, strictly receipted objects.
A private QA hook padded the short member and called the real filesystem
drain under the mounted owner immediately before named ublk FLUSH. It
compared the exact deletion path with and without the held-writer budget.
The ordinary idle scheduler already defers reclamation while a writer holds
mirror credit; the injected run checks the drain itself, which can also run
from the foreground commit path.

The held floor was 2,310,139 bytes. The table shows the short member's
credit after reserving the pending root turn, before deducting the held
floor. Each arm started at root 8.

| Accounting and starting credit | Retirement and queue | ublk FLUSH | Cold reopen |
| --- | --- | --- | --- |
| Old deletion check, 2,310,354 bytes | Both frontiers +320; 64 retired, root 8; 2,182,226 bytes left | `ENOSPC` | `ACTIVE`, old page |
| Fixed check, 2,310,354 bytes | Neither frontier advanced; no retirement, root 8 | Completed | `EXPORTED`, new page |
| Fixed check, 2,571,986 bytes | Both frontiers +324; 64 retired and dequeued, root 9; 2,441,278 bytes left | Completed | `EXPORTED`, new page |

The file stayed all zero with its full 1 MiB grant, and the clone kept its
original page. An object retirement does not by itself select a queue
update: the old queue remains replayable when the follow-up cannot fit.
[RawRetirement.every_prefix](../../proofs/local-root/ReclaimRunway.v)
checks the no-return space bound on both members. It does not validate the
physical price or I/O, or guarantee that sustained refill can recover space.

### Retirement pressure on one member

Repeat the previous injected comparison on a 32 MiB raw singleton in
VM 104. A 4 KiB direct write has already returned on the mounted owner's
named ublk export. At FLUSH entry the fixture selects an indexed queue
for 64 strictly receipted unreachable objects, pads the raw member and
calls the real filesystem drain. The comparison bypasses only the new
held-writer check and its serial-deletion guard; FLUSH and cold reopen
use the regular carrier paths. The held floor was 2,290,279 bytes.

| Accounting and starting credit | Retirement and queue | ublk FLUSH | Cold reopen |
| --- | --- | --- | --- |
| Budget bypass, 2,290,958 bytes | Frontier +320; 64 retired, root 9; 2,174,606 bytes left | `ENOSPC` | `ACTIVE`, old page |
| Funded check, 2,290,958 bytes | Frontier unchanged; no retirement, root 9 | Completed | `EXPORTED`, new page |
| Funded check, 2,552,202 bytes | Frontier +322; 64 retired and dequeued, root 10; 2,434,224 bytes left | Completed | `EXPORTED`, new page |

The clone retained its original page and the file remained zero with its
full 1 MiB grant. [RawRetirement.member_prefix](../../proofs/local-root/ReclaimRunway.v)
checks the no-return inequality; this run tests its effect on real
mounted I/O and reopen. It is not a power-loss test. On the uninstrumented
candidate both six-copy mixed profiles recovered exact accepted data but
still failed capacity and named admission: first fill 253,231,104 bytes,
first named `pwrite` refused, zero bytes copied in passes five and six.

Pressure CLI SHA-256 `b709a4a0d0e0ad3110e0333118dfef1ab7164e30b2629fa29814c0ee48d558b6`;
short, funded and bypass logs `e0a936f56afa0b90dfa36a0cc48845eba71fb3756cc25a328ed5b07aa4f49110`,
`01f2caa69c0d85610bca37aa835bb0462445682f734d09695a07b9192040699b`
and `02a28b7a63fed64cfbfd5410ca31a1c05c80017f43fc55d6f396a27f2f094637`.

### Check the delayed flush budget at each receipt

**A reclaim update crossed the bound without spending another file
chunk.** Walk both stopped members from the [delayed run](#delay-the-volume-sync-until-after-the-file-writes).
From generation 6 through 2,283, take the offset just past each canonical
root's prepared receipt. Check the BLAKE3 digest of each root and match
each new `VLFSRQI1` body to the reclaim digest in that root. Compare the
four dataset rows, including their reserved bytes, across each step.

For `u` bytes still reserved, evaluate the [protected volume path](../../crates/tidefs-pool-runtime/src/lib.rs)
at `71309142a`. Here `u` is always a multiple of 4,096. On each member
`volume_write_file_floor` charges one framed object and receipt per
accounting block, plus one shared conversion workspace. Give the candidate
all space to the label boundary except the terminator and recovery reserve:

```text
available = 167510016 - receipt_end - 96 - 5225472
floor     = (u / 4096) × (4096 + 224 + 569) + min(u, 8388608)
```

| Root | File chunks | Receipt end | Available | Floor | Difference |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 2,265 | 1,217 | 160,005,565 | 2,278,883 | 2,264,220 | 14,663 |
| 2,266 | 1,217 | 160,019,652 | 2,264,796 | 2,264,220 | 576 |
| 2,267 | 1,218 | 160,199,434 | 2,085,014 | 2,228,280 | −143,266 |

Both members first fall short of **floor plus 793** at 2,266. Even an
empty root body would need 224 bytes of framing and a 569-byte receipt.
At 2,267 the floor alone no longer fits. Neither test recovers before
the last receipt. This is an optimistic bound on a fresh protected append
without reuse. It omits even the block payload. A positive difference
does not prove a flush could succeed. The images don't show which check
returned `ENOSPC` or when a client could have interrupted the owner.

The 14,087 bytes between the first two offsets comprise seven records
totalling 2,856 bytes, the 8,936-byte [reclaim index](../../crates/tidefs-pool-runtime/src/filesystem_reclaim_index.rs),
its 569-byte receipt, the 1,157-byte Pool root and its 569-byte receipt.
Only row 5 (zero-based) of the 256 index rows changed: a new digest and
33 entries instead of 34. Total entries fell from 9,219 to 9,218.
The dataset rows stayed byte-identical.

Across all 2,277 transitions, 1,048 kept the dataset rows and changed
the reclaim digest. In 1,040 of those the entry count fell by one.
Of the first 1,024 roots, six came from the seed, 422 changed the queue
without spending the grant and 596 added chunks. Removing all 1,048
extra roots would still leave `6 + 1229 = 1235` roots at the same file
progress with one root per sync and no turnover. Batching alone cannot
keep that history within
the scan limit. Test the [shared budget at each stop](../../docs/design/pool-writeback-and-reuse.md#keep-the-next-sync-payable-between-reclaim-steps).

### Measure what the queue removals return

**Retiring 30,053,075 bytes added zero bytes to the active append
range.** On each member of each [saved mirror](#delay-the-volume-sync-until-after-the-file-writes)
at `71309142a`, 1,039 one-entry removals retired a sparse file content
manifest and its receipt. [Store](../../crates/tidefs-local-object-store/src/store.rs)
appends a `Retire` record and remembers the old birth. It does not move
the append position back. No selected inventory replaced these spans.

To repeat the count, walk the [root receipts](#check-the-delayed-flush-budget-at-each-receipt).
Use the index named by each root, including the unchanged digest at
root 8 with the early block sync. Derive each [page key](../../crates/tidefs-pool-runtime/src/filesystem_reclaim_index.rs)
from its row digest under the root dataset. Check the BLAKE3 digest and
the count of [42-byte entries](../../crates/tidefs-types-reclaim-queue-core/src/lib.rs).
Compare changed pages between roots with unchanged dataset rows and no
new file chunk. Exclude eight multi-entry removals and the single removal
at root 7 without a pending deletion pair.

Each remaining change removed one `Extent` row with delta −1 and added
nothing. Match its key to the earlier `VFSCMAN2` PUT and the receipt in
both `TFSPDH1` records (prepared and committed with raw retirement). Check
both marker checksums, the manifest length and digest, both target digests
and the original receipt bytes. Match the two `Retire` keys to those PUTs
and the `Delete` to the marker. At delayed root 2,266 this covers the
adjacent frames at `[159651963,159701448)`, written before root 2,263's
receipt. The old frames still occupy their original 49,485 bytes.

| Bytes per member across the 1,039 intervals | Sync volume first | Sync volume last |
| --- | ---: | ---: |
| Prepared and committed markers, two retirements and marker deletion | 2,080,078 | 2,080,078 |
| Queue indexes and receipts | 9,870,867 | 9,874,437 |
| Pool roots and receipts | 1,793,314 | 1,793,314 |
| Other frames including `DRCL` | 946,591 | 949,973 |
| Gaps between spans | 9,948 | 7,589 |
| **Total advance between consecutive root receipt ends** | **14,700,798** | **14,705,391** |

The total includes everything between those endpoints. It is not a
prediction of savings from skipping a removal. Even if each old pair
became usable immediately, 127 pairs in each run did not cover even
the first three rows for their own interval.

**Projection for a different allocator.** Grant it only those 1,039
disjoint ranges. Ignore pins, new framing, control space and the ban on
overwriting replay history. For each range `[a,b)` count complete slots
of size `s` as `max(0, floor(b/s) − ceil(a/s))`, relative to member byte
zero. This tests placement, not current frame sizes or permission to write.

| Per member | Sync volume first | Sync volume last |
| --- | ---: | ---: |
| Whole 4 KiB slots | 6,310 | 6,307 |
| Whole aligned 16 KiB groups of four slots | 851 | 853 |
| 4 KiB slots outside whole groups | 2,906 | 2,895 |
| Whole groups left after taking that many slots in address order | 585 | 583 |
| Whole groups left after taking them from incomplete groups | 851 | 853 |

The last two rows spend the same number of small slots. In the delayed
run both leave 3,412 slots, but only the second can still honor 853 large
requests. Try [both orders on the shared allocator](../../docs/design/pool-writeback-and-reuse.md#reserve-whole-groups-before-splitting-them)
before treating retired bytes as protection for either writer.

### Follow the shared volume map through an overwrite

**Three different volume roots led to the same stored page.** On the
[saved mirror and both sync orders](#delay-the-volume-sync-until-after-the-file-writes)
at `71309142a`, read the volume and snapshot rows from Pool root 6.
Follow the [snapshot descriptor](../../crates/tidefs-pool-runtime/src/snapshot_root_wire.rs)
to the captured source root, not to the current source by name. Follow
each [volume root](../../crates/tidefs-pool-runtime/src/volume_root_wire.rs)
through the [map and sparse leaf](../../crates/tidefs-pool-runtime/src/volume_map_wire.rs)
to block zero. The table gives member record sequence numbers, not keys
or receipt generations. Both members gave the same paths.

| View | Volume root | Map | Leaf | Page |
| --- | ---: | ---: | ---: | ---: |
| Captured source via snapshot record 35 | 27 | 29 | 23 | 25 |
| Live source before overwrite | 33 | 29 | 23 | 25 |
| Clone | 41 | 29 | 23 | 25 |
| Live source after successful block sync | 98 | 92 | 96 | 94 |

For each reference, check the exact key and BLAKE3 digest of the full
body, plus the internal checksum where present. Each key had one body
per member followed by its receipt. Check the receipt's subject, length,
two-copy policy, payload and target digests. Match member indices to
GUIDs, not positions in the target list: both orders occurred. Compare
the full records' payloads and receipts across both copies. Records 27
and 41 held identical 162-byte bodies under different keys, with receipt
generations 4,105 and 4,111. By contrast all three paths used **one** map
key and receipt generation 4,106, leaf 4,103 and page 4,104.

In the early-sync run, the source row first changed at Pool root 8 and
kept the new path through 2,284. The new page contained 4,096 `W` bytes.
The clone and snapshot still led to 4,096 `S` bytes. In the failed late
run, the three rows stayed unchanged through 2,283. This checks stored
references against the reopened bytes, not independent selection, repair
or [different protection policies](../../docs/POOL_WIDE_REDUNDANCY_PLACEMENT_CONTRACT.md#count-policy-references-where-paths-meet).
Unlike the [promotion test](#reopen-a-promoted-clone-after-deleting-its-source-snapshot),
these runs kept the snapshot.

## Scrub equal file and volume pages

Run the [fixture](run.py) with `--equal-payload-scrub` and Python 3.11 or
newer in the isolated guest above. This case flips bits **only in the two
fresh 128 MiB member files** it creates. It requires the current plain,
two-copy layout. It stops if it cannot identify the copies unambiguously.

1. Write and sync one 4 KiB file through FUSE. Export. Find the page once
   per member before writing any volume data.
2. Import, write the same page through ublk, sync, detach and snapshot the
   volume. Export and reimport. With the disk attached, require the original
   occurrence and exactly one more per member.
3. Flip one bit in each occurrence separately. Check all three commands
   with `--json`, reversing their order on the second member. Require no
   change in either damaged-state image hash across the checks. Undo each
   flip, match both original hashes and require all three checks to pass.

| Damaged copy on either member | `pool scrub` | `volume scrub` | `snapshot scrub` |
| --- | --- | --- | --- |
| File | Exit 1, one unreadable block | Pass | Pass |
| Volume | Pass | Exit 1, corrupt mirror target | Exit 1, corrupt mirror target |

All four faults matched this table with the installed `47f11c544` default
Nix package on Linux `7.0.0-44-generic`. After clean export and reopen,
the file, live volume page, following hole and snapshot properties matched.
All three scrubs passed. The separate `--promote-mirror` case also passed.
Neither run left an owner, mount or ublk disk. The fixture restores bytes
itself. It does not test repair, power loss or different dataset policies.

| SHA-256 | Value |
| --- | --- |
| Installed CLI | `eb7d8e2ab38fa27f0477146233f3b51b99da7bf739e560b463ba72f73f1d9a66` |
| Runner | `0976bef84e842aada7e54cfe0ad0e9a77fc02bdd15a8776075c21afd53ae4cdf` |
| Equal page log | `43b5bf0adba82b9ce052955dfcffb088147a237b5d52a33767506d586dd2315b` |
| Promotion log | `101e04858262e7c33150133fc87b78ecd9cf75a19de68f3e84871a0a0fac072b` |

## Integrated Linux run on c7fbe3dd4

All four cases passed with the default Nix package and [runner](run.py)
from `c7fbe3dd4d979f9b60ec6a2dc8612a1ec4bdde8e`. Each ran on Linux
`7.0.0-44-generic` with fresh ext4-backed member files, a private mount
namespace and a fresh `/run/tidefs`. No `tidefsctl` process or ublk disk
remained after any case. The [offline metadata helper](../../apps/tidefsctl/src/commands/offline_pool.rs)
left empty directories under `TMPDIR`.

| Case | Result | Log SHA-256 |
| --- | --- | --- |
| Default | Three distinct snapshot IDs and the expected rollback bytes after rename | `2d49f436039523cb13dd612377d956e8f584c3853e73ba652bd92f5264ee51ba` |
| `--promote-mirror` | Both refusals and both volumes' data and IDs after reopen | `6d7a77bb91e1d0227b5cd3578c06f831636b3f1cdc8a932b1b911228a0aea657` |
| `--rename-boundary mounted` | Refused 256 bytes, accepted 255, restored the saved page | `d33952af519460dda17c897f83097e220d64e11237907fc17b2b83fc418b4218` |
| `--rename-boundary offline` | Same result with explicit devices | `54005346e8c13e5a67875c885480d623db4630439395c640358dd637d597fd26` |

Installed CLI SHA-256 `a18dc97aceb4e08aec428165e88d896a3eb272feac384d9e827b4b3f580ef031`.
Runner SHA-256 `4078e6af75efe7d5dc09ac47ecf005dbb6c5bf4f5e859f94aa53ba358f5781d8`.

## Reopen a promoted clone after deleting its source snapshot

Run the [same fixture](run.py) with `--promote-mirror` in the isolated
guest above. It creates a `replicated=2` Pool on two fresh 128 MiB files.
Each write below is a 4 KiB page followed by `fsync` on a ublk device.

1. Write two distinct pages to the source at offsets 0 and 4 MiB. Detach,
   take a snapshot, create a clone and read both pages through the clone.
2. Replace the first page in the clone. Promotion must fail while the
   clone is attached. Detach it. Verify the source is unchanged, then
   replace its page at 4 MiB. Now the clone must retain the saved page
   even after the snapshot disappears.
3. Require snapshot destruction to fail because the clone still depends
   on it. Check the catalog IDs and snapshot properties. Promote the
   detached clone, destroy the snapshot and verify both surviving IDs.
4. Export, wait for the owner to exit and import again. Require the same
   two names and IDs, with no snapshot. Read both pages and adjacent
   zeroes through new attachments. The source must have only the second
   change and the clone only the first. Detach and export cleanly.

The mirror and default identity cases passed on Linux `7.0.0-44-generic`
with the installed `1fcd0f3c5` CLI. The mirror run checks logical data and
identity. It does not show which physical objects were shared or prove
[mixed-policy protection](../../docs/POOL_WIDE_REDUNDANCY_PLACEMENT_CONTRACT.md#keep-shared-bytes-protected-after-promotion-or-rollback),
repair or crash recovery.

| Artifact | SHA-256 |
| --- | --- |
| CLI | `191e883f17b2087786e1e5d0e55e4dcebbad111b67c674b057e9abce1760fdad` |
| Mirror log | `ba2b54368a49ec384138ea23989eff35fb301dbf3704fd343efd5b6480443da0` |
| Default log | `4bd933e6f4e37179804aed8e310498ff47a4f73bdb6105f8aeb4144b9c04718e` |

## Refuse an overlong snapshot name on source rename

Run both [catalog rename](../../docs/design/bounded-metadata-publication.md#a-dataset-move-has-different-costs)
cases in the isolated guest above. Each invocation creates a fresh member.
A broken build may publish a catalog that another reader refuses to open.

```sh
python3 -I -u validation/local-volume-snapshot-identity/run.py "$CLI" --rename-boundary mounted
python3 -I -u validation/local-volume-snapshot-identity/run.py "$CLI" --rename-boundary offline
```

Keep the volume names short. Set `tag` to 247 ASCII `s` bytes. The catalog
checks the final component **including** `@` and the tag, not the Pool name.

| Volume | Bytes in `volume@tag` | Required result |
| --- | ---: | --- |
| `source` | 254 | Create and read the snapshot. |
| `renamed` | 255 | Rename succeeds and preserves the snapshot. |
| `renamed2` | 256 | Refuse before publishing any change. |

The [runner](run.py) saves an empty snapshot and a long-tag snapshot after
a synced write. It overwrites the live volume again before renaming it.
The 256-byte rename must fail with the catalog's invalid-name diagnostic.
A busy volume, missing owner, parser error or failed export does not count.
The 255-byte rename must succeed. Both operations must preserve the volume
and snapshot IDs and the live bytes. Only the successful rename may change
the paths and `snapshot.source`.

`mounted` checks each result immediately and after reimport. `offline`
exports before each rename, uses `--devices` and imports again to check
the result. Both cases finish by rolling back to the long-tag snapshot and
reading the saved bytes and adjacent hole through a fresh ublk attachment.

The [CLI](../../apps/tidefsctl/src/commands/dataset.rs) validates the two
volume operands. [Snapshot parsing](../../apps/tidefsctl/src/commands/snapshot.rs)
checks the source and tag separately. Neither can check all affected catalog
rows. In [DatasetCatalog::rename](../../crates/tidefs-dataset-catalog/src/lib.rs),
validate each derived destination in the existing collision pass, before
deleting anything. At that boundary also compare the complete catalog
encoding before and after refusal. A whole-member hash across export and
import is not a substitute for that comparison.

### A fixed package refused the invalid rename

Both modes passed with the [offline-installed package from
`tidefs/tidefs@04260319`](../offline-transfer/README.md#offline-verified-04260319)
on packaged Linux `7.3.8` in separate disconnected VMs. The 256-byte rename failed
with the catalog's invalid-name diagnostic. The same Pool reopened,
preserved the volume and both snapshot IDs and properties, and returned
the original page and adjacent hole through ublk. The 255-byte rename
succeeded, then survived export and reopen; the snapshot still restored
its original page. Catalog tests separately compared the complete
encoded catalog before and after each refusal, including a 4097-byte
derived descendant. These tests do not repair previously affected media.

| VM console | SHA-256 |
| --- | --- |
| Mounted | `03e47b35dfcbd82f199f961b9940b0bd3d1180ec2b311d09253eeb83dba6cbfa` |
| Offline | `89f4d787d64d13fb7458640710a9c2afd4697b908031c1c7bf3e1c96d986250f` |

### A successful rename blocked the next import on 1fcd0f3c5

Both commands above failed on Linux `7.0.0-44-generic` with the installed
CLI (SHA-256 `191e883f17b2087786e1e5d0e55e4dcebbad111b67c674b057e9abce1760fdad`).
Each used a fresh 128 MiB file on ext4, a private `/run/tidefs`, FUSE and
ublk. Mounted and offline `volume rename` both returned **0** for the
256-byte component. The fixture stopped there as intended.

Four diagnostic runs on fresh Pools made just one rename each, then tried
a new foreground import. They used the same CLI and setup:

| Derived component | Mounted rename | Offline rename |
| --- | --- | --- |
| 255 bytes | Reopened, verified both snapshot IDs and the volume ID, live bytes, rollback and hole | Same |
| 256 bytes | Live listing retained the snapshot ID, export succeeded, next mount failed | Rename succeeded, next mount failed |

Both failures reported `snapshot authority lineage could not be inspected
during reopen`. The [filesystem](../../crates/tidefs-local-filesystem/src/lib.rs)
checks snapshot lineage before deciding whether a snapshot belongs to that
filesystem. A volume rename can therefore prevent **filesystem** access.
The failed opens establish loss of access, not destruction of payloads.
Do not skip the lineage check or drop the snapshot to make import succeed.

### Recovery on copies after a failed import

Two more `1fcd0f3c5` fixtures reproduced the 256-byte rename and the
lineage failure, one per rename mode. After the failed owner exited and
the mount and attachments were gone, each test set aside the member and
made two copies. Only one copy at a time occupied the original path.
Each copy matched the failed member's SHA-256 before use. The original
hash stayed unchanged throughout.

On all four copies, offline `volume rename` with explicit `--devices`
changed `renamed2` back to `source`. Nothing changed the tag. Two fresh
foreground imports each checked the volume ID, both snapshot IDs and
properties, live data and the adjacent hole. The second import rolled
back to the long tag on one copy and to `@saved` on the other. Fresh
ublk reads returned the synced page or zeroes respectively, followed by
zeroes in the next page. Both results survived another export and import.

This is a test of a single file-backed member with a known, vacant
original name. It does not qualify repair of other catalog defects or
authorize changes to the only copy. Rollback here tests retained data
on disposable copies; it is **not** part of restoring access. Do not
silently shorten names or ignore invalid rows on open.

The fixed [offline-installed `tidefs/tidefs@04260319` package](../offline-transfer/README.md#offline-verified-04260319)
also reversed both cases. `tidefs/tidefs@9aee41c3` seeded the mounted and
offline failures. The new package refused to mount each affected Pool.
An explicit offline inverse rename succeeded on copies with a vacant
original name. It refused `dataset already exists` on a separate copy
where the original name had been taken; the listing was unchanged. Each
successful reversal preserved the live volume ID and both snapshot IDs and
properties. Both snapshot payloads and the adjacent hole survived rollback,
export and reopen on their respective copies. The original copies stayed
byte-identical.

| Fixed-package reversal console | SHA-256 |
| --- | --- |
| Mounted origin | `924e17cbb931b0c8481a882d44c731240c808fa1a7428821d0a541d420384979` |
| Offline origin | `eab58c039b62c5fb8969009d011e3501be973ffb26cb16c067fce52331c4cc4a` |

Reversal log SHA-256, mounted-origin then offline-origin:
`8b51040a25a5694d7d6402ddbd8166cd054eb8c2d6b2980a0f0a619df5d05438`,
`36ab9a84ded5690b4fbfae4f60661cc7e54fb39d21ef6fc7bdd8c4aaa83ee9d0`.
