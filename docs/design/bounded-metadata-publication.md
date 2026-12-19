# What one rename should cost

**Design target, not a shipping claim.** Move `left/a` over `right/b` in
one mounted filesystem. Hold the replaced file open. The next sync must
preserve both parents, link counts and held contents, even if a directory
splits. Growing another dataset should not make this operation revalidate
or encode that dataset. A volume FLUSH in the same Pool should get the same
benefit at the catalog boundary. Neither operation renames a dataset.

## Where unrelated work enters today

| Boundary | Code to follow | What to count |
| --- | --- | --- |
| Mounted rename | [Namespace mutation and acknowledgement](../../crates/tidefs-local-filesystem/src/lib.rs) and [directory rows](../../crates/tidefs-local-filesystem/src/directory_table.rs) | Separate checks on the two names, ancestor walk and inode updates from `force_commit` and `finish_mounted_sync`. A counted tree in memory does not bound the cost of publication. |
| Filesystem commitment | [Manifest encoding](../../crates/tidefs-local-filesystem/src/encoding.rs) and [page writer](../../crates/tidefs-local-filesystem/src/persistence/manifest_pages.rs) | `encode_transaction_manifest` visits the logical rows. The page writer can reuse matching pages but still walks the encoded image and emits a reference for each page. Count bytes built, compared, hashed and written separately. |
| Pool validation | [Runtime](../../crates/tidefs-pool-runtime/src/lib.rs) and [catalog](../../crates/tidefs-dataset-catalog/src/lib.rs) | `validate_catalog_root_types` calls `get_by_id` for each typed root. That lookup materializes entries for a linear scan. For `n` datasets and `n` roots this can do quadratic work. Count calls and rows visited on actual sync paths. |
| Pool publication | `encode_pool_root` and [shared decoder](../../crates/tidefs-pool-runtime/src/pool_root_wire.rs) | The encoder serializes the catalog and iterates typed roots. Faster lookup alone leaves a linear write. Include reservations, reclaim references, marker size, temporary clones and retained predecessors. |

These are source-level costs, not measured latencies. First remove the
nested scan wherever a complete check remains necessary. Traverse the
catalog once, join against ordered roots by ID, and mark each matched root
exactly once. Reject duplicates, kind disagreements and unmatched rows on
either side. This takes `O(n log n)` comparisons with an ordered map and
`O(n)` marks. Reuse an existing bounded index when available. This is a
full-check baseline for import and comparison, not the steady-state design.

## Publish the changed paths

Use the existing small inline forms. When the complete next encoding no
longer fits its owner's byte budget, grow that index alone. Start with
copy-on-write ordered pages for the large case. Share checked range descent,
byte accounting, split planning, ordered cursors and exact reference checks
where their input contracts match. Keep the keys and invariants below with
their owners. No common mutable table spanning every layer.

1. **Directory and inodes.** Seek by raw name within each parent. Carry the
   old bindings, inode identities, generations, ancestor checks, timestamps,
   links and any last-link hold into one atomic delta. A no-op needs no new
   pages. For a real change, apply the combined edits to each leaf once.
   Preserve the [directory representation](../../proofs/local-root/DirectoryRepresentation.v)
   across promotion, splitting, merging and demotion. Resume listing in the
   admitted view by counted descent or a validated continuation, not a
   physical slot in a page that can split. A hard link is not a unique name
   for an inode.
2. **Manifest.** Give each change a stable row identity independent of its
   byte position. Preserve the required logical order; never use hash-table
   iteration order as the transcript. Authenticate child key bounds, counts,
   order, role and exact immutable references up to the selected root. A
   missing row is proved by the enclosing interval, not a failed read. A
   flat digest of a variable-length byte stream cannot simply be replaced by
   hashes of the edited pages. Either demonstrate exact transcript equivalence
   or change the commitment and all consumers together, including native
   readers, cold verification and send/receive. Charge any remaining full
   transcript pass. Reusing the data pages alone does not meet the bound.
3. **Pool.** Separate ordered names from records keyed by stable dataset ID.
   The ID record binds kind, lifecycle, policy, canonical name edge, typed
   root and accounting. Keep a large value behind an exact reference. A file
   commit updates its ID path, not its name index. A concurrent volume update
   touches another ID path. Merge only after validating both read sets against
   the same selected parent. Preserve the ordered replay and sync boundaries.
   Page other growing vectors too, or include their full cost. Select one
   bounded root committing these indexes and the necessary control evidence.

For each tree, group edits by parent and encode the union of affected paths
bottom up. Share common ancestors once. Charge every sibling inspected for
redistribution, every separator change, split, merge, proof and additional
root. At height `h`, `k` point edits have at most `k × h` original path
visits before sharing. This is **not** a bound on output pages. Use the
[occupancy argument](foreground-storage-redesign.md#bound-split-growth-with-occupancy)
only for layouts satisfying its premises. For variable keys, reserve slot,
separator and prefix-expansion bytes. Spill oversized values and prove the
minimum fanout after worst-case expansion. Bound sibling work per level or
refuse that plan. Include temporary pages, pins and the old graph in the
[publication quote](pool-writeback-and-reuse.md#keep-every-accepted-write-payable).

### Derive transaction chunk rows from the file map

**Store the chunk reference once.** For the current one-chunk-per-index
layout, let the filesystem transaction commit to the exact file map and
the number of chunk rows it supplies. A rename that leaves the file data
alone should keep that reference. A write should change the affected paths,
not append a second flat list. This is a design for the filesystem, not a
rule for volume maps, Pool receipts or either carrier.

**What can be derived?** In the [mounted writer](../../crates/tidefs-local-filesystem/src/persistence.rs),
the content row (role 4) precedes the chunk rows (role 5). The owning inode
row ends the run. For each validated non-hole mapping in strict file order,
emit the following [logical row](../../crates/tidefs-local-filesystem/src/encoding.rs):

```text
role 5, reserved 0, dataset-scoped key(inode, chunk birth, absolute chunk index),
checksum of the encoded chunk
```

Use the [filesystem keyspace](../../crates/tidefs-local-filesystem/src/object_keys.rs).
Never substitute the file's current data version for a retained chunk's
birth. Skip omitted sparse indices and explicit holes, not written zeros.
Check lengths, order, EOF, reserved fields and hole encoding before skipping
anything. Keep the existing refusal for duplicate keys across the transaction.

**What cannot be derived?** Two maps can name the same chunk key and
checksum but require different placement generations. Keep the authenticated
map, including lengths and receipt generations. Check the exact Pool evidence
and payload independently, including any [dedup redirect target](../../crates/tidefs-local-filesystem/src/send_receive.rs).
Neither a row match nor a cached page transfers placement authority. A
receiver must validate and bind its own placements. For several slices of
one frame, use the [span rule](#count-a-frame-once-per-mixed-span) below.

**Lookup.** Keep small maps inline. For a tree, authenticate each child's
absolute index range and **number of emitted rows**. To find the row at
zero-based position `i`, subtract counts of preceding children and descend
one path. Scan one bounded leaf. For example, a left child containing a
hole and one data chunk contributes one row, so position 1 starts in the
right child. Counting logical slots would miss it. After filling the hole,
the right child starts at position 2 without changing its keys or bytes.
A missing or invalid required page fails the lookup. It never means end of
run. A full walk must still visit every required page in order.

[`ChunkProjection`](../../proofs/local-root/MountedManifestConstruction.v)
checks lookup against the flat run, refusal on a failed path, unchanged
suffix rows after an edit and the generation counterexample. It assumes
correct counts and authenticated pages, not a particular encoder. A separate
enumeration covered 86,016 lookups: five slots each absent, hole, retained
or new, every split, every row and end position, with no failure or one
unreadable root or child. Counting slots instead of emitted rows got 5,120
of 21,504 fault-free lookups wrong.

**Check against installed bytes.** On the [three saved runs](pool-writeback-and-reuse.md#fit-both-manifests-inside-one-grant)
from `3e9f6fc58`, derive each key from the root dataset's file map. Match
the key, index, birth and receipt generation to the stored chunk and its
receipt. Re-encode the ordered role 5 run using the map checksums. All
1,527,111 rows in 1,702 transactions matched byte for byte. Of those rows,
1,519,346 used an earlier birth, including 4,096 of 5,120 with just one
final sync. These were dense prefixes, not a mounted sparse or fault test.

**Cutover.** Use the flat run as a comparison oracle. Regenerating it for
the current signature still hashes every row. To remove that work, change
the commitment and its readers together under the [unreleased authority policy](../UNRELEASED_AUTHORITY_POLICY.md).
Select the map, inode, grant accounting and transaction root together. Keep
the predecessor pinned through selection and any surviving snapshot. Never
fall back to the flat copy on a failed read. Reject the design if preserving
order, detecting duplicates or retiring references still requires a full
file scan on an ordinary one-chunk edit. Count that work through export and
cold recovery, not just at `fsync` return.

#### Count a frame once per mixed span

Overwrite the middle 4 KiB of a dense span backed by frame `A` with a
short frame `B`. The three slices now read `A, B, A`. The right slice
still needs its original offset into `A`. Punch the left slice and the
order becomes `B, A`. **Neither edit releases `A`.** Even a change in the
order of dependencies need not change which frames the span holds.

For the [plain local prototype](foreground-storage-redesign.md#select-file-ranges-not-a-serialized-allocator),
keep each file frame within one aligned 128 KiB span. Keep a dense span
in its parent slot when possible. For a mixed span:

1. Walk its at most 32 units in logical order. Build a local table of exact
   frame references in order of **first use**. A data unit records the
   table index and source unit within that frame. Keep holes distinct from
   charged unwritten ranges. Neither adds a frame. Keep grant ownership,
   byte boundaries and written zeros in the selected mapping.
2. Authenticate the table and mapping together. Validate the order, offsets,
   lengths and exact binding for each reference. Reject unused entries,
   conflicting births for one key, bad indices and missing frames. Count
   table entries, not slices, for the transaction walk. Read or verify a
   frame once only within the [same checked view](../../proofs/local-root/SharedFrame.v).
3. Rebuild the table for the **whole affected span**. Compare old and new
   dependencies by identity, not table position. Acquire new holds before
   selection. A dependency leaves the live span only when no slice in the
   prefix, replacement or suffix still names it. Retire the predecessor
   through the normal pin checks. Snapshots, clones, readers and other
   owners can still prevent reuse. Do not credit physical space on this
   comparison alone.

With a linear search, 32 distinct frames take at most 496 comparisons to
build the table. No file-wide hash table or sort is needed. Two bytes per
unit for the index or state and source offset cost 64 bytes. With the
[trial reference sizes](foreground-storage-redesign.md#bound-the-metadata-work-for-a-fixed-read-window),
the table and mapping use `128 + 64 + 32 × 104 + 224 = 3744` bytes,
leaving 352 bytes in a 4 KiB frame.
This is not a fit proof. Charge the remaining fields and exact grant edges
before choosing the encoding. If they do not fit, fund a bounded child or
reject the plan before admission. Do not truncate authority. A frame shared
across spans would need separate accounting. Do not concatenate tables
and assume globally unique keys in that case.

[`Span.exact`, `first_use` and `last_use`](../../proofs/local-root/FileRangeReplacement.v)
check the dependency order and removal rule given validated slices and
exact frame equality. An independent enumeration used five units, each a
hole, unwritten, `A` or `B`, and every same-length replacement of each
nonempty interval. Of 1,855,488 edits, 230,502 changed first-use order
without changing membership. Comparing only the removed and inserted
slices would have dropped a still-needed dependency in 121,116 edits.
These are model cases, not mounted failures.

#### Read mixed slices from exact singleton frames

A Linux test used a real raw Pool on a disposable regular-file member.
The selected dense file supplied a 128 KiB frame. The test appended a
receipted 4 KiB frame without changing the selected file. An in-memory
table used the old frame on both sides of the replacement and listed that
frame once. The resolver used the existing quoted raw dependency reader.
It checked the Pool, member, births and placement generation, then checked
the authenticated frame before using any slice.

| Requested data | Distinct frames | Quoted positioned reads | Quoted bytes |
| --- | ---: | ---: | ---: |
| Whole mixed span | 2 | 8 | 137,676 |
| Replacement alone | 1 | 4 | 5,350 |
| One retained 4 KiB unit | 1 | 4 | 132,326 |

These are debited bounds, not a syscall trace or latency measurement.
The resolver refused one byte less than the quote without spending
credit. It also rejected out-of-order frames, an invalid source offset,
and conflicting births. Damaging the retained right slice failed the
whole-span and left-slice reads. Reading the replacement alone still
returned exact bytes because that request did not depend on the old frame.
This distinguishes a missing dependency from a request that does not use it.
After restoring the byte, cold reopen recovered the same selected root,
file and snapshot. The test did not select a mixed map or exercise reclaim.

This path saves a full-chunk rewrite only if the writer can select the
mixed map. It still needs whole-frame authentication on a read that uses
any retained slice. Charge that cost. Do not retain both a flat manifest
and a mixed tree as independent authorities. The next selection trial
must bind the map and its distinct frame dependencies in the signed root,
retain the old frame until its last live and snapshot use, and reject
unsupported views before mutation. Keep the existing format unchanged.

On the experiment branch, run the Linux library test
`mixed_span_trial::mixed_span_resolves_exact_raw_frame_slices`.
The existing `FileRangeReplacement.v` model passed compilation and kernel
checking. It does not prove that the reader or a future encoder refines
its rules.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Test-only fixture | `9d1e8988af9d015ca6b98a21c1d25a19f2d4c67a` |
| Linux test executable | `0346ee1de620a0ab07ebd792588e8f2b09f1f618066af684c645a1e02510e101` |
| Focused Linux test log | `38e7e87f327d6b02f22b3b4c0c901db31c94b87ae9e5a13c5c4640c3de87c192` |
| Rocq 9.3 compile and kernel check | `34a7a665604341dac9b2d5f157cc2faddd9d43e7a05bf4e29c0325b8615487c9` |

#### Select one digest-bound mixed span offline

A Linux library test used the existing signed filesystem publisher on a
private 64 MiB raw member. The predecessor contained a dense 128 KiB file
and a snapshot. The candidate kept the original frame for both unchanged
slices and staged a new 4 KiB frame for the second page. The test decoder
recognizes this one layout; the ordinary decoder refuses its pointer.

The file's versioned content key names a fixed-size pointer. The signed
transaction also names the map by a dataset-scoped key derived from its
full digest. The map binds the unit offsets and both exact frame births.
Recovery recomputes the map key, verifies both frames, and compares the
expected row list with the signed transaction. A 64-bit framing checksum
alone does not bind the map's contents to the selected root.

| Offline case | Result |
| --- | --- |
| Wrong map key, no seal barrier credit, or one byte short of the append quote | Refused before the raw append frontier moved |
| Sealed prepare, no root selection | Cold reopen returned the original root, file and snapshot |
| Existing publisher selected the staged root | Cold reopen returned the exact changed file and unchanged snapshot; the retained data frame had not moved |
| Selected map, new frame, or retained frame damaged in turn | Read-only reopen refused; restoring the bytes restored the exact successor |
| Writable reopen of the experimental selected root | Refused with the test decoder's read-only policy |

The leaf carries 4,096 data bytes in a 4,140-byte content record before
outer framing. The funded prefix cost 11,608 bytes with one charged
positioned write and one charged data barrier. This is the seal quote,
not the full publication cost or a count of physical writes. The existing
whole-frame checkpoint test also passed with a 137,711-byte seal quote.
That control uses a two-span file and a different map shape; the numbers
are diagnostic, not a matched comparison.

The fixture calls the Pool publisher and normal cold-open path with a
Linux test-only decoder. It does not expose a product format, exercise a
mounted `fsync`, or simulate a power cut during a selector write. Before
carrying this into a writable path, prove that replacement plus retirement
spends bounded credit across repeated edits. Share the authenticated map
with allocation and recovery; do not make a second writable layout. The
first mounted comparison must check exact snapshots and replay, then
repeat the paired append census under the same guarantee as OpenZFS.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Test-only fixture | `9b63ac5a68e79950f0aa6fb3bfb39f2e1036b0b8` |
| Linux test executable | `b50405f7d4ea8c2c44b4a5bbfde521a8c1d27404185e4683163d026dedb3caed` |
| Mixed-span tests | `c05bb3d8183f2bcbae5b5934977877ad811d99a80722717cc45f1274cf6b8a67` |
| Whole-frame checkpoint control | `cfe5b37b13f4635da48c4b92285cc28097870d03ab02100f0b3e6aeee570dfc5` |

#### Keep a replaced frame until its snapshot releases it

The offline singleton fixture selected three 4 KiB edits of one dense
128 KiB span, at units 5, 1, and 5. It rebuilt each map from its selected
predecessor and listed direct frame references in first-use order. The
map lengths were 380, 508, and 508 bytes. The third edit replaced a row
rather than extending a chain. All three new data records contained only
4 KiB of file data. The retained frame locations did not change during
the selections.

The fixture used the existing snapshot operation after the first edit.
After the third edit, the authenticated reclaim walk found the first
short frame and its map only through that snapshot. The current file and
both snapshots read back exactly on a cold reopen. In a separate arm,
the existing snapshot deletion removed the first snapshot. Cold reopen
then found the old map and short frame in the durable reclaim queue.
The original dense frame and the current short frames were still
protected. The obsolete short frame was still present on the member.

This test establishes when an object can enter the reclaim queue. A
[separate drain and checkpoint test](#drain-released-objects-before-reopening-the-append-window)
distinguishes that step from reuse.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Test-only fixture | `1c16d1aa87c1651717bcd92381e25e4a596dcb7f` |
| Linux test executable | `cf480895aa73ab3ddaf03be1db7271ea3989d777665a21bc2840f91cc8e3ab43` |
| Three focused Linux tests | `cfd6cb5d4db0dd92b4eeb90897bb346a06975cc64b36ca53d98c46ec3d53e0c3` |

#### Drain released objects before reopening the append window

On the same disposable singleton fixture, bounded idle reclaim removed
the released short frame and map from the raw index. Cold reopen found
neither object nor its queue entry. The live file and surviving snapshot
read back exactly. Keeping the snapshot instead preserved both objects
and its exact file data. The idle drain used no raw span checkpoint.

| Idle drain arm | Entries completed | Data append credit before and after |
| --- | ---: | ---: |
| Snapshot retained | 0 | 64,242,701 → 64,242,701 bytes |
| Snapshot deleted | 3 | 64,225,674 → 64,217,312 bytes |

A separate pressure test filled and retired 21 fixture-owned Data
objects, then tried the same 1 MiB append in both arms. With 485,838
bytes of credit, the Pool refused the 1,049,293-byte demand without
moving the raw record frontier. The existing idle checkpoint raised
credit above 61 million bytes in both arms. The retry wrote into a range
that overlapped a retired fixture payload. The physical-range check
and exact cold read confirm that the new window was spendable. The
released short frame did not supply the tested space by itself.

This test covers one checkpoint on synthetic pressure in a Linux test
library. It does not show bounded turnover under ordinary mixed-span
writes. Require repeated checkpoints and exact recovery under real file
and snapshot churn, without relying on fixture-owned filler.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Test-only fixture | `bccf485efc242bf4baccb88f428e9fd3692c89ed` |
| Linux test executable | `208b9f3b15a0d518fdc931db5f27fd95e6088c649851f5622fec8cf5ec351930` |
| Five focused Linux tests | `b0bfb147f8fe74c20304c403b5efd7d50a343d21263b4db428ed6da574e1b4fe` |

#### Charge retained reads before sealing the mixed-span checkpoint

The offline singleton experiment uses the publisher's remaining read
budget to verify retained frames. The builder can debit that budget
through the quoted dependency reader, then the publisher must fund the
prefix readback from what remains. Repeated edits also charge the
selected mixed pointer and map to the same staging balance.

| Staging step for one dense-span edit | Quoted requests | Quoted bytes |
| --- | ---: | ---: |
| Check the selected Pool predecessor | 6 | 2,201 |
| Verify the retained 128 KiB frame and its receipt | 4 | 132,326 |
| Read back the sealed prefix | 1 | 11,608 |
| Total | 11 | 146,135 |

A budget short by one request or one byte refused before the append.
The test exercised both a shortage at the retained-frame check and a
shortage at the final seal. In the first case, no retained-frame credit
was spent. In the second, the already charged reads stayed charged.
A damaged retained frame also stopped the append. All three refusal
paths left the selected root and raw record frontier unchanged.

Exact funding sealed the prefix. Read-only reopen recovered the exact
predecessor when the selection was withheld, and the exact edit when
the existing publisher selected it. Both cases kept the snapshot.
The Rocq balance model checks the separate bounds on requests and bytes
assuming the quoted costs cover the reads.

These counts are staging charges, not syscall counts. The
[inline envelope follow-up](#fund-the-selected-inline-filesystem-envelope)
adds the selected filesystem root and inline transaction manifest to
this balance.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Experimental publisher and fixture | `6fb8473976b618ded08a2c548bf94016878a8cd4` |
| Five mixed-span Linux tests | `fe348e72723be94aa06236293943f4be7ac7cecd45504967aa2887d994985dac` |
| Whole-frame checkpoint control | `1dd5fb9b5ce13385533165795374ab89321b8c11009f3d4ac6dd851ff5430279` |
| Object-store alias and failed-readback control | `53d4004d98f0d5fd6bee234cd476ab6c78ec50dafef0290b05f8ec0bd68d17fb` |
| Rocq model check | `ed46a11788f877409055154985e2b504c7c5f29c2b015a4e0371a6d6149114dd` |

#### Fund the selected inline filesystem envelope

The held Pool owner reads the exact typed filesystem root from its
replacement capture. The fixture checks the root reference digest,
semantic generation, and authentication record. It then uses the existing
filesystem manifest authenticator on the inline object. Both reads debit
the same staging balance. The seal uses the manifest returned by that
read, rather than a copy obtained before admission.

| Part of the tested edit | Quoted requests | Quoted bytes |
| --- | ---: | ---: |
| Typed filesystem root and inline manifest | 6 | 3,032 |
| Pool predecessor, retained frame, and prefix readback | 11 | 146,135 |
| Total charged before selection | 17 | 149,167 |

An envelope budget short by one request or byte returned no usable
predecessor. Damage in either the selected root or manifest stopped
the read. The refusal checks left the selected root and raw record
frontier unchanged. With exact funding, the seal used the remaining
budget. The cold reopen checks still recovered the exact selected
file and snapshot bytes.

The fixture declines paged manifests. Transaction vacancy checks,
metadata inheritance, and final selection are outside this staging charge.
The [dense-source follow-up](#verify-the-dense-source-once) adds the
initial layout and receipt reads. The mounted writer and media format did
not change. The Rocq model checks conservation of the supplied budget;
it does not establish that each filesystem read is charged.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Offline fixture and authenticator | `a8f67fbb16897edfb2d80021059044e1a65811ae` |
| Linux test executable | `662cd9c86eb5638ff04ad2ede3d439abe2a1cf71c9e7a28a0aa72637a0247aa1` |
| Five mixed-span Linux tests | `c830d0d8f7d9785c899bd508d483d7450ee6e2a045b38c5419dfe923dd54a5a7` |
| Whole-frame checkpoint control | `6b1e81fb2738109f9ee86405fcc63ff8c14454f8f2bcc4b923670d24555e3c5b` |
| Existing manifest-page control | `ec370e9df703704c594461dd75dbfee8335554047db7f46377b6d1224c663c91` |
| Rocq model check | `b6f2185f73bfe5c8d1b4cbfa0b94c4737b309cba667db657d823b5f56709fdb0` |

#### Verify the dense source once

The first mixed edit now reads the signed one-row layout and observes
its exact indexed placement receipt without reading the data body. The
receipt supplies the birth for planning, not authority to seal. Before
sealing, the publisher reads and verifies the retained 128 KiB frame
against the planned birth and signed checksum. This removes the prior
full frame read from source planning.

| Part of the tested edit | Quoted requests | Quoted bytes |
| --- | ---: | ---: |
| Signed layout and receipt-only source plan | 4 | 1,795 |
| Full retained frame verification | 4 | 132,326 |
| Inline envelope, source plan, and entire staging balance | 21 | 150,962 |

A short source-planning budget or a mismatched signed row refused before
append. With damage confined to the frame body, the source plan still
returned the same birth, but the seal refused the damaged frame. The
seal also refused a candidate that named the wrong receipt digest.
Both refusals preserved the selected root and append frontier. Exact
funding still reopened the selected file and snapshots byte-for-byte.

These quotes exclude transaction vacancy and inherited metadata reads,
paged manifests, and final selection. They do not measure throughput.
The ordinary mounted writer and media format did not change.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Offline publisher and fixture | `0a5ee8c367f529b9e8c9773252c9d5437ce97d5e` |
| Linux test executable | `8c53127deac7e4ec7786f852a85a324da9d485ea25354146be799742b7e3283d` |
| Five mixed-span Linux tests | `421658fa2f5a1ad88e8b056e486a196769c8ba1e31660774d2d06a3944a610bc` |
| Whole-frame checkpoint control | `6518660d76249ac99e878dbb7b982d1c049d4c0193a2427af17b54c28011a782` |
| Store alias and failed-readback control | `7b4085a0846b938debab3df9f8b3e684c630587694d62da4613519aa97057ce1` |
| Rocq model check | `cc44f516228733442080b90b0c74445efe6c466cdb53ddfaee8b95e373312a9d` |

#### Refuse an occupied mixed-span transaction identity

The offline fused builder proposes one successor transaction ID. Under
its settled singleton owner, it checks that both indexed slots for each
staged metadata key are empty. It does not read an occupied object or
search for another ID. The prefix seal checks the same slots again before
issuing the append.

The filesystem fixture refused both a complete payload and receipt pair
and a payload without a receipt. Neither refusal advanced the raw record
frontier or wrote a candidate under the next transaction ID. Cold reopen
returned the original file and snapshot byte-for-byte in both cases. The
Store control also refused a receipt without a payload. Its vacancy check
issued no member reads. With vacant keys, the mixed edit still sealed and
selected normally. The existing ordinary transaction path still skips an
occupied key and finds the next eligible ID.

This removes the serial retry from the experimental path. It does not
bound all inherited metadata or content reads for an arbitrary filesystem.
The tested draft reused the authenticated predecessor rows without a
counted Store read. Paged predecessor manifests remain out of scope, and
the mounted publisher and media format did not change.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Offline publisher and fixture | `605bf92311b815e08a34672fe665c4ebf597e8e5` |
| Linux filesystem test executable | `3c40b865a36e3eb9cedbdc8b7fcc833ef037cc250e8dc544a3cf7cd316800677` |
| Five mixed-span Linux tests | `4decedf64b85a84356f462ee70c7cc5795469c5e62bd1d5f13a3bd96c329558c` |
| Ordinary transaction retry control | `b814550634215ea28c6a533e4725e4b35f29dc2e1d223e60790ee57ca286211a` |
| Whole-frame checkpoint control | `7fcee0faf9717ff006b0e440ae7475c1ceb487e5bebd85f4098c619c911ca76e` |
| Store split-slot and failed-readback control | `c846311a8a41f80f34d1b6856b2321661059f8ee6ed8422d6eff3ffa9b23d153` |
| Rocq model check | `cc3b61f2bd579a2c45e8af87ef17388547b67f33a264941ab4346808364c0373` |

#### Keep clean file rows without a fallback read

The offline fused builder uses the edited file's checked rows and inherits
unrelated nonempty files only when their clean inode matches the authenticated
predecessor and their signed rows are available. The builder has no content
fallback and cannot fetch unstaged metadata. The ordinary writer keeps its
existing read and retry behavior.

In the two-file fixture, the builder carried forward the second file's exact
layout and data rows. It neither read those objects during the draft nor
included them in the prefix write. Marking that file's content dirty, changing
its inode bytes, or withholding the authenticated predecessor declined the
fused attempt. Each refusal left the selected root, append frontier, and write
credit unchanged. The earlier vacancy refusals still passed. Cold reopen
verified both files and their snapshot bytes.

The accepted two-file edit used 21 quoted read requests and 151,314 bytes of
credit before selection. That covers the inline envelope, source plan, and
staging for this fixture. It does not bound the builder's CPU work for a large
namespace or cover a paged predecessor, mounted writes, or final selection.
The Rocq model checks that an unplanned nonempty inode requires clean,
matching inode authority and inherited rows.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Offline publisher and fixture | `6b008e348c102fdd11eedf4eb56ef0c625b96d12` |
| Linux test executable | `3e2e16e3089f74edc699fd319d349ece814c847183c4705d7f1d0e91c80676ff` |
| Five mixed-span Linux tests | `a6a6e5ab48f1df1c99ea21cdd8dd84e827469350fdf2d2fe9dcb3711cf67e329` |
| Ordinary transaction retry control | `6257fd5d87cfbf81fea8ca6616806277971efe736c60cdc399f36b04b23e4a22` |
| Whole-frame checkpoint control | `04d6ebbbbbd9bb85b916e369b10d8f84f591b47793e441315099984bcea3a839` |
| Rocq model check | `fd680f66c328956df7761b86f6839791c39ee7fbdbb4a324040af45a1be0cee6` |

#### Bound the inline draft before encoding

The offline fused builder checks the namespace before serializing it. It
quotes at most 28 metadata objects, leaving four of the Pool's 32 staging
slots for the mixed leaf, pointer, mapping, and typed root. That quote is a
conservative object count, not the number of records written. It also caps
the inode allocation bitmap at 512 bytes, requires inline directories and
no extended attributes, and limits snapshot strings and manifest rows.
The ordinary publisher imposes none of these experimental restrictions.

The builder tries the extent-map lock without waiting and holds it through
map encoding. It caps the extent IDs, deferred frees, and mapping entries
before encoding. It declines multilevel maps and refuses an encoded map
that would need multiple objects. The prefix seal still checks the exact
object and byte charges before issue.

On disposable Linux media, the builder selected an edit with a quote of
28 metadata objects and next inode ID 4,096. Cold reopen returned the exact
file and snapshot bytes. One over either cap, oversized snapshot strings,
a map with 33 extents, and a busy map lock all declined without spending
write or barrier credit or advancing the append frontier. The accepted
case quoted 22 read requests and 153,490 bytes before final selection.

This limits the inline draft's work. It does not qualify mounted admission,
writable recovery, or sustained refill. The mounted test must account for
both the staged dependencies and final selection without spending the
predecessor's room. See the backlog's shared singleton space refill result.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Offline builder and fixture | `d905cbcd4d2ffd0701cf1dd5e389741bda3d39b7` |
| Linux test executable | `82b772ab930beb161d02ab27d39988f7c4cc836cd83b4606924ece5ce2e91226` |
| Five mixed-span Linux tests | `52c5f10fc162766e2fe143ce0dfcb9828693973262d01690ccf8d918fe97ab97` |
| Ordinary transaction retry control | `f5e9bb70a7da1cc6abf11ce30eb4c36495f0f9160b1d4e0acf92e659d65fe1a4` |
| Whole-frame checkpoint control | `93ce1dd46206e5dcbf2d2f7faf70593f023efaf624ae2b393fbaced8e0d3aea9` |
| Rocq object reserve check | `eee6c3ee8858e928eb84a873c28e4b0fcfeafa33b297ab64da220290e66e1b5e` |

#### Admit the mixed-span prefix and selection together

On the quiet raw singleton, one exclusive Pool owner now checks the staged
prefix and the selecting append together. Before staging, it prices the
exact typed-root reread and canonical selector I/O, checks the combined raw
window and receipt-generation range, and leaves the existing recovery and
payload holds untouched. The staged stop header counts as I/O; the selector
reuses its physical space. The existing final reread and selector still
verify the sealed evidence. The two effects have separate durability points.

On disposable Linux, a held Pool claim left enough space for the staged
prefix but not the selecting pair. The combined path refused without moving
the append frontier. Under the same hold, the split control staged the
prefix, refused selection, and reopened the original files and snapshot.
The combined path also refused a staging-only I/O grant and grants short by
one read request, read byte, write request, write byte, or barrier. The
exact grant selected the new root and cold reopen verified both files and
the snapshot. It charged 33 read requests (155,036 bytes), five write
requests (15,133 bytes), and three data barriers after source planning.
These are grant charges, not syscall counts or a throughput comparison.

This test does not qualify mounted custody, writable recovery, selector
crash cuts or sustained refill. The ordinary publisher still uses its
existing path.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Offline combined admission and fixture | `951ace50d10b8824071a74fc0ff56407054a6b90` |
| Linux filesystem test executable | `eeffa25557224b44d59d574119c3aebd24026ec6bc55085892b1ff1c699d534f` |
| Five mixed-span Linux tests | `946676d0453bc5a0f931635d635e9852e2f34e46f876455691e22895b4f1c1c8` |
| Ordinary transaction retry control | `2d4169bdc9f375fd870ec9208fce6ce7b86b457dbaabb90652b2b53949fa3fc8` |
| Whole-frame checkpoint control | `2d80b9fe8b7b9c193c866d83ff2158ec389c34a8937faf21bcf141a83936cfdb` |
| Store failed-readback control | `ac937ca447a856b32ab50cb1d2f9fdad921265878d7937886a61cd6d0dff91eb` |
| Rocq retained-space check | `6f94f0e5a3d7e21d244d5677c8ec14419723413187e24642ba1939edefa2d2d4` |

#### Reopen after owner loss during mixed-span selection

On a disposable Linux raw singleton, the parent stopped the publisher with
`SIGKILL` at three verified boundaries of the combined mixed-span path. A
fresh read-only open checked the exact signed root, both files, and their
snapshot bytes. The parent hashed the full member before and after each
reopen and found no changes.

| Owner stopped at | Normal generations | Witness generation | Root selected on reopen |
| --- | --- | --- | --- |
| After the prefix was durable and verified | 5 / 5 | 5 | Predecessor |
| Before the first normal selector write, after the prepare barrier | 5 / 5 | 6 | Predecessor |
| Before the second normal selector write | 6 / 5 | 6 | Successor |

A newer witness alone did not replace the two predecessor choices. The
first successor copy was visible after process death. Its write had not
passed the final selector barrier, and the owner had not acknowledged the
edit. This test does not establish what survives hardware power loss, or
qualify writable reopen, selector repair, or mounted writes.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Owner-loss fixture | `0f3bec195cc0f5fc933788b38d439b1ef7682a22` |
| Linux test executable | `196e0b5b5173c3cf0dd60b863acefbb16893357af2be0056700f415e6eb1057e` |
| Isolated process-cut run | `f0a5c5881d5bf285da005f068d85aa3c501d28c02ec3587b61efb2398925fe46` |
| Six mixed-span Linux tests | `5043818fa84842b669778109059f62c4398f1ca9701270858ca83c2e814e40d1` |
| Ordinary transaction retry control | `5b6305081790251f6a42f36acb89260fa0c01d0e641b2482349319a8d3106804` |
| Whole-frame checkpoint control | `baf0f5bf59143880e4c9f9d0062c17a47336272e804b2f5dd175ca54f989f604` |
| Rocq choice model | `ffed7261f29ceb556e5f9c2d0c767b1124aabc8be283f0ced9de4a42e8290611` |

#### Keep a selected mixed-span root read-only

After either process cut that left the predecessor selected, a writable
reopen supported an ordinary 4 KiB overwrite and sync. The first writable
open did not need to rewrite a newer prepare witness. The subsequent
publication left both normal selectors and the witness in agreement. A
fresh read-only open verified the overwritten file, the unrelated file,
and the original snapshot bytes.

After the cut that selected the mixed successor, the same writable open
refused with `mixed span trial requires read-only root dataset`. The full
member image was byte-for-byte unchanged. On the same image, the ordinary
patch-predecessor decoder rejected the selected mixed layout even though
the test-only read path returned the exact bytes. Removing the open guard
would not make the next ordinary overwrite work.

Keep the guard until the writer can carry the authenticated spans into a
new layout, and until reclaim accounts for each span still referenced by
live roots or snapshots. The cut test uses the local filesystem API on a
disposable Linux member. It does not exercise FUSE or power loss.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Writable reopen fixture | `979f0690873d06f2779009fe7d5fa545e89fd8de` |
| Linux test executable | `30ce58cfdb21b2086d3ba4f47140ac495a6b9b089de2d5459c2bc4a3cd3e3c5f` |
| Six mixed-span Linux tests | `572ada2e2b350a687ed10f92dcaec9b60ca3b16d94da2d91954c5aab4374608a` |
| Ordinary transaction retry control | `8f7126440baf3474a89b10357319634c693dc98447ccdd34ce26ebc52c8fe47d` |
| Whole-frame checkpoint control | `8587a8264d6f740a6f0ebd97c1ecfa602de468a4aceac3d7ed4d97bb91dfed9b` |

#### Plan an aligned overwrite against authenticated mixed spans

The offline planner accepts one aligned 4 KiB patch to an existing dense
128 KiB span. It projects the next live map from the checked predecessor
references and the new patch bytes. The projection issues no member I/O
and encodes only the replacement leaf. The combined Pool selection still
reads and verifies the surviving frames before append. Partial, unaligned,
out-of-range, and batched patches were refused without advancing the
member frontier.

A frame can leave the live map when its last unit is overwritten. That
does not make it safe to reclaim: a snapshot still protected the short
frame in the test. The existing reclaim path retired the frame only after
snapshot release and drain. When the test damaged a surviving dense
frame before selection, verification refused the exact payload without
changing the selected root, append frontier, or write budget. Restoring
that byte let the same patch select and reopen with exact file and
snapshot bytes.

The ordinary chunked manifest ties each row to one file position and its
expected logical length. Treating the short frame as an ordinary row
would lose its source range. A shared mutable layout must express that
projection and account for physical frame lifetime separately. The
experiment does not change the ordinary writer or writable-open guard.
It does not qualify mounted throughput or sustained append refill.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Offline patch fixture | `bd142a5de9dec814e4f832a2c8aeaf6569632589` |
| Linux test executable | `0a3e450d6207b9aff59adb6c11b9992465f53caa73fe2a97cfaf49fa176a91d1` |
| Six mixed-span Linux tests | `f0fec7e30592ab3e94840d51b8eed3f52b8da1fc482241d9241eb60b0a3bae5a` |
| Ordinary transaction retry control | `1d739ea3a797e47c1e9b38fb283ff6e3082f06d3c417abcead024e681c1ea874` |
| Whole-frame checkpoint control | `c7c674f83ca6b7346c57e303b1c1993058099f5a8a03f51f59e12ee4537c68bf` |
| Rocq last-use model | `d776d734fdf7b97212751e30866af8c6d220095bc7fac49591da7a85a313ec1f` |

## Native vacant rename on the current publication path

The installed native `generic/001` row reached `mv small.5 small.last`
and failed with `EPERM`; the failed row took 303.44 s. The matching ext4
row passed in 3.405 s. The ratio is diagnostic, not a qualification:
TideFS did not finish the same operations. A native vacant move is a
correctness fix, not a reason to add new users of the full-graph path.

For this fix, use one authenticated publication for the renamed edge and
its parent and source inode metadata. The file's data and link count do not
change. Edit both directory paths before staging; keep immutable pages and
receipts outside those paths. Recover against the selected predecessor:
only the exact planned root, receipt prefix and manifest can select the
new binding. Do not assign durability to a Linux dentry or a prepared page.
Reject replacement and cross-parent requests until their displaced inode
and multiple-parent state have an equivalent proof and cold test.

Check a held source descriptor, both names, an unchanged sibling, cold
native and FUSE readback, and selector faults. Re-run the unchanged row.
The existing writer still verifies a full namespace before it accepts an
edit and again before it installs the successor. This work grows with the
filesystem and can serialize unrelated work on large or slow members.
Once the row does the same work, use its matched timings and a bound on
unchanged-namespace reads to choose between verified incremental admission
and full revalidation; do not lower the durability boundary to gain speed.

## Move a regular file between two native directories

For a vacant destination, reuse the existing directory remove and insert
planners under one Pool owner, old root, and I/O lock. Stage both changed
parent trees and inode records before publishing one authenticated successor.
The file retains its inode and data. Its ctime and both parents' ctime and
mtime advance together; only the parents' entry counts change. Do not copy
file data or create a transient public name.

Two independent transactions would expose a lost name or an extra link
across a cut. Instead use the existing selector and exact replan check:
the prepared suffix identifies both parents, but recovery must reproduce
and authenticate every changed object, receipt, and Pool root before making
both edits visible. Invalid or ambiguous prepared images must not be sealed.
This adds work for two directory paths, not a second graph or barrier cycle.
The existing full verification cost still dominates on slow members and
serializes other namespace calls, so this is not a performance redesign.

Test a held source descriptor, unchanged siblings, both parent counts and
the two selector states through native and FUSE on one member. Refuse an
occupied target in this lane; directory moves, replacement, and exchange
require separate lifetime or cycle verification.

## Keep native foreground work proportional to the change

**Measured limit.** On Linux 7.3.8, the native writer at `dcbcb972e`
passed the unchanged `generic/001` on a fresh 2 GiB member in 140.88 s.
Matched ext4 took 19.01 s. The row's 1.25× ceiling would be 23.76 s at
that reference time. The 141.39 s counter build measured 62.09 s in
filesystem envelope and namespace checks, 23.94 s in Pool admission,
19.11 s in planning, and 15.06 s in publication (including 7.91 s in 18
span rotations). These buckets exclude nested counters. Neither run
establishes a three-run median or OpenZFS parity.

On the exact signed `149c5fa8f` install, a separate three-pair diagnostic
measured 91.15 active guest CPU-seconds in the 92.952 s native median.
The ext4 median was 2.590 s. Two vCPUs can supply at most 6.475 CPU-seconds
within that row's 1.25× limit. Use this budget to reject candidates that
only move unchanged work to another core or speed up device waits. It is
not a function profile: measure the candidate's end-to-end CPU cost and
retain the uninstrumented matched wall-time comparison for acceptance.

Each ordinary mutation walks the selected raw inventory and namespace,
plans a successor, publishes it, then does another whole admission before
exposing the result. Unchanged payload reuse cuts hashing but not that
work. Even removing the entire 62.09 s verification bucket would leave
more than three times the current row budget. Another decoded-body cache
is not the chosen design. Nor is removing a selector check, delaying an
acknowledgement's durability, or returning success with unverified bytes.

**Chosen sequence.** The native writable owner keeps one verified committed
view, tied to the exact member, filesystem, Pool receipt, raw span, stop
and range-head state that it acquired. Under its existing I/O mutex:

1. Recheck exact selected authority and the append boundary before preparing
   another publication. Keep the reservation and placement keys separate
   from the retained filesystem view. A same-name member, another epoch,
   an unrecognized append, or a fractured selector is not a cache miss to
   paper over. Refuse uncertain writes and fence; cold recovery still
   resolves the durable receipts.
2. Describe the request as an exact edit to that view. Bind removed or
   retained edges to the old authenticated scope and version, and validate
   new objects, names, link counts, ranges and byte charges locally. Derive
   the edit from those checks, not a caller's dirty set. Start with the
   existing one-parent operations, including replacement and `rmdir`, and
   chunked EOF growth. A shared scoped page may be carried forward only
   when its authenticated reference and interval are unchanged. Retain the
   earlier full graph rules for initial admission and prepared recovery.
3. Check and reserve the candidate in memory before first write. The
   existing publisher must still read back staged bytes, witness and both
   normal selectors. Install the checked filesystem update and the exact
   new raw cursor together only after that succeeds. Until then, the live
   view is the predecessor. An allocation or validation refusal before
   writing changes neither view; a failed write or readback does not
   expose the tentative view and fences further operations. Unlinked open
   handles have separate bounded pins. A selected successor after an
   ambiguous error is resolved only by cold recovery, not by returning the
   stale view to that caller.
4. Account for work the owner cannot carry forward. Until the range-log
   appender contributes the exact delta, a range append leaves this lane;
   folding and retirement use full admission. After a rollover, accept its
   verified new frontier and any replacement index only after both span
   selectors agree. Bound staged entries, bytes, live graph, pinned bytes
   and reservation generation. Quote the space before publication. Do not
   keep an unbounded chain of old views or import warm state from disk.

The first integration keeps the full filesystem check after publication, but
uses the publisher's exact read-back index and cursor rather than rediscovering
them with a second raw admission. A namespace that does not verify there is
not installed: the caller gets an error and the mount fences. No new wire
format or different selector protocol is needed for that handoff. An earlier
candidate ran the full verifier inside the publisher; it failed the sustained
row despite passing the focused matrix and is not part of this design.
The current flat signed manifest still costs a full
serialization and scan. Until it becomes a scoped authenticated edit,
verification must traverse its entire admitted closure; do not infer graph
completeness from the set of object writes alone. The target removes those
full scans from each ordinary mutation by updating authenticated pages
for changed paths and retaining the admitted raw frontier. Any on-media
layout change must update native and userspace writers, readers and replay
in one coherent switch, without another parser for retired encodings.

This moves full verification to admission, recovery and checked span or
checkpoint transitions. It does not remove scrub. On a small host, bound
peak old plus staged view and let allocation refusal occur before media
writes. Under churn, a fragmented raw index or rollovers can consume the
budget even when the working directory is small. A single mutex still
serializes one native owner; this design alone does not establish clustered
or high-concurrency throughput.

**What rejects the design.** Use the same `generic/001` script, disposable
member size, kernel, timing boundary and matched ext4. Count manifest rows,
raw records checked and lower reads per foreground operation as the
unrelated live set and suffix grow. Include rotation and final drain in
the wall time. Compare warm success with cold native and FUSE readback at
ACK and at each selector cut. A changed predecessor, placement or range
head, a damaged prepared object, or exhausted credit must not let an
unrelated in-memory successor escape. If ordinary edits still walk the
unrelated graph or repeat raw admission, or a completed architecture still
misses the three-pair median target, revisit the mechanism. Independently
run the representative namespace workload against OpenZFS at equal
persistence and compare throughput and p95. No timer improvement replaces
these checks.

### Locate native edit rows during admission

At `tidefs/tidefs@a2585fd70`, admission authenticates every inode and
directory row, then the native edit planners reread those same rows to
learn which inode owns them. Keep their row numbers in the admitted
namespace instead. The numbers refer to the exact verified manifest in
that admission. Do not recover a row number from a raw name, carry it
across a new manifest, or use a packed inode row as an editable inode.
Each planner still authenticates any row it edits and performs the same
semantic and resource checks. Cold admission, prepared repair, successor
readback, and FUSE see the same format and follow the same authority.

This limits planner inode and directory body reads to the affected
objects; it does not bound flat manifest serialization, extent-map
inspection, or whole-graph admission. Check the real mounted copy row
and selector cuts. Reject the change if it cannot show a mounted win or
if it accepts a changed selected dependency. The next architecture must
still bound those full-graph costs, in coordination with the userspace
manifest change rather than with a separate native format.

### What native edits need from the shared manifest

**Proposed interface, not a format change.** At `tidefs/tidefs@8d4493103`,
all matched `generic/001` runs passed, but the TideFS median was 112.56 s
against 19.47 s for ext4. Reusing verified row positions removed 5% of the
previous native time. It did not change the unit of work: the signed root
still commits the entire logical byte stream. The [userspace page writer]
can retain unchanged physical pages, but native [admission] reassembles
them before checking the digest. A larger page cache, changing the page
split rule, or trusting the manifest's byte offsets across commits would
leave that dependency in place.

Use a filesystem-owned ordered commitment. Address logical entries by a
stable identity (for example, inode number, role and canonical logical
position), not by their current object key, raw placement or manifest
byte offset. Bind each child to the filesystem, role, interval, exact
record identity and digest; bind the page count and bounds into the signed
root. Validate type and identity at leaves, nonoverlapping ordered ranges
at joins, and the total count at the root. Reject missing, duplicate or
unexpected bindings. A content or directory page shared by several
references must be charged and retained until its last live reference is
gone. The design must either derive object-key uniqueness from canonical
names or account for a second checked index; local leaf order does not
establish global uniqueness. Likewise, a name proof does not establish a
file's link count, directory parentage, allocation state, or absence of
a cycle. The operation must derive those effects from its authenticated
read set and carry the needed summaries; a caller's list of dirty pages
cannot establish them.

For the first mounted regular-file move across parents, verify the old
binding and destination absence in the two directory paths. Join the
inodes, parent counts and directory changes in one edit. Before writing,
reserve memory and quote all new pages, changed summaries and raw
publication records, including worst-case splits. Compare the candidate
with a cold full traversal. Carry an untouched subtree only if its
scope, bounds and authenticated binding are unchanged under the same
exclusive owner. Do not serve unchecked media bytes: read changed or
newly fetched objects through the existing receipt and digest checks.
Invalidate the warm proof on authority mismatch, independent range
append, checkpoint or uncertain publication. A span rotation cannot
supply a retained binding until its new inventory is confirmed. Cold
import, scrub and prepared replay must still validate the complete
selected graph. Retirement must walk every still-protected root before
reclaiming pages; a removed manifest entry does not prove a raw record is
unreachable from other retained roots.

Keep one wire format. Agree on the shared commitment with the userspace
manifest work before assigning a layout. Change native write/read/repair,
userspace write/read/replay, and protection and send/receive consumers
together before removing the old parser. No write acknowledgement, flush
or owner handoff may change because a page moved out of the flat transcript.
Measure bytes encoded and hashed, checked page and object reads, staged
memory and raw credit as the unrelated live set grows. Include a split,
rotation, both selector cuts, a corrupt selected page, and cold readback
through native VFS and FUSE. Passing that comparison is not the performance
gate: the unchanged three-pair row must drop from 112.56 s to at most
24.33 s at the measured reference, including its drain. On small hosts, refuse an edit before first write if its
staged memory or raw credit cannot be reserved; at scale,
the exclusive owner and raw publication still serialize progress.

For the vacant-destination regular-file case, [the move accounting model]
shows which changes require proof. The old authenticated path must bind the
source name to the requested inode identity, including its birth. The
other path must prove absence, not merely fail to find a page. On a
namespace that cold admission has proved has unique names, removing the
source decreases its parent's entry count by one, and adding the name
increases the destination parent's count by one. The multiset of inode
identities is unchanged, so every file's link count stays the same, even
when unrelated parents hold other links to the moved inode. This does not
change either directory's POSIX link count. The model's lists describe the
cold reference; a warm implementation must prove that its bounded path
edit agrees with them and must check counter arithmetic before writing.

This result does not authenticate a page, prove its absence, or authorize
reclamation. It also does not cover replacement, moving a directory, or
changes to placement, timestamps or the acknowledgement floor. Keep the
atomic selection and exact prepared-recovery checks from the current
[namespace model]. The next check is a two-path edit against the same
shared commitment that userspace reads, with changed-path cost measured as
the unrelated live set grows. The signed `generic/001` run at
`tidefs/tidefs@149c5fa8f` also counted 13,338 median device flush completions
and 380.0 MiB written. Measure publication, rollover and final drain as
well as lookup and hashing; a path-copy proof alone cannot clear the row.

The [name path model] checks the native consumer against a cold directory.
At each branch it follows the child whose authenticated interval contains
the name. A leaf may return a checked miss; a failed fetch, bad binding,
or exhausted read allowance is a fault, not a miss. The source and
destination parent roots must come from the same exact selected view and
writer frontier. The model proves that the two successful observations
produce the cold move plan, with at most the sum of the two path heights
in page reads. It counts only name-path reads, not root admission, leaf
scanning, copying, or publication. It assumes the shared reader checks the
exact page reference and that cold admission has proved the partition.
The model does not prescribe a page encoding or a balance rule.

For one leaf insertion with at most one extra slot, the [split model]
checks a fixed-slot design. Each level stages at most two pages, preserving
exact untouched references in order. A split at the top adds one root,
so a height-`h` path costs at most `2h + 1` new pages including the leaf.
A full leaf and full root at height two require five pages; charging only
one page per level underfunds the update. The sum of two such allowances
covers staging two independent insert-or-replace paths, not their atomic
join or the removal side of a move. A format with variable-length slots
must derive the equivalent bound from encoded bytes. Also charge changed
summaries, retained-reference accounting, and raw publication records
before the first write. This is a staging bound, not a balance, placement,
or runtime guarantee.

The [join model] covers the lowest shared page where the two paths use
distinct child slots. It checks both predecessor references and the view
that supplied them before accepting either successor. It then replaces
both references in one page, preserves every other slot exactly, and
charges one page in addition to the two child edits. A different view, a
stale child, overlapping slots, or insufficient credit returns no plan.
This charge applies when each child edit returns one root reference, even
if it split internally. It does not cover a split at the join, a shared
leaf, encoded page capacity, or selection on media. Keep the existing
single Pool selection and durability protocol.

The [split-join model] composes two checked, ordered child edits even when
both return two pages instead of one. A full shared page then receives
at most two additional slots; a median split fits two pages when the
fixed capacity is at least two slots. Above that join, each ancestor
receives at most one extra slot. If `a` and `b` count the levels below the
join (including the changed leaves) and `c` counts the levels from the
join through the old root, reserve `2(a + b + c) + 1` new pages. The two
child edits do not promote their own roots; only the common root can
need the extra page. The planner refuses a stale view, wrong or duplicate
predecessor reference, or insufficient credit for the bound. On success,
its output preserves the cold splice's authenticated sibling identities
and order, even when two retained siblings decode to equal rows.

This is a fixed-slot staging bound for distinct nonempty child edits,
not a format or a balance rule. Authentication, ordered key intervals,
separator recomputation and the frame inputs still come from the shared
editor. The bound does not cover encoded byte capacities, underflow,
redistribution, or a leaf removed altogether, nor charge the raw selector
or record overhead. Keep the existing Pool publication and recovery path.

When both keys resolve to one leaf, check both against the same verified
predecessor and make one replacement. The [same-leaf model] removes the
exact source, inserts the absent destination in key order, and preserves
the remaining entries and total link multiset. The row count stays the
same. The encoded size may grow: reserve one replacement page and check
the exact byte total before returning the plan. Refusing the one-page
plan on overflow is not a user-visible error contract; the shared editor
needs a funded split path that preserves the same bindings. The proof
assumes the leaf interval and an exact additive encoding cost, including
fixed overhead. Prefix compression, variable restart layout, rebalancing
and parent propagation need separate checks.

The [readback model] checks the selected successor against the staged
edit, not the staged bytes against themselves. It first compares the exact
root binding and confirmed publication cursor. Then it loads changed
nodes through the selected index. Each changed branch must identify the
exact expected child bindings; each changed leaf must decode to its planned
content. An untouched child uses the exact scoped binding and its retained
certificate, without loading that page again. A missing changed page,
changed record under the same interval, wrong cursor, or exhausted read
allowance refuses installation; an uncertain lower write supplies no cursor.

The bounded reader agrees with a cold traversal if its changed reads come
from the selected index and each retained certificate still has the same
meaning there. The latter is an implementation obligation: derive it from
the authenticated predecessor and checked raw transition under the same
exclusive owner. Neither an equal key nor an equal interval is sufficient.
This model counts changed reads only. It does not derive certificates from
an index, test unread media for corruption, or model reclamation. If the
owner cannot prove the retained binding at rotation, after an independent
append, or after a failure, take the cold path before reusing it.

For the nonrotating ordinary append, the [retained-pair model] supplies
that invariant from the predecessor and the checked raw transition. Each
kept node must bind both an immutable payload record and its placement
receipt. The [publisher] already rejects staged payload **and** receipt
keys that would shadow existing live rows; authority records are the
exception and cannot serve as retained page bindings. If placement and
verification authority remain compatible, the checked append preserves
both bindings for every kept subtree without enumerating its pages again.
The model composes this result with the changed-page readback above.

Do not apply this reasoning when a transition retires a dependency,
rewrites its receipt, or changes the member, placement epoch, or span.
Then re-admit the affected certificate before reusing it. The model takes
exact immutable record identities and authenticated decoding as inputs;
it does not prove that the kernel implementation enforces the raw
transition or that an unread record has not suffered latent corruption.

[retained-pair model]: ../../proofs/local-namespace/NativeRetainedPairs.v
[publisher]: ../../kmod/src/ordinary/publish.rs
[readback model]: ../../proofs/local-namespace/NativeMoveReadback.v
[same-leaf model]: ../../proofs/local-namespace/NativeMoveLeaf.v
[split model]: ../../proofs/local-namespace/NativeManifestSplit.v
[join model]: ../../proofs/local-namespace/NativeMoveJoin.v
[split-join model]: ../../proofs/local-namespace/NativeMoveSplitJoin.v
For the native before/after comparison, seed two fixed parents through
FUSE, hold the moved inode open, and run 33 alternating vacant-destination
moves. Put 0, 16, or 32 nonempty files in a third directory and check every
file through a cold FUSE reopen. On `tidefs/tidefs@149c5fa8f`, median caller
CPU cost grew from 0.948 to 3.713 ms per move, with three device flushes
per move and no span rotation. Record encoded and hashed bytes, checked
page and object reads, staged credit, and caller CPU on the successor.
The signed `921ccfd9df` comparison separated these variables: 32 extra
live files cost 3.51× as much caller CPU as an equal-generation
predecessor with 64 extra moves of one unrelated binding. Those older
moves alone changed the median little. On the same package and those two
seeds, 58% and 68% of task-scoped kernel CPU samples landed in native
BLAKE3 code. The kernel's approximate backtraces cannot allocate that CPU to phases.
A separate counter module on the same base attributed about 92% of the
additional compression input to the predecessor and successor filesystem
checks. Raw frontier checking stayed flat in this non-rotating row.
The shared edit therefore needs two checked boundaries: verify the exact
predecessor paths under the admitted authority, then verify the actually
selected successor paths and retained bindings from publication readback.
Passing only one half leaves a full-graph scan on the foreground path.
Keep cold admission, prepared repair, and raw selector checks intact.
Repeat the uninstrumented comparison on the shared editor and across
span rotation. Use larger seeds only when the exact test package admits
and cold-verifies them.

[the move accounting model]: ../../proofs/local-namespace/NativeMoveAccounting.v
[name path model]: ../../proofs/local-namespace/NativeMovePaths.v
[namespace model]: ../../proofs/local-namespace/NativeCrossRename.v
[userspace page writer]: ../../crates/tidefs-local-filesystem/src/persistence/manifest_pages.rs
[admission]: ../../crates/tidefs-kmod-posix-vfs/ordinary_mount/envelope.rs

### Retained identity does not establish current media health

**Decision for the ordinary native writer:** use the scoped commitment to
bound *logical edit* work, not to replace required observations of selected
media. Keep current verification until there is an end-to-end alternative.
The checked append proves that an unchanged page still names the same
record and placement receipt. It cannot tell whether an independent I/O
fault made either record unreadable. The mount mutex serializes writers;
it does not serialize faults below the member. A successful planning read
also cannot justify skipping an observation required after selection.

This distinction is visible today. The [mounted warm negative controls]
read an unrelated file before renaming a different inode. A damaged
selected layout or its placement receipt refused the rename before any
media change. Damage to a body whose exact verified bytes were already
resident did not prevent the rename, but refused fresh admission. The
[readback model] now shows a second case: after planning succeeds, the
retained observation can fail while the selected cursor, root and all
changed-node observations stay the same. A changed-only verifier cannot
distinguish those two model histories. Requiring a current retained
observation rejects the damaged history. Rocq 9.3 checked the example and
both general properties. It does not implement a freshness source or
establish a mounted fault result after selection.

An exact binding, immutable allocation and no concurrent writers are not
such a source. A device health counter, successful flush or absence of an
error notification does not report whether *these bytes* are readable.
Reject changed-only media verification on the ordinary raw-member path.
For these members, keep checking selected layout and placement bytes in
both existing phases; keep body reuse at its existing, narrower boundary.
This leaves work proportional to the protected metadata footprint even
if the editor visits only changed logical paths. Do not call it a bounded
foreground transaction until that footprint and cost are accounted for.

The useful shared direction is a compact **authoritative** metadata
footprint plus scoped logical edits: verify the current receipt and frame
observations as a separate step, reuse only the verified logical meaning
of exactly matching rows, and derive the successor and retirement from
the edited paths. A packed hint or duplicate in-memory index cannot
stand in for an independently required selected record. The proposal
needs agreement with the shared manifest and raw placement owners; it
adds no layout or writer in this change. Wider reads of the existing
scattered frames are not a substitute: the prior adjacent-read trial
saved at most 2.9% in its native rename workload. Here a current
observation means the required read through the held member interface.
The [installed I/O control] saw buffered hits across selection. A fresh
physical read requires a different, demonstrated cache boundary; the
current verifier and this model do not promise one.

Test the first shared implementation with an unrelated selected layout
and its receipt, independently unreadable before planning and after the
normal selectors are read back but before installing the successor.
The first case must leave both the old name and member unchanged. In the
second, return no successful mutation or new live view and fence the
owner. On a fresh mount do not fall back past an already selected damaged
successor; after restoring only the held fault, verify the exact selected
state through native and FUSE. Include a clean control and the existing
resident-body distinction. The [post-selection fault control] exercises
the second arm on the existing verifier: the injected read errors fence
the live writer, and persistent damage refuses cold admission rather
than undoing selection. Repeat it against the bounded editor. Measure
protected metadata bytes, lower requests and verifier work across
unrelated live-set sizes. Then run the
unchanged native `generic/001` and the matched durable OpenZFS workload;
a changed-path counter alone cannot offset complete-row planning,
checking, publication and rotation costs.

[mounted warm negative controls]: ../../validation/ordinary-native-vfs/README.md#warm-body-does-not-authorize-stale-file-layout-or-placement
[installed I/O control]: ../../validation/ordinary-native-vfs/README.md#distinguish-verifier-readback-from-a-device-read
[post-selection fault control]: ../../validation/ordinary-native-vfs/README.md#inject-a-member-read-error-after-selection

## Check changed object keys against the selected ranges

**Proposed first step for the shared commitment.** Replace one ordinary
file and sync its parent on the default writable mount. Keep the existing
Pool selection, receipt reads and failure boundaries. The filesystem owns
row order and object-key uniqueness. The Pool owns physical placement and
the decision about which root was selected. Neither a name hash nor a
row's position proves that its object key is distinct from every other key.
For example, two valid-looking rows in different leaves can name the same
object even though the leaves have disjoint logical bounds.

At `tidefs/tidefs@b85c99848`, `stage_filesystem_checkpoint` first calls
`load_authenticated_runtime_manifest`. The loader strictly fetches the
selected marker and every referenced page, checks length and order, checks
the flat checksum and signed digest, then builds an ordered row vector and
an exact key-to-position map. `validate_staged_runtime_successor` compares
the staged pages with the signed bytes, decodes another full key index and
visits every successor row. `send_receive` also compares ordered rows.
Ordering the only tree by physical object key would change that transcript
and make one inode's content, directory and allocation edits scatter.

### Keep one index for physical key membership during an owner lifetime

Keep stable logical positions in the ordered tree. For a first prototype,
build an exact `ObjectKey -> logical position` map during the checked cold
walk, not during every dirty sync. The map is derived state, not another
on-media authority. Use the complete key, not a prefix or a filter. Make
positions independent of preceding row counts and record a new position
when an edit moves a surviving key. For each edit, derive both the removed
and inserted rows from the publication owner. Reject collisions between
inserted keys, and reject each added key found in an untouched position.
Carry the old map through failure before selection. Apply the checked
edits only when the matching selected successor is installed; if the
result is uncertain, fence and reconstruct on reopen. A hash, a newer
receipt for the same key, or a stale writer epoch is not an install token.

Start with a bounded ordinary file/parent edit, including removal and a
same-size overwrite. An edit that spans multiple leaves must pay for each
changed row; simply naming the inode is not a bound on a dirty wide
directory or a changed extent run. Keep footer changes and retired
positions in the same delta. Account for the new entries and removal list
before first write; do not clone the full index in preparation. Charge the
map's peak bytes, including rebuild, for the entire owner lifetime. Cold
import, native re-admission and interrupted prepared replay rebuild from
the selected commitment. If this cost does not fit the supported host,
compare a checked secondary key tree before enabling the bounded path.
Do not choose a second on-media tree before measuring that need.

### Keep the physical refusal separate

For the first prototype, a selecting sync still observes every required
selected manifest page through the exact current Pool receipt reader in
canonical order. Check that the bytes belong to the same selected graph
before admitting changes. Observing only changed paths would accept the
[damaged late page](#refuse-a-damaged-selected-page-before-directory-sync).
The inverse map can remove duplicate-index reconstruction and allow an
ordered commitment to encode only changed paths; it cannot certify an
unread page or turn this stage into `O(log n)` fresh media work. Keep
page verification and edit work separately measured. An independent scrub
or future read error is not equivalent to refusal before selection.

Keep the current flat transcript as the differential oracle until native,
FUSE, cold import, retained roots and send/receive can check the same new
commitment. Do not select two independent roots or add a format fallback.
Reserve exact selected references and old view custody until the existing
retirement checks authorize reuse. Materializing a flat export, rebuilding
on a small host and observing inherited pages may still dominate; on a
large host one Pool selector still orders commits. This does not reduce
ordinary close barriers, so a sync-only gain cannot close the archive gap.

### Check the ordered update separately from receipt admission

[MountedManifestKeyInstall.v](../../proofs/local-root/MountedManifestKeyInstall.v)
checks that a complete edit preserves exact key uniqueness. An unselected
attempt retains the old index. Installing the successor requires the same
owner and the exact selected root; uncertain selection leaves no usable
index. The model assumes the owner supplied every removed row and checked
all inserted rows.

[OrderedManifestCommitment.v](../../proofs/local-root/OrderedManifestCommitment.v)
checks that replacing one logical range using exact sibling summaries gives
the same count and digest as rebuilding the ordered tree. A missing required
page still defeats admission. The model assumes the observation list covers
all required pages and that the siblings come from the selected tree. It
neither verifies storage receipts nor proves hash security.

In a Linux LocalFileSystem component trial, a staged overwrite and unlink
produced the same signed flat manifest as the full writer and reopened with
the expected rows and content. Injecting an error in the actual file sync
before root selection kept the predecessor selected. Encoding only the
changed rows still required a full scan for the flat checksum and signed
digest. The trial did not change the default mounted writer or measure a
speedup. An ordered root would remove that flat scan only when all readers
can verify the same layout; it would not remove the required physical page
observations.

### Derive the successor key set from admitted pages

The flat format can eliminate the second full key index without changing
what the Pool selects. Within one checkpoint, retain the exact predecessor
row range for each reused page. The current receipt-backed read and flat
signed transcript still admit all predecessor pages. The staged successor
must match its signed bytes, page by page, before using that range. Index
only rows in newly staged pages, including the first page, or all rows in
an inline manifest. Reject repeated changed keys and any changed key whose
old position belongs to a retained range. A moved key may reappear only
if its old range was displaced. Visit displaced predecessor ranges for
reclaim; membership in the changed rows protects keys present in both.

The index and its page ranges borrow one authenticated predecessor until
selection. They are not cached across selection, or installed on a second
owner. The new key work is proportional to changed page rows and retained
page references. This still reads and hashes both flat transcripts and
builds the first index. It does not bound work in a wide directory whose
change repaginates the rest of the manifest. An inline manifest takes the
same duplicate and changed metadata checks as before. Keep the existing
negative mounted test of missing or damaged late pages and compare both
read passes after the actual owner cut; no product speed claim follows
from removing the allocation alone.

### Reject the design on the mounted path

Compare one changed file and parent against full decoding at fixed delta
size and increasing unrelated state: inline, three or more pages, then a
32,768-file real Linux prefix. Use the existing owner and guest-cut carrier
with default FUSE, identical file and directory syncs and fresh writable
recovery. Exercise a key move, removal, an added key already in a different
unchanged range, a failed publication, and an unrelated late page removed
or corrupted under a valid receipt. On refusal neither root nor latest
acknowledgement advances. Cut before and after the selecting boundary;
cold import and retained views must agree with the full graph. The native
reader must check the same ordered commitment before a cutover.

Report page observations and bytes read separately from changed-row
checks, bytes staged, owner memory, and end-to-end time through final sync
and drain. Reject a design that still rebuilds a full inverse map or encodes
the full row stream for each supported edit. Reject a runtime change if
three alternating matched prefix pairs do not show a durable end-to-end
improvement distinguishable from their spread, even if its bounded work
counter improves. The full archive must still match OpenZFS through the
same acknowledgement boundary and both read passes.

## Reuse a verified payload without reusing placement authority

Native warm mutations under the mount I/O mutex may reuse an immutable
resident chunk from the same held member and dataset. Re-admit the Pool
selector and filesystem root, verify the manifest and layout, and read the
current receipt. Key, checked frame, range, receipt generation, digest and
layout binding must match before sharing the old bytes. A different record
uses the full lower read and verification. Every selected extent still pays
its full graph residency charge. There is no separate unbounded cache.

A hit does not scrub the physical payload underneath it. Cold mounts,
prepared recovery and checkpoint verification do not use the warm witness.
Reuse does not acknowledge writes, select roots or change the wire format.
It avoids rereading and hashing the same bodies, not the namespace walk,
receipt reads, Pool inventory scan or raw rollover. The next performance
comparison still needs a passing, unchanged row on both filesystems.

## Check the catalog without joining it all again

Start from a verified pair of indexes. The name index maps one canonical
edge to one ID. The ID record maps that ID back to its edge. Each index must
be a partial function. Treat retained, unnamed records separately from this
live relation. Replacing a payload root does not change the relation.

Derive **both** edit sets from the actual old and proposed records. Skip a
subtree only for an identical authenticated reference in the same scope and
key interval. If a split moves boundaries, align the old and new ranges and
compare all rows in the changed leaves. Reject gaps, overlaps and duplicate
keys. Never accept a caller's list as proof that no other binding changed.

For every touched key in each direction:

- If it has a new endpoint, look up that endpoint in the other proposed
  index. It must point back to this key.
- If it lost or displaced an endpoint, that endpoint must no longer point
  back to this key. An absent endpoint is fine. A failed lookup is not absence.

Checking only the new pair would accept `new → 7` and `7 → new` while
`old → 7` still exists. [CatalogDelta.v](../../proofs/local-root/CatalogDelta.v)
proves `check_exact`: given valid old bindings and complete edit sets, these
checks are necessary and sufficient for the new maps to be inverses. The
proof does not establish edit-set completeness, parent acyclicity, correct
kinds, path uniqueness after rendering, or page authentication. Check those
separately. Do not apply a one-to-one rule to directory hard links.

## A dataset move has different costs

**Correctness first.** `DatasetCatalog::rename` validates the two input
paths and checks derived collisions, but inserts the new descendant and
snapshot keys without applying the [shared path validator](../../crates/tidefs-dataset-catalog/src/catalog_wire.rs)
to each. With `v` and `v@s`, a new base of 254 ASCII bytes fits. Its direct
snapshot component needs 256 bytes. The [native catalog join](../../kmod/src/ordinary/catalog.rs)
checks the 255-byte component limit even on unrelated rows. Before any
index change, validate *every* derived name before removing any old one.
On [installed Linux](../../validation/local-volume-snapshot-identity/README.md#a-successful-rename-blocked-the-next-import-on-1fcd0f3c5),
both rename paths acknowledged a change that blocked the next FUSE mount.
Call `validate_path(&new_key)?` in the catalog's existing collision loop.
This adds a scan of the bytes already rendered there, not another tree
walk. The [Runtime](../../crates/tidefs-pool-runtime/src/lib.rs) must return
that error before it increments the Pool generation or publishes the new
root. A check in either CLI path alone leaves other publishers exposed.
Preventing a new invalid rename does not repair an existing invalid row.

For a large catalog, key ordinary edges by parent ID and component, and
attached snapshots by source ID and exact suffix. Resolve the visible parent
through the source for a direct snapshot. Moving the source then changes
one parent edge, not every descendant's stored full path. Walk the new
ancestry to rule out cycles, check exclusions on active exports and preserve
stable identity, lineage and materialized policy. Revalidate any properties
that really do inherit. Do not cache their results across a reparent without
validating the dependency chain.

Preserve uniqueness in the **rendered** namespace. A literal name containing
`@` and a derived snapshot spelling cannot both own the same bytes. Check
both routes on creation and move. Use ordered prefix bounds to prove the
absence of potential conflicts. If the destination range is populated,
compare the actual affected names against it, excluding only the atomic move
set. Charge that walk; a count or hash alone cannot prove disjointness.
Preserve the caller's ordering when listing. For example, byte ordering puts
`a-` before `a/b`; a naive depth-first component walk does not.

For length checks maintain two authenticated maxima relative to each base:

- additional path bytes, including `/` or `@` and all following bytes;
- bytes appended to the base's last component before any `/`.

A child `x` contributes `1 + len(x) + child.max_path` to the first maximum
and zero to the second. A direct `@s` contributes two to both. Measure bytes,
not characters. Combine siblings by pairwise maximum and recompute on removal
as well as insertion. Validate the destination itself, then require its path
length plus the first maximum to fit 4096 and its last component plus the
second to fit 255. Use checked arithmetic. `summary_exact` and
`combine_children` in the same model prove the two checks equivalent to
checking every supplied suffix length, assuming exact suffixes, unchanged
valid later components and a syntactically valid base. A missing summary
requires a complete check or refusal, never an assumed zero.

## Prove the bound on the installed path

Use the [mounted rename](../../validation/mounted-rename-final-sync/README.md)
and [named identity](../../validation/local-dataset-identity/README.md)
journeys. Keep the changed names, payload and durability fixed. Vary unrelated
directory width, xattrs, snapshots and datasets separately. Record the
counts above, hot and cold lookup, listing resume, peak memory, sync p95,
background retirement and cold verification. Compare the same counters on a
single volume FLUSH. Report any full pass still required, including at import.

Force promotion, split, merge and demotion. Cut before and after selection;
require the entire old or new result, never one updated parent. Check held
handles while live, then namespace, data, counts and cleanup on cold reopen.
Reject missing pages and stale inverse edges. Keep the current authority
until every reader and publisher can make the same decision. Follow the
[unreleased format rule](../UNRELEASED_AUTHORITY_POLICY.md#core-rule) and
[existing performance gate](../TEST_SIGNAL_POLICY.md#performance-acceptance).

### Refuse a damaged selected page before directory sync

The [selected-page regression](../../crates/tidefs-local-filesystem/src/persistence.rs)
creates 6,100 directories on a singleton file-backed Pool so the ordinary
filesystem writer must select a paged manifest. After a successful sync and
clean read-only reopen, the test changes a late page under a valid Pool
receipt or deletes it. A dirty directory sync must return the filesystem
error without advancing the selected root or the latest acknowledgement.
A fresh read-only open must also refuse. Checking only the paths changed by
the pending operation does not establish this property. Keep the fault row
when comparing bounded manifest updates with the complete check.

This test exercises the local filesystem and Pool directly, not a Linux
FUSE syscall or a guest crash. It passed both cases on
`tidefs/tidefs@7b2e4da50` with the test-only fixture at
`tidefs/tidefs@a17d2866c`. Test log SHA-256:
`6af1dbdfee39246e1772cb861c8d3693b48448b4a8aa2e48dad2062e3452f434`.

### Last-link removal on the native writer

A bounded native unlink removes the sole directory edge, the allocation bit,
and the dead file's graph in the same authenticated transaction. Recovery
compares the old and prepared allocation bitmaps to identify the one removed
inode, then rebuilds and checks the exact graph from the selected root. A
prepared allocation change does not authorize removal by itself.

A native reader that already has the inode open pins its admitted immutable
bytes independently of the selected root. No live pin is encoded on disk.
The mount caps aggregate detached resident bytes and releases a pin at Linux
inode eviction. Open writers, pending range writes, and accounting states
outside the checked subset are refused. This avoids rereading or copying the
victim to preserve read access. It does not reclaim raw records or solve
writable orphan lifetime. Whole-root admission and retained raw history still
dominate CPU, I/O, and eventual capacity on both a small single node and a
busy system. Safe projection and bounded foreground admission remain separate
requirements; this operation does not qualify either performance gate.

### Remove one of several native file links

The existing native unlink planner treats a regular-file unlink as retirement
of its final name. When an admitted inode has more than one link, publish the
parent edit and the updated file inode together instead. Remove only the named
edge, decrement the parent entry count and inode link count, and update times
and revisions. Preserve the inode allocation, file layout, content receipts and
all other names. An open read descriptor still points to the live inode; do
not create a detached pin. Do not route the non-last-link case through
reclamation or create a new wire format.

The signed `tidefs/tidefs@2076d7804` mount refuses `unlinkat` when the alias
has an otherwise admitted `O_RDWR` descriptor, even without pending writes.
On the same Linux kernel, ext4 removes the alias and lets the descriptor write
and sync through the original inode. Move the open-writer check into the
native unlink boundary. Under the existing mount I/O mutex, pass the sampled
Linux write-access bit to Rust and permit it only for the regular-file alias
branch, using the checked resident link count. The planner still verifies the
selected root against that projection. If the journal has pending ranges,
use the single combined transition below or refuse before staging. Do not
start a separate checkpoint, admit a writable detached inode, or use the
Linux cached link count for this decision.
A racing open that has not passed the mount's `.open` check cannot gain write
access after the final unlink: it must take the same mutex and check the
published Linux link count. Publication updates the retained inode in place;
subsequent admitted writes use its new live root, not a path lookup.

In addition to the earlier crash tests, require that a clean held writer
can write at EOF and sync after alias removal, using the descriptor opened
through the removed name. Before the cut, the surviving name must read the
new bytes with the same inode and one link. Cold native and host FUSE opens
must see those exact bytes and no alias. Exercise pending-journal and
open-writer final-link refusals without an unlink changing media. This change
only removes the disproved restriction; it does not clear performance.

Use the existing checked directory removal and signed graph publication. The
ordinary foreground edit adds one changed inode to the unlink graph. It does
not copy file contents or walk their graph to retire it. Whole-manifest work
and the raw writer still limit cost and concurrency; keep the existing
reservation, admission and fence rules. Budget and publication failure still
refuse or fence according to whether staging started.

A prepared graph with unchanged inode allocation and a one-step positive link
count decrement is a candidate, not an authority. Find the one old alias of
that inode in the edited parent that is absent from the candidate directory;
remaining aliases can share that parent. Replan from the selected root, bind
both inode changes and the directory edit, and check the exact prepared graph
and receipts before sealing. No match, multiple missing names, a split count
or a changed data reference cannot authorize repair. Keep last-link removal's
separate allocation-bitmap check. The [namespace model] checks the visible
transition and assumes sound equality of the replanned graph.

Require native and FUSE readback after acknowledged and prepared selector
cuts, with both names before selection and just the exact surviving binding
after it. Also exercise intact repair, damaged prepare refusal without writes,
a retained read descriptor, and same- and cross-parent inline and indexed
cases. Compare live semantics with ext4 and retain last-link and link-creation
regressions. A failure in any of these cases rejects the edit; this narrowly
scoped correctness fix does not clear native performance parity.

[name path model]: ../../proofs/local-namespace/NativeMovePaths.v
[namespace model]: ../../proofs/local-namespace/NativeAliasUnlink.v

### Full native file sync with more than one name

On signed `tidefs/tidefs@d9e08a7ee`, an `O_DSYNC` overwrite and `fdatasync`
acknowledge the selected range. A full `fsync` on that two-link inode still
returns `EOPNOTSUPP`, while the same inode shape with one link checkpoints.
Ext4 accepts both barriers on the same Linux kernel. The named native
checkpoint currently tests for one name when reconstructing a whole file.
The selected graph already proves that each name of a regular file points
to the same inode and that their count matches the inode record.

Reuse the existing checkpoint for a linked inode in that checked subset.
The newest selected range timestamp and ordered byte overlay become the
same inode's durable metadata and contents. Keep all directory objects,
name bindings, link count, allocation bit and file size unchanged. The
number of names does not create another data owner or another extent. Do
not extend this to a detached inode, shared allocation, packed inode,
sparse or multi-extent partial history, multiple written inodes, snapshots
or wider manifest support. Do not equate `fdatasync` with a full metadata
checkpoint. `unlink` still must not start a hidden checkpoint to turn its
pending-journal refusal into success.

Use the existing reservations, ordered append and exact selector readback.
Prepared repair must reconstruct identical bytes and objects against the
old selected inode and prefix, then verify the exact graph and receipts
before sealing. Until selection, the acknowledged range is read through the
old root and selected head; after selection, the new content already covers
it. Head retirement is a later operation and may not precede confirmation.
The [linked checkpoint model](../../proofs/local-namespace/NativeLinkedCheckpoint.v)
checks the observable names, inode, bytes and retirement decision. It assumes
authenticated reads, the exact overlay and sound prepared-graph readback.

Require the same open two-link inode to pass full sync, recover both names
and bytes before and after checkpoint selection, preserve timestamp and
link count, and permit the existing alias unlink only after that explicit
checkpoint. Match same- and cross-directory cases against ext4, including
cold FUSE readback. Keep the existing single-link and no-implicit-fold
controls. Reject a change that stages more objects for aliases, alters any
name on sync, accepts a damaged prepare, or loses acknowledged bytes. This
is a repair to the current bounded full-sync operation, not a way to meet
native performance parity or to add a second manifest representation.

### Unlink an alias over an acknowledged range

After `O_DSYNC` and `fdatasync`, `tidefs/tidefs@e461df2e` keeps the exact
range and both links but refuses nonfinal unlink. Ext4 removes the alias
on the same Linux kernel and recovers the changed bytes. The explicit
full-sync path above works, but cannot be required as an extra syscall.

Use a single publication of the existing namespace and checkpoint
objects. Admit the exact bound parent/name and its live regular inode,
with at least one other link. Admit the whole selected range prefix only
when the existing full checkpoint can reconstruct it for that same inode.
Use one transaction and dataset generation. Reuse the same checked
content chunk, layout and extent-map rewrite as full sync. Replace the
parent, directory and one file inode as in clean alias unlink. Advance
the file's data version and mtime from the range; update its ctime and
link count from the namespace edit. Preserve inode identity, allocation,
live handles, file size and every other name. There is no second format:
three additional content objects share one superblock, manifest, and
signed root with the namespace edit. The chunk comes first so the layout
binds its exact placement birth. No extra selector transition is needed.

The range's old root anchor is exact. A namespace-only successor would
invalidate that anchor without incorporating the acknowledged data;
changing only native replay would also disagree with FUSE. Two separate
publications would avoid that mismatch but would copy the manifest twice,
reserve two independent prefixes and allow a later unlink admission to
fail after media changed. Do neither. Use the existing exact staging
credit for the combined graph; reject an unsupported layout or prefix
before staging. Use the normal owner fence after publication or append
window rotation starts. This repairs a measured correctness failure;
it adds bounded chunk work relative to a clean unlink, not a path to
manifest parity. The current manifest and exclusive writer still limit
scalability; the shared manifest work must retain these guarantees.

Before normal selector publication, the old root plus its selected head
continues to serve both names and the acknowledged bytes. Recovery must
independently reconstruct the name removal and the range overlay from
that same predecessor. Identify the candidate from authenticated objects
and their staged positions, but seal only after matching the entire
planned graph, exact receipts, and Pool successor. Keep pure checkpoint
repair and clean namespace repair distinct; a damaged combined candidate
must not fall back to either. After selection, normal native and userspace
admission must see the range as covered by the new data version. Retire
its old head only by the existing reuse path after confirmation. The
[model](../../proofs/local-namespace/NativePendingAlias.v) checks the two
visible states and the exact-match premise for repair; it assumes sound
media admission and a complete acknowledged overlay.

Require the matched ext4 history without `fsync`, including same- and
cross-directory names on inline and indexed parents. Cut after prepare
and after normal selection; test exact read-only predecessor and repaired
successor, cold FUSE, corruption refusal, same open inode, and retirement
on a later overwrite. Unrelated or mixed pending ranges, wrong name,
last link, reserved shapes, or exhausted credit must not stage the edit.
Do not treat this subset as arbitrary write/namespace interleaving.

### Refill native named filesystem rollover credit

The unchanged `generic/001` on `f0a0a4958` completed four iterations before
create and then unlink hit `ENOSPC`. The retained 2 GiB image had 4,541,417
append bytes available but only 12 admission records left. The publisher
checks the record quota before the byte quota; the native filesystem's
retaining rollover cannot restore record credit. Raising the cap retains
more history in memory, and adding disk space does not change this limit.

Use the existing raw span activation with a filesystem-specific projection.
Under exclusive member custody, start from the exact selected Pool receipt
and its immediate predecessor. Protect all objects and placement receipts
reachable from both authenticated filesystem roots, including their manifest
and superblock. Use older admitted filesystem graphs only to nominate obsolete
pairs. Identify each omission by an exact object and placement birth; absence
from a partial scan or the raw index alone does not authorize retirement.
Preserve the selected receipt, canonical root and reservation marker. Do not
project mixed root kinds, snapshots, unresolved reclaim or pin state, or an
active native range log without proving their protection. Keep detached
readers' immutable resident bytes independent of the disk inventory.

Quote both record slots and bytes before writing a successor. Refuse a clean
no-fit without changing the selected span. Stage the descriptor and initial
stop only in predecessor-free space, select and read back both copies, then
retry the same exact graph. Never append through the old cursor after starting
activation. Keep the existing format and recovery fence, and bound the walk
and staging memory. Projection on rollover moves work off ordinary writes but
still walks history on the writer's path; it is not the final incremental
retirement design. A small host must fit that peak, and a busy host must pay
its latency rather than treating reclaimed bytes as free work.

Require unchanged `generic/001` on the matched 2 GiB carrier, repeated
mounted churn that restores both kinds of credit, and a cold readback of live
and predecessor-dependent data after each selector cut. Also test corruption
and pinned or unsupported protection state without destructive reuse. Reject
this mechanism if the writer still exhausts admission credit with a bounded
live set or if the recovery cuts lose an acknowledged byte. Compare complete
runs at equal durability; a row that fails later is not a performance pass.
