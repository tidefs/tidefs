# Complete new-file preparation on Linux FUSE

Run the normal release binary first, on a disposable Linux host with FUSE:

```sh
sudo python3 validation/local-write-preparation/run.py /path/to/tidefsctl /var/tmp plain
```

The fixture writes 384 KiB to a new child file and overwrites 4 KiB in the
root. It checks both byte strings after file and directory fsync, export, and
reopen. For the causal check, use a **disposable** source copy of each revision:

```sh
python3 validation/local-write-preparation/instrument.py /path/to/source-copy
# Build tidefsctl from that copy with cargo build --release --locked -p tidefsctl.
sudo python3 validation/local-write-preparation/run.py /path/to/instrumented/tidefsctl /var/tmp overlap
```

Use `serial` with the baseline. Both modes pause on entry to the same
encoder, then start the unrelated root write and fsync. `overlap` requires the
root to finish before the child closes; `serial` requires the root to wait.
Both check exact bytes after reopen. The injected wait is absent from the
normal build. This is not a test of concurrent Pool publication, power-loss
recovery, or throughput.

Add `--child-sync fsync` or `--child-sync fdatasync` to the `plain`, `serial`,
or `overlap` case to test explicit sync on the open child file. The child
reports the sync reply separately, and the fixture does not let it close
until that reply is checked. In `overlap`, the root must sync before the
held child sync can reply, and both files must still match after reopen.

Add `--sparse` to `serial`, `overlap` or `plain` to write the child file at
offset 160 KiB rather than zero. After reopening, the fixture checks the
zero prefix, the exact nonzero data and the leading hole via `SEEK_HOLE` and
`SEEK_DATA`.

Run `serial --extents four` on the baseline and `overlap --extents four` on
the candidate. Both hold the encoder on a chunk shared by two extents. Only
the candidate lets the root sync before release. `serial --extents five`
checks that five extents still use the guarded path. Reopen checks both
files, including the full-chunk hole. The `split`, `shared-chunk`, and
`partial-separated` layouts exercise two extents under `--extents`.

Run `serial --extents overwrite` on the baseline and `overlap --extents
overwrite` on the candidate. A 384 KiB overwrite of an existing file must
let the root sync before release only on the candidate. `serial --extents
overwrite-partial` keeps encoding under the owner. Use
`--extents overwrite-chunk` to test an aligned interior chunk instead of
the whole file. Reopen checks the untouched prefix and suffix too. Use
`--extents overwrite-chunk-zero` with `serial` on the baseline and `overlap`
on the candidate to hold an allocated chunk's zero overwrite at encoding.
After reopen it must still report as data. `overlap --extents
overwrite-hole-zero` leaves a zero-written hole unallocated and checks the
adjacent changed data after reopen.
Use `serial --extents overwrite-large-chunk` on the baseline and `overlap
--extents overwrite-large-chunk` on the candidate to replace one aligned
128 KiB chunk at 512 KiB in a 768 KiB file. `serial --extents
overwrite-large-full` checks that replacing the whole 768 KiB still uses
the guarded path. Use `--extents overwrite-disjoint` with `serial` on the
baseline and `overlap` on the candidate to replace two separated 128 KiB
chunks. `serial --extents overwrite-disjoint-unaligned` checks that a
partial chunk in the batch keeps it guarded. Both cases check that an
untouched chunk remains a hole after reopen. Use `--extents overwrite-tail`
with `serial` on the baseline and `overlap` on the candidate to replace a
complete 64 KiB EOF chunk. `serial --extents overwrite-tail-partial` leaves
part of that chunk untouched and must still wait. Both check exact bytes
and file size after reopen. `--extents append-aligned` uses `O_APPEND` to
add 64 KiB after a chunk boundary. Use `serial` on the baseline and
`overlap` on the candidate. Use those same modes with `--extents
append-unaligned` to append 64 KiB within the short final chunk on a raw
singleton. The same modes with `--extents append-unaligned-crossing` test a
96 KiB append across one boundary. `append-unaligned-wide` appends 224 KiB
across two boundaries. Use `serial` on the old build and `overlap` on the
candidate. `serial --extents append-unaligned-over-limit` crosses a third
boundary and still waits. Reopen checks the exact prefix and appended bytes.

Use the encoder gate with `--extents append-sparse-tail` to append across
a short committed hole. Use `serial` on the baseline and `overlap` on the
candidate. `overlap --extents append-sparse-tail-wide` checks the three-chunk
path and verifies that the final all-zero chunk stays a hole.
`plain --extents append-sparse-tail-zero` checks that an
all-zero replacement leaves the old tail sparse while the new chunk has data.

With `instrument.py SOURCE --append-decode-cut`, the same cross-chunk
case holds the predecessor checksum and decoder instead of the encoder.
Run `serial --extents append-unaligned-crossing --child-sync fsync` on the
baseline and `overlap` with the same options on the candidate.

To hold the actual predecessor payload `pread64`, build the existing
`validation/local-read-progress/stall.c` with `cc -shared -fPIC -o stall.so
stall.c -ldl`. Pass `--member-read-gate /absolute/path/to/stall.so` to the
same `serial` and `overlap` commands, using uninstrumented binaries.
The gate ignores small receipt and manifest reads and matches the exact
raw member.
For `append-unaligned-crossing`, add `--manifest-gate first` or
`--manifest-gate second` to hold that read of the predecessor manifest
instead of the chunk. Use `append-unaligned-over-limit` with the receipt
gate as the guarded control.

With the same member read gate, `--extents overwrite-interior-chunk` patches
64 KiB in the middle of a committed 128 KiB chunk. Compare `serial` on the
baseline and `overlap` on the candidate. `overwrite-interior-crossing`
does the same for two materialized chunks. `overwrite-interior-wide` fully
supplies the middle chunk and patches two old ends. Compare `serial` on
the baseline and `overlap` on the candidate, with `--manifest-gate first`
or `--manifest-gate chunk-receipt` to hold the left predecessor receipt.
`overwrite-full-middle` supplies the middle and patches the two ends in
three separate writes. Use the same receipt hold and compare `serial` on
the baseline with `overlap` on the candidate. The three-partial control
still waits.
`overwrite-full-middle-sparse` leaves an untouched hole before the fully
supplied chunk. Use the same receipt hold and verify that the hole is still
unmapped after reopen.
`overwrite-paired-full-first` and `overwrite-paired-full-last` put the full
replacement before or after the paired predecessors, across a hole. Hold
the first partial chunk's receipt with `--manifest-gate chunk-receipt`.
With `--manifest-gate first`, `overwrite-three-full-left` and
`overwrite-three-full-right` each fully supply two chunks and leave one
partial. Use `serial` on the baseline and `overlap` on the candidate.
`overwrite-three-separated` reaches the same bound with two patches in
one old chunk, an untouched hole, and two full replacements after the hole.
`overwrite-three-partials` still waits. Reopen checks the bytes and the hole.
With `overwrite-interior-chunk` or `overwrite-interior-crossing`, add
`--manifest-gate` to pause the second read of the predecessor manifest.
Use `--manifest-gate first` to pause the initial manifest read instead,
including for `overwrite-interior-chunk`.
Use `--manifest-gate receipt` or `--manifest-gate receipt-second` to hold
the first or second read of its exact placement receipt instead. The fixture
finds its offset before arming.

For `overwrite-interior-crossing`, `overwrite-chunk-prefix`, or
`overwrite-chunk-suffix`, `--manifest-gate chunk-receipt` holds the receipt
of the predecessor chunk at the start of the overwrite.
Reopen checks the whole file, including the untouched bytes on both sides.

Use the encoder gate with `--extents overwrite-interior-hole` to patch a
committed hole. `plain --extents overwrite-interior-hole-zero` checks that a
zero-only patch leaves the hole unmapped after reopening. Use the member read
gate with `--manifest-gate second` to hold this overwrite's manifest read.
For a patch that crosses from a hole into data, use the member read gate with
`--extents overwrite-interior-hole-crossing`: `serial` on the baseline and
`overlap` on the candidate. `overwrite-data-to-hole` reverses the order;
its `-zero` variant checks that the zero suffix leaves the hole unmapped.
Use `--manifest-gate second` to hold the second manifest read for either
ordering instead of holding the chunk read.

`--extents extend-sparse` writes 64 KiB at
2 MiB after a chunk-aligned EOF. Use `serial` on the baseline and `overlap`
on the candidate. `serial --extents extend-sparse-unaligned` still waits:
the old short final chunk changes length. Reopen checks the exact prefix,
the new data, and the gap with `SEEK_HOLE` and `SEEK_DATA`. Use `serial`
on the baseline and `overlap` on the candidate with `--extents
extend-disjoint` to add a second, separated extent at 1 MiB. Both gaps must
remain sparse on reopen. `overlap --extents extend-disjoint-partial` uses
the same check for a partially written wholly new interior chunk.
Use `--extents extend-mixed` with `serial` on the baseline and `overlap` on
the candidate for a batch replacing a full predecessor chunk and writing
past EOF. Reopen checks the replacement, the old bytes on either side,
and the sparse gap. With `--member-read-gate` and `--manifest-gate first`,
use `extend-tail-prefix-full` for a write that fully replaces one old chunk
and ends inside the short tail, followed by a sparse extension. Use `serial`
on the baseline and `overlap` on the candidate. `extend-tail-prefix-partial`
leaves old bytes in the earlier chunk and still waits on the candidate.
`extend-tail-paired` patches both an earlier chunk and the short old tail
before extending across a sparse gap. Use `serial` on the baseline and
`overlap` on the candidate. `extend-tail-paired-wide` touches four chunks
but fits below 512 KiB because the final chunk is short. Use `serial` on
the baseline and `overlap` on the candidate; `extend-tail-paired-at-cap`
fills the final chunk and still waits. Reopen checks exact bytes and holes.
`extend-tail-paired-full-old` fully replaces one old chunk, patches an
earlier chunk and the short old tail, then extends into a short new chunk.
`extend-tail-paired-full-old-untouched` leaves the old tail unwritten, but
preparation still enlarges it. Both use `serial` on the baseline and
`overlap` on the candidate. The `-third-partial` case needs another old
chunk read and still waits. Reopen checks exact bytes and holes.
`extend-tail-pair-within` patches an earlier chunk but grows only within
the old short tail. Compare `serial` on the baseline with `overlap` on the
candidate. Reopen checks the old tail, the unwritten zeros between the
old EOF and the new patch, and the exact new EOF. Adding another partial
old chunk (`extend-tail-pair-within-three`) still takes the guarded path.
Replacing that entire earlier chunk (`extend-tail-pair-within-full-old`)
needs no third read. Use `serial` on the baseline and `overlap` on the
candidate, with the same exact reopen checks.
`extend-tail-mixed-earlier` patches an earlier chunk and writes across a
sparse gap without touching the old short tail. Compare `serial` on the
baseline with `overlap` on the candidate. `extend-tail-mixed-earlier-wide`
and `extend-tail-mixed-earlier-separated` use the same comparison with
two new chunks, one short. The untouched old tail counts toward the
byte cap. The separated case checks both gaps on reopen.
With the same gate,
`extend-mixed-partial` holds the actual predecessor manifest read for one
partial old chunk plus a sparse extension. Use `serial` on the baseline and
`overlap` on the candidate. `extend-mixed-two-partial` adds a second
partial old chunk before a fully supplied short new chunk. Use `serial`
on the baseline and `overlap` on the candidate.
`extend-mixed-same-chunk` patches two separated ranges in one old chunk
before extending the file. With the same gate, use `serial` on the baseline
and `overlap` on the candidate. Reopen checks the bytes between the patches
as well as the sparse gap before the extension.
`extend-mixed-three-patches` uses all four extent slots: three patches in
one old chunk and one sparse extension. Use `serial` on the baseline and
`overlap` on the candidate. `extend-mixed-three-split` moves the first
patch to a different old chunk and uses the paired path. Both check exact
bytes and hole placement on reopen.
`extend-mixed-full-before-partial` and `extend-mixed-partial-before-full`
replace one old chunk in full and patch another before a sparse extension.
Use `serial` on the baseline and `overlap` on the candidate with the same
manifest hold.
`extend-mixed-paired-full` patches two old chunks and supplies one full new
chunk after an untouched gap. Compare `serial` on the baseline and `overlap`
on the candidate with `--manifest-gate first`. The `-wide` case adds a fourth
touched chunk, reaches the 512 KiB preparation limit, and still waits.
`extend-mixed-paired-two-new` and `extend-mixed-paired-two-new-separated`
fit four chunks below the limit because the last chunk is short. Use
`serial` on the baseline and `overlap` on the candidate. The separated
case checks that the gap between the new chunks stays sparse.
`extend-mixed-paired-old-full` fully replaces the middle old chunk while
patching the other two and extending into one short new chunk. Compare
`serial` on the baseline and `overlap` on the candidate. The
`extend-mixed-paired-old-third-partial` control leaves old bytes in the
middle chunk and still waits. Both check exact bytes and holes on reopen.
`extend-mixed-paired-prefix-gap` leaves the
new chunk's prefix unwritten. Use `serial` on the baseline and `overlap` on
the candidate. Reopen checks exact bytes, including the zero prefix, and
the hole before the new chunk.
`extend-mixed-new-shared` and `extend-mixed-new-separated` add two new
extents in one or two new chunks. Use `serial` on the baseline and `overlap`
on the candidate with the same gate. `extend-mixed-new-wide` touches three
new chunks and still waits. Reopen checks bytes and the holes between
separate chunks.
With the same gate, `extend-aligned-crossing` is one contiguous write
starting in the last full old chunk and ending past EOF. Use `serial` on
the baseline and `overlap` on the candidate. `extend-aligned-crossing-earlier`
starts one chunk earlier and fully replaces the last old chunk. It now also
overlaps; use `serial` with a baseline predating that change. Reopen checks
exact bytes and that neither write creates a hole.
`extend-aligned-crossing-with-patch` adds an earlier patch in the same old
chunk. Use `serial` on the baseline and `overlap` on the candidate.
`extend-aligned-crossing-with-prior-chunk` puts that earlier patch in a
different old chunk and must still wait. Both check exact bytes after reopen.
`extend-aligned-crossing-gap` adds a later extent beyond a hole. Use
`serial` on the baseline and `overlap` on the candidate. The `-wide`
variant exceeds the preparation limit and must still wait. Reopen checks
the exact bytes and both ends of the hole.
Use `--extents extend-tail` with `serial` on the baseline and `overlap` on
the candidate to replace a short predecessor tail with a full chunk and
add new data beyond a hole. `serial --extents extend-tail-partial` leaves
old tail bytes in place and must still wait. Reopen checks the exact prefix,
tail, sparse gap, and new bytes.
Use `--extents extend-suffix` with `serial` on the baseline and `overlap` on
the candidate for a 64 KiB suffix starting 96 KiB inside a wholly new chunk.
Reopen checks the zero prefix and both touched chunks. `serial --extents
extend-suffix-over-limit` writes 448 KiB at the same offset and stays guarded:
the 96 KiB zero prefix puts preparation over the byte limit.
Use `--extents extend-shared-chunk` with `serial` on the baseline and
`overlap` on the candidate for two separated writes in the same new chunk.
Reopen checks both writes, the zeros between them, and the leading hole.

`overwrite-paired-short-eof` supplies two full middle chunks and patches
the two ends of a 448 KiB file. With `--manifest-gate first`, compare
`serial` on the baseline and `overlap` on the candidate. The `-full-edges`
case instead supplies both ends in full and patches the middle chunks.
The `-third` case needs three old chunks; `-at-cap` has a 512 KiB image.
Both still wait. Reopen checks the exact file bytes, including the short tail.

Run `ready-serial` on the instrumented baseline and `ready-overlap` on the
instrumented candidate to pause two 384 KiB encodes at once. The baseline's
second encoder holds the owner; on the candidate `pool status` still reports
current counters while both are paused. Release the primary encoder first: its close and
fsync must finish and expose its exact bytes while the other close is still
paused. Release the remaining encoder, then verify every file after reopen.

With `--queue-cut` on the instrumenter, run `siblings-overlap`. Hold two
attached encoders and a third close at its queue entry. The primary still
syncs. Release the second encoder: it publishes and syncs before the first
is released. The third close then gets the freed credit while the first is
still held. Run `siblings-serial` on the one-credit baseline: the second
attached close must wait, but the primary can still sync. Both cases verify
the exact files after reopen.

Use the instrumenter's `--queue-cut` option with `fifo-baseline` and
`fifo-ordered` to pause an older attached close after it drops the Pool
owner. Release the active encoder, then start a newer eligible close on a
different child. The baseline lets it pass; the ordered build keeps the credit
for the older waiter. The primary can still sync its own file before the
waiter resumes. `fifo-ordered` fills both attached slots before queueing
the waiter. Verify every file after reopen.
