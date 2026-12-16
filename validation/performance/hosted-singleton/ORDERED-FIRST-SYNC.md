# Where the first mounted file sync waits

The first `fsync()` in a wave grew more expensive when the Pool used
split root publication. The detailed trace put the median first sync at
211 ms for 48 files, with 146 ms inside root persistence. The final file
barrier was below 0.1 ms. This points to the work before selection, not
an extra barrier at the end of the syscall.

The probes time the ordinary Linux FUSE adapter and current filesystem
and Pool path. Each run used a fresh 512 MiB singleton loop member and
precreated files. Each wave wrote 16 KiB per open file, synced the first
file, then synced and closed all file handles. Two runs at each width
captured eight waves per run. Both rounds of instrumentation reopened
all files byte-for-byte after clean export. No runtime change or new
recovery claim follows from this trace.

| First-sync span | 2 files, median (ms) | 48 files, median (ms) |
| --- | ---: | ---: |
| Application wall time | 57.93 | 211.25 |
| Adapter preflush | 11.36 | 7.65 |
| Commit buffer drain | 9.68 | 48.09 |
| Grouped Pool seal, inside drain | Not taken | 44.29 |
| Root persistence | 27.77 | 145.93 |
| Encode and validate root graph, inside persistence | 0.32 | 12.41 |
| Combined reclaim plan, inside persistence | 3.55 | Not taken |
| Combined selection, inside persistence | 24.09 | Not taken |
| Separate metadata seal, inside persistence | Not taken | 23.00 |
| Fallback reclaim plan, inside persistence | Not taken | 12.68 |
| Fallback root publication, inside persistence | Not taken | 65.65 |
| Final file barrier | 0.038 | 0.045 |

These are medians across 16 first syncs at each width in the detailed
trace. Nested rows overlap, and medians do not sum. The coarser trace
ran faster: the median at width 48 was 99.37 ms, with 62.00 ms in root
persistence and 26.71 ms draining write buffers. The branch split and
relative cost persisted. Neither round measures the effect of removing a
barrier or isolates CPU time from I/O and scheduling. The owner-lock
probe starts inside the file sync; it does not measure kernel queue wait
or contention under concurrent clients.

The wide waves entered the combined checkpoint decision, then took its
fallback. At that seam, `stage_filesystem_checkpoint` bounds the queue
copy to 64 KiB of encoded debt and 256 newly obsolete entries. The
follow-up below distinguishes that gate from the Pool decision.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Source base | `a3a695a7b3bb2939e631de87ac3f741453cd54dc` |
| Coarse probes | `4ef9949d00a6c2f353196f9f5d76b9592b2976fc` |
| Detailed probes | `4edd47d3cabf6c54f5c21d68a7793e5aa0d56635` |
| Mounted fixture | `18fc0b0fb821e8ba9866d4744198b68b2bde2e67` |
| Detailed binary and fixture manifest | `806c44a15ba74dd0532d6265d6489ab9617f5872306185a08c57cbd04570b503` |
| Coarse run | `343ee6753d2cc2aa67b28b09750173f270110a59e06a20833640fd2d9a9c2ce5` |
| Detailed run | `54a7f04068c8ed31267e564055771b529ff6717706834484a21868ef6d5681fc` |
| Guest kernel | Linux `7.0.0-44-generic` |


## Existing reclaim debt triggers the split

A mounted follow-up observed the queue size at the decision itself.
It ran eight waves per width, with fresh 512 MiB singleton loop members
and 16 KiB writes to precreated files. Every wave synced and closed each
file. All four runs exported and reopened read-only with exact names
and bytes. The queue size here is the encoded size estimate for the
whole live queue before adding the current wave's obsolete keys. It is
not a measurement of new bytes written to the member.

| Files per wave | Existing queue bytes, min–max | Newly obsolete entries | Combined Pool publications |
| --- | ---: | ---: | ---: |
| 2 | 3,404–4,874 | 6 | 8/8 |
| 16 | 30,788–36,374 | 20 | 8/8 |
| 32 | 69,848–80,138 | 36 | 0/8; filesystem declined |
| 48 | 114,284–129,278 | 52 | 0/8; filesystem declined |

A second comparison alternated two stock and two wider-limit runs at
48 files per wave, using the same instrumented executable. The wider
arm raised only the ordinary filesystem queue-copy limit to 128 KiB.
It left the 256-entry bound, Pool admission, receipt funding, and
publication order unchanged. Each arm saw the same queue size on each
wave. Both stock runs took the early filesystem split in all 16 waves.
All 16 wider waves passed that gate, but none qualified for combined
publication at the Pool layer. They used the fallback inside checkpoint
selection. All four runs reopened byte-exact.

First-file sync run medians were 130.0 and 134.8 ms under the stock
limit, versus 176.6 and 283.5 ms under the wider limit. These were traced
runs, not an uninstrumented performance gate. They show no benefit for
this limit change. The follow-up below identifies the Pool check that refused the wider
waves. Keep both limits unchanged.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Unchanged budget probe | `d8fdd91696556b57263c22115e1d6a08b978a30d` |
| Test-only wider limit | `d5c56108bbe0ff7ff06e83258153425c9b2fe7c5` |
| Mounted runners | `1c766cfe769161173e6326ca292fff813081b1b8` |
| Width sweep | `1d9cc93beca5516b9fed89c1bee49ccdd437a9079f3fc2b6a8d9f1f8315e8619` |
| Limit comparison | `0df400a391ca9a89744c045923972d15291fda90121e3ad10d0250a7b83008db` |
| Limit binary and runner manifest | `0aee3234cd92ca82c364ea44b47d77abbf2b0be4e37e12924988407c92aa8f16` |
| Guest kernel | Linux `7.0.0-44-generic` |


## The Pool object cap refuses the widest waves

A third run set the same test-only 128 KiB filesystem limit and traced
the Pool's ordinary quote without changing its decisions. The runner
used fresh 512 MiB singleton loop members and eight waves per width.
It wrote 16 KiB per file, synced each handle, and compared names and
bytes after clean export and read-only reopen. All three widths reopened
exactly. These runs diagnose admission; they do not compare latency.

| Files per wave | Transaction metadata objects | Total quoted objects | Framed bytes per member | Combined checkpoints |
| --- | ---: | ---: | ---: | ---: |
| 16 | 34 | 55–56 | 64,117–79,669 | 8/8 |
| 32 | 66 | 100–104 | 117,722–151,880 | 8/8 |
| 48 | 98 | 145–149 | Not evaluated | 0/8 |

Every 48-file wave exceeded the 128-object cap before the Pool priced
framed bytes or member append space. One of the eight waves also needed
more receipt generations than the existing durable reservation covered.
The receipt ceiling alone does not explain the other seven refusals.
The 32-file result shows that the filesystem queue-copy check can be the
only refusal at a smaller width, but does not show that a larger copy is
a good default.

The object count includes transaction metadata, new reclaim pages,
the reclaim index, and both roots. In the 48-file fixture, subtracting
98 transaction objects and the three fixed objects leaves 44–48 new
reclaim pages per wave. This accounting follows the pinned singleton
call path; it is not a measurement of new bytes written to a member.
Existing page encoding already reuses unchanged content-addressed pages.
A useful candidate must reduce the number of dependencies or carry a
bounded presealed set into selection. Keep the selected predecessor and
its pages reachable until the successor is durable. Check exact member
readback, owner loss on both sides of selection, and complete receipt
funding before measuring first-sync and full-wave performance.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Pool quote probe | `12c1c7a2e7a2663ee9267852906f0b8218525c44` |
| Mounted quote runner | `33c6f2b9d4622cb965880110d22b639dce7ee943` |
| Binary and runner manifest | `a7479b988feedef1824941d5aaa4d7b5734c39eaac9bacbd8ccb286122f28916` |
| Mounted quote results | `24565ff11aa750e1136ea83521439d9c2628d6eb0267bce897511b004e7f91d7` |
| Guest kernel | Linux `7.0.0-44-generic` |


## Small extent maps account for a third of the object quote

The same mounted runner added a counter at transaction staging. It
counts newly staged inline map roots that have no separate extent pages.
It does not count retained maps or measure receipt or frame bytes. Both
widths used the test-only queue limit. Each ran eight waves and reopened
byte-exact after clean export.

| Files per wave | New inline maps | Encoded map bytes | Total Pool objects | Combined checkpoints |
| --- | ---: | ---: | ---: | ---: |
| 32 | 32 | 5,504 | 99–104 | 8/8 |
| 48 | 48 | 8,256 | 145–149 | 0/8 |

Every map body was 172 bytes. The seventh 48-file wave had only 69
receipt generations remaining, so lowering its object count to 100
would still not fund the append. That estimate also assumes no change
in other dependencies. See the [bounded small-map design](../../../docs/design/foreground-storage-redesign.md#bound-the-small-extent-map-closure)
for the proposed trial. No packed format was written in this run.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Inline map counter | `d5c9d894b5a73d4d8888ba395f5ad1686cca446c` |
| Mounted quote runner | `33c6f2b9d4622cb965880110d22b639dce7ee943` |
| Binary and runner manifest | `01b8764e29d20cb58abd98b50ae10db2dd2f54dbf66ec271b47575e61c8d731d` |
| Mounted small-map results | `92addb7eb3ac87896488e6978f674863e2469ac4c6665b09c60ec07124943bb9` |
| Guest kernel | Linux `7.0.0-44-generic` |


## Prototype: decode bounded small-map pages before writing them

The prototype checks the page size and both embedded map counts before
calling the extent-map decoder. Each page carries canonical inline map
records with their original file identifiers and logical births. The
userspace recovery reader rejects duplicates across a page and a
standalone map, out-of-transaction births, and damaged bodies. The
focused Linux run passed all 16 extent-map tests, including three new
checks. It did not mount a grouped page or exercise a grouped writer.

The Rocq model checks that replacing or splitting a map preserves its
siblings, that an ambiguous or damaged selection does not supply a
value, and that a still-reachable physical birth cannot retire. It
assumes the authentication and reachability inputs are correct.

Keep the writer disabled. The native growth, fold, and unlink paths
read a standalone map per manifest edge. They must replace or remove
one member without discarding its siblings. The offline checker also
reconstructs standalone keys and must use the selected page authority
instead. The tested userspace decoder alone does not qualify the
layout, crash recovery, or performance.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Candidate decoder and model | `7e1c2c1cb47dccb10ec6288691f0e1736c538f26` |
| Rocq check | `e713f0cac5aeaab8e83acf322cfc08fa6a89b1f16d961f71460353f3e05937d6` |
| Focused Linux tests | `5872cb1a2c8f883f5233033d3d2b3fae42333f3a0f04a7f4bbe7613d7b515169` |
| Linux test binary | `ef19270bd189ca43f23edc53f371ce66ab4f4469eb81a37343c926aa55b479b2` |
| Guest kernel | Linux `7.0.0-44-generic` |


### Share the page parser across both carriers

The next prototype shares one parser for the page framing and embedded
counts. It borrows each member from the page without copying or
allocating. Userspace still decodes and checks that member's canonical
map. The native growth and fold planners use the members to price the
locator frontier. They refuse a grouped target instead of replacing its
whole edge. The native unlink planner also refuses a grouped target.
Those native paths need a module build and mounted tests.

The 16 focused userspace tests passed again on Linux. The shared parser
also built without the Rust standard library for x86-64 Linux. The guest
had no prepared Rust kernel build tree, so this run did not build or
load the native module. No writer emitted a grouped map.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Shared framing and native planner prototype | `0f999d201827a2bed564c29f01dfbebd9b193bdf` |
| Focused Linux tests | `f46dc018b6aea11ec43abd24d6b76d29065134c4a5cae11f7adbb13c00010cca` |
| Freestanding parser build | `ce650828d05850afc135d4a680d1e2299332aaf768490ed2a6f5696a0f577985` |


### Check the selected page in the raw offline diagnostic

The offline checker now uses the extent edges authenticated by the
newest raw quorum candidate. It no longer reconstructs a standalone
object key for each in-memory map. Normal raw recovery keeps its
existing fallback policy; the offline checker does not use a successful
fallback to pass a damaged newer candidate.

The Linux fixture reopened a signed root containing two maps in one
page and no standalone copies. The offline check passed and recovered
both logical births. It then reopened a newer signed root that named a
truncated page with no exact copy. Ordinary raw recovery restored the
previous root. The offline check refused the newer root. An earlier
fixture that appended a bad copy under an existing key instead found the
original exact bytes in object history.

Eight offline checker tests, 16 extent-map tests, and 51 recovery tests
passed. These filters overlap. Rocq checked the no-fallback rule given
an ordered quorum candidate list. No mounted writer, native mutation,
or timing result follows from these checks.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Offline checker prototype | `ebd20aff5845a9e3d71643c0c0cec32affbec72c` |
| Rocq check | `c19d05a374460aff813d8d23e570f5efa8f4ee99c1674619d5cf501476e2ed03` |
| Offline and extent-map Linux tests | `b13dc6c1117e9b2abc4179abc6ba3ab568cde3f69ea8e486da1cb3911750ca43` |
| Recovery Linux tests | `c108d93bb93142e4dc277275cb212fb7b480d3c541fea6ba0103c5809a64863a` |
| Linux test binary | `433a0f9ff8d3add3ed35a68d086fbb0258bcc0631498e74ef9ecc0119efcb2ca` |


### Preserve grouped pages across full and incremental receive

Receive now stages the exact extent objects named by the validated
stream manifest, in manifest order. Re-encoding the decoded maps would
replace a shared page with standalone objects. The receiver checks the
key in its destination dataset keyspace and verifies the staged graph
under its own signing key before the existing Pool root selection.

The Linux test built signed streams with a grouped page, then used the
full and incremental receive APIs on disposable file-backed media.
After full receive, the destination reopened with both files and the
exact grouped-page key and bytes. A truncated update was refused; the
previous page and files reopened unchanged. A valid incremental update
changed one file and preserved its sibling. The destination reopened
with the exact replacement page. All 34 send/receive tests passed.
The fixture supplied the pages; no mounted writer emitted them.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Receive prototype | `f55856bd5b` |
| Full and incremental test | `87c492a250b8be28345db51309e823c79680ff71` |
| Rocq page-identity check | `cd49cfde605b72a555c34feebdb0c39678afa61727e78622d5f39dd9c6bdcbac` |
| Focused Linux tests | `e2a6b4089ab6af8654c7bb038020e038ea126fdbc7e357ee830ff35f0a2608a6` |
| Send/receive Linux suite | `4ab045995da91a6bc68d2ed6a2965a58b41db669abc80b015dfad721bee89301` |
| Linux test binary | `0c92b67488244a1f459e8950a133f95e4aac51d590d24dcfc93dda5677fdf376` |


### Retain the grouped page through exported singleton rebake

The fixture seeded a signed named filesystem on an exported, file-backed
Linux singleton. The existing bounded rebake moved one content chunk and
carried the grouped extent-map edge unchanged. A cold read-only import
verified the page's key, bytes, and exact receipt identity, along with
both files and the retained snapshot reference. No rebake runtime change
was needed.

Flipping a byte in the selected page refused the move before staging.
The append frontier, write count, selected root, and receipt reservation
were unchanged. Restoring the byte let the same fixture complete the
move. The signed rebake filter passed 20 tests. It skipped one existing
case that requires an injected staging `fdatasync` error. This was an
exported Pool test, not a mounted grouped write or power-loss test.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Exported singleton fixture | `55ea73e8693fb6cb6484c64ad3471d21b44f45e4` |
| Focused Linux test | `7359771dc0afdf9bd9927c3beef103c125f705d3603cc932e3080cb4b0e128e7` |
| Signed rebake Linux tests | `c605ac1897846d8f73f6bc2f82a1b1c8a021eae57e921e80e7e382768e277cef` |
| Linux test binary | `25705afae803edc50a97e363171a7c956db27877d72affd8111c3c847799caec` |


### Replace one grouped map during a dense native fold

The prototype keeps the fold's existing object count and write order.
It replaces one map within the selected page and copies the sibling
bytes unchanged. The shared framing code rejects a missing target, a
wrong inode, a nonadvancing map birth, or a replacement above the
4 KiB page limit. Edits that need a split are outside this fold path.

The Linux test changed the middle member of a three-map page and
compared the exact bytes on both sides. All 17 focused extent-map tests
passed. Rocq rechecked sibling preservation and retirement rules, and
the replacement helper built without the Rust standard library.
These checks did not build the native module or run a mounted fold.
The grouped-page writer stays disabled.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Native fold prototype | `496f7cead9` |
| Shared framing test | `6b931fb501e3a5a3a7d809d51539f3dc6140e302` |
| Focused Linux tests | `d8178a857b698d7445b8306ed93ee3efe7b78db261b397ed30aa77a18f050ae4` |
| Rocq check | `7b444a22aafb6a03c88f9ec521a56c4a0c798c48fd7a7059b13d36d7426d22a0` |
| Linux test binary | `4491646ac7161e9810d4eef8a30b504859bc6007ab2f4d3a80f3553f8d673f66` |


### Include the shared parser in native build inputs

The POSIX module imports the grouped-map parser from the filesystem
crate. The Nix source filter omitted that file. The prototype now
includes it in the module input and tracks parser and ordinary mount
changes in the QEMU smoke trigger. The static check found all nine
explicit module-entrypoint imports in the filtered source.

The disposable Ubuntu guest stopped before compilation: it had no
prepared Rust kernel build tree. That failure is separate from the
source omission. Build the unchanged module first against a prepared
copy of the pinned Linux 7.3.8 kernel, then build the prototype and
exercise it on a disposable mount. No native module or mounted result
is established by this check.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Native build input fix | `c9557efca0ee5eaafd8fd5056ccbcbb32e8d6dea` |
| Static source closure check | `c6238660ad52eec830844d1778b82b5d1b7750fea1b58a1e0a7941af786da154` |
| Guest build refusal | `9fd81a93c2c0a6d4346e8ca31513e88065e188219c40f8a62555954b066d9d98` |


### Preserve sibling maps when removing a grouped member

The shared removal helper preserves each sibling's bytes and logical
birth. Removing a member from a two-map page returns the other map's
standalone body. Removing a member from a larger page returns a smaller
group in the same order. The helper validates the full page before
returning either form.

All 18 focused Linux extent-map tests passed. The removal test covered
every target position in pages of two to four members, a missing target,
and truncation after the target. Rocq checked target exclusion and exact
sibling preservation, including collapse to one standalone member.

Native unlink and replacement rename still refuse a grouped target.
Their planner must distinguish a vacant output key from an existing
standalone body with an exact receipt. The existing recovery check must
reconstruct which objects were staged before the fixed metadata suffix.
No native module or mounted unlink was tested.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Shared removal helper | `95cd8922c9` |
| Removal test and model | `8d62f0cd3a9ba6482b5621f987f7a4fce96eed9d` |
| Focused Linux tests | `6dbd19f5de8c4f65b5775dcda57c5b182be25487efd920c59219068dabaa130a` |
| Rocq check | `e8cc69c557b55c3b3a439d9a56db109b6ce31b6dfdd97ba6b3aeb517dab1e953` |
| Linux test binary | `40fd37419185472de2885af4b072edacf11d92df9c4fec36fb19664ff2aec721` |


### Stage or reuse the surviving map during native unlink

The last-link unlink prototype edits one extent-map edge. It stages a
replacement if the object and receipt keys are both vacant. If both
already exist, it checks that the current pair predates the selected
source page and verifies the receipted payload against the exact bytes
from that page. It refuses a partial pair. Replacement rename still
refuses grouped targets.

A staged replacement goes before the existing directory-page prefix;
the fixed metadata suffix is unchanged. Recovery uses the prepared
sequence only to locate a candidate. It replans from the predecessor
and checks the exact graph and receipts before sealing.

All 19 focused Linux extent-map tests passed. The new shared test covers
vacancy, existing pairs, incomplete pairs, and late receipts. Rocq checked
that reuse excludes receipts outside the predecessor prefix or at or
after the source-page receipt. Neither check ran the native kernel
module or exercised mounted unlink recovery.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Native unlink prototype | `f54d00909a` |
| Shared test and model | `b7efd20dbe1cc5181c85b47f73dc79e1dada233e` |
| Focused Linux tests | `0b74eb9897a91590a44b4c0be770ca2a98ed675df78e60d0ea90c28efb0ca791` |
| Rocq check | `3c345e682dd0c3f1bbb8cbb248f527b4f15ae1694efe2ce55ebe0af029cba68c` |
| Linux test binary | `54a8b0c1f4143512a8493c3e88122947a2e7e4a8c8358c495fd2357ec5717616` |


### Cold-open exact grouped unlink successors from member media

On a disposable file-backed Pool, the fixture staged two signed unlink
successors. The first reused a standalone survivor and its existing
receipt. The second staged a smaller group. A cold read-only open saw
both original names until the fixture selected the successor. After
selection, it saw only the survivors and verified their bytes, logical
births, and exact placement receipt. The old page remained on media.

Flipping one byte in each selected replacement made read-only open
refuse instead of falling back to the predecessor. Restoring the byte
restored the selected root and receipt. An initial run also caught a
fixture error: moving the extent row after the superblock broke the
ordered manifest check. Keeping the original extent-row position fixed
that fixture, with no change to recovery code.

The grouped unlink, rebake, and receive tests passed. The fixture used
the userspace Pool publisher. It did not run native unlink, recover a
native prepared witness, or simulate a power cut.

| Evidence | Revision or SHA-256 |
| --- | --- |
| File-backed successor fixture | `9341d9e1a3fd88da4c1269e47a57b050784755d0` |
| Grouped Linux tests | `7f40067f6b5dc58ae2c44d87f3e411e8d69ec137d9227840deecb4b4fcb7afe6` |
| Initial manifest-order failure | `5059c89c170d8a0ecad461bdde72393d076337ff9bb1e6d14c70cded747d9f77` |
| Linux test binary | `356dc39749b0c16e1f1ad647c053715df7675eee670413a35107457eb987c59a` |


### Unlink from grouped pages on the native Linux mount

The grouped-page prototype passed four native unlink cases on Linux
7.3.8 inside nested KVM. Both exported single-member fixtures mounted
through the kernel owner. Removing one file from a two-map page reused
its sibling's exact historical standalone object and receipt. Removing
one file from a three-map page selected a new page with both surviving
maps. The runner compared the exact survivor bytes, logical births,
object frames, and adjacent receipts after cold reopen.

For each layout, one run cut the guest after Linux acknowledged unlink.
The other injected an I/O error on the first normal selector write.
`unlinkat()` and directory `fsync()` returned `EIO` on the fenced mount.
The two normal selectors still named the predecessor and the witness
named the successor. A read-only reopen recovered the old view without
writing. A writable repair of the intact copy selected the exact
successor. On a separate copy with one altered byte in the prepared map,
the kernel reported a checksum mismatch at that map's payload offset and
refused the mount without changing any bytes. Both seeds stayed unchanged.

The unchanged kernel module passed all four ordinary alias-unlink and
two last-link controls on repeat. The first control run stopped when a
FUSE recovery mount could not find the live owner interface. Nine fresh
copies passed that phase; the cause remains unconfirmed. The first
candidate run refused the internally seeded Pool labels at import.
Creating the seeds through the ordinary Pool creator fixed the label
geometry without changing native admission. One further test stopped
because it expected the wrong errno for selector I/O failure. The
passing test checks the actual `EIO` and independently checks the live
fence; the media and recovery assertions stayed in place.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Kernel image | `d6f231090263764d820d5564fadf773760132d3809f1b9f2fdd667b99329a38d` |
| Baseline source | `1c35e167a5b1f5c2e40f9c0d5d6aa677041f02d7` |
| Baseline module | `2f60212eb2d2acc0f7c7670a49c257eedacd75ef5c4c512c2483673d80bd4dac` |
| Candidate module source | `ab70d99320114bc5112f1c604041d547d441f4b9` |
| Candidate module | `0c706be4358004915413c1660f00c5c7b4645aa32fb2e26489f14dee7d756f0d` |
| Exported seed and fault fixture revision | `06f7a3be05382099cc8fbb27bc03bf19ad2b90d4` |
| First control log | `4d7f1ab2997c41f1b6100a463817dc5862d7834a24db628cbadc10f6eaf66d7f` |
| Control repeat and first candidate import log | `3bfb8dc57d358d14c4e23458c4bb125c3e3077558e8bac37acc3229cfb48aace` |
| Final grouped run log, 16 boots | `df462d512a4243881f2560e6db7f727cb36e6eb2334ab574e488407fc9f74410` |

This qualifies last-link unlink for two seeded shapes on the pinned
prototype. It does not qualify replacement rename, grouped map creation
by the ordinary writer, power loss, or performance against OpenZFS.

### Read grouped pages through an ordinary FUSE mount

The grouped-page reader mounted two exported singleton fixtures through
ordinary FUSE on a disposable Linux guest. Each fixture held a named
filesystem with two or three 4 KiB files and one signed grouped map. The
unchanged owner mounted the Pool root but refused to mount the named
filesystem with `inconsistent immutable extent map pages`. It did not
fall back to direct device access. The candidate mounted both named
filesystems, listed the expected files, and returned every byte.

Each trial used a fresh image copy attached as a read-only loop device.
After export, each copy matched its source byte for byte. The result
shows why readers must be upgraded before any writer emits grouped maps.

For the negative controls, the test flipped one byte in the selected
map body on a new copy of each image. The candidate kept the Pool root
readable through FUSE, but refused the named filesystem with
`canonical manifest metadata object has no Pool placement receipt`.
The CLI refused direct-device fallback. The damaged copies kept their
post-damage digests through export, and the original images kept their
initial digests. The user-facing diagnostic does not identify the
payload offset.

These trials do not qualify native unlink, crash recovery, writer
admission, or performance. The writer remains disabled.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Unchanged control | `1c35e167a5b1f5c2e40f9c0d5d6aa677041f02d7` |
| Grouped reader | `6f38ab8df5e2f5f1928adf6d2ff2a45cc52e0c26` |
| Exported named-filesystem fixture | `4e89a097b90a14e87282466d40b0bcdef4024bf4` |
| Guest kernel | `7.0.0-44-generic` |
| Control CLI | `c11e954340c7b0a6efbc18d9570073a11c8fd125c605bbdad03fc7d0d218c7a7` |
| Candidate CLI | `21b503f35bdd5022f3a0b48b5ca19bc59571becd3fe0c8827697a66317666f45` |
| Mounted probe | `e215ab5304d9bac1f58a4e6cebb7a74dff79fa25a094dea54908a8ba64d4f8fe` |
| Mounted probe output | `1ac6bf72c38fa9d7b96b9b55c29f53cc587ce29dada288ce5cd32bcea4f43303` |
| Damage locator | `42c1b7e3571e1882a52e611dfbdd06ffa606108e2de16bfe7852b88520ff1280` |
| Mounted damage probe | `e14b812648716c41b394cea03fbc052e4b09bf7d4a3d61747125766fae48ee03` |
| Mounted damage output | `41c38134591ca084d56802f3077fe50f9a86991cb7da0d6791300872a74815ac` |

### A directory-only edit rewrites untouched grouped maps

The candidate FUSE owner mounted writable copies of the same two exported
fixtures. The test read all files, created a sibling directory, called
`fsync()` on its parent, then unmounted and exported. It did not write,
truncate, rename, or unlink any regular file. A fresh read-only mount
found the directory and returned every original file byte.

The selected manifest replaced the grouped extent-map edge with new
standalone maps. Each untouched file received a new logical map birth.
The ordinary publisher checks the standalone key against the predecessor
manifest, so it misses a clean member held inside a grouped edge. These
counts describe the final selection after export; they do not time the
edit or attribute the full receipt advance to extent maps.

| Files | Selected map edges before → after | Logical map birth before → after | Selected Pool receipt before → after |
| ---: | --- | --- | --- |
| 2 | 1 group → 2 standalone | 6 → 8 | 79 → 114 |
| 3 | 1 group → 3 standalone | 10 → 12 | 87 → 124 |

Before enabling the writer, repeat this edit and require the selected
manifest to keep the exact group object and placement receipt without
staging new maps for untouched files. The read-only reopen left each
edited copy unchanged. Both seed images stayed unchanged throughout.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Grouped reader and ordinary publisher | `6f38ab8df5e2f5f1928adf6d2ff2a45cc52e0c26` |
| Selected manifest inspector | `1b6402e6236c37c084845c47a17d6d5f964616f6a6648e36422f614a59f05db6` |
| Mounted directory edit probe | `98c5da3b79ae9e0ba7cded8e7b14b28356fe09026dc63ef91a2d1ea4af3824c4` |
| Mounted directory edit output | `8fcaa312d4fd1495bcb7c6edecec14a3bbf555ab2b782b0fb430f778aab81b96` |

### Retain an unchanged grouped page during ordinary publication

The prototype keeps the grouped edge and its member keys when it loads
an authenticated filesystem state. Ordinary publication reuses that
edge only when it is still in the authenticated predecessor and all
members still encode to the same keys, including their births. Reuse
requires no new map object. This path does not form new groups.

The same directory-only edit passed on fresh copies of both fixtures.
The selected manifest still pointed to one grouped page at its original
location. Both the page and the raw placement receipt had identical
digests before and after the edit, and no member's birth advanced.
Cold read-only reopen found the directory and all original file bytes.

| Files | Group object sequence before and after | Final Pool receipt, rewrite control → reuse |
| ---: | ---: | --- |
| 2 | 70 | 114 → 108 |
| 3 | 78 | 124 → 116 |

A separate Linux file-backed test also extended one grouped file and
checked that publication did not reuse the stale page. It reopened both
files and verified the data. The changed group still falls back to
standalone maps; it does not yet keep the unchanged siblings grouped.
The four grouped-extent tests and 19 extent-map tests passed. No timing,
crash-cut, or matched OpenZFS result follows from these checks.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Reuse prototype | `49c0152b375f55a28db2c4bbc23dd93586c63930` |
| Candidate CLI | `69a02ce3067f68f54f7bbd0fb56218e416fea195f43d48a5bb8a02e6af02faf7` |
| Mounted probe | `f05d1af73d9060eda65a8729653a48ce3f2ecfe34300af61748bc2293b3c5203` |
| Selected manifest inspector | `8c48f52e0576b3a08443a29b0e7b3875c23550b2570a169f9546a76be6604e99` |
| Mounted probe output | `baa787ebfeb27c0aacda3e8fe5862d2a27192b5b2fbfab5f08cd81e0e267ba9e` |
| Linux test output | `d713a20b47fe2e1ec963bf777112f415d6cdbbcaf88a05c28b23e6112c8e482d` |

### Preserve untouched sibling births when one file grows

In two mounted FUSE fixtures, writing 4 KiB at offset 128 KiB to one file
and calling `fsync()` made the earlier prototype split the page into
standalone maps. It assigned new map births to all files, including
those the test never wrote. The new prototype still splits the page.
It preserves a sibling's birth only if the corresponding authenticated
predecessor edge still applies and the sibling encodes to the exact old
member key. The Pool checks the standalone body and any existing
receipt before it selects the successor.

| Files | Untouched sibling births, earlier prototype → new prototype | Historical object sequences reused | Final Pool receipt, earlier prototype → new prototype |
| ---: | --- | --- | --- |
| 2 | 8 → 6 | 35 | 116 → 114 |
| 3 | 12, 12 → 10, 10 | 47, 43 | 126 → 122 |

Each selected sibling body and raw receipt matched its original
standalone record byte for byte. The changed file received a new birth.
Cold read-only reopen verified the new range, the zero-filled gap, and
all original bytes. The seed images did not change. The four grouped
extent tests and 19 extent-map tests passed on Linux.

The mounted fixtures had reusable standalone records. A separate
file-backed Linux checkpoint test retired the old standalone body and
receipt through the Pool, reopened the Pool, and confirmed the key was
vacant. Growing the other file then selected a new receipt for the exact
old sibling bytes, with the original logical birth. Cold reopen selected
that same new receipt and returned both files. Five grouped-extent tests
and 19 extent-map tests passed with this case included.

These checks do not establish whether allocating a new placement saves
work, whether a replacement group keeps siblings packed, or whether the
change improves latency. The writer still does not form groups.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Earlier prototype | `49c0152b375f55a28db2c4bbc23dd93586c63930` |
| Sibling-preservation prototype and test | `223c0cf1577ceb62ec2d2caaac4ed73bfea844fd` |
| Candidate CLI | `e61895eaf8ea5f54b0b67371c52492f1eeef3092ef46e016b013b600ea7d9cca` |
| Growth probe | `3ba30e53dff6f77437b43f0f2e3a0d1a95074c59cf8023c0f87568f4604b4895` |
| Earlier mounted output | `488ed37b027826f5c838a4266983e5f79bc2c4ae88ece68dfdcd9fc34d53cf7a` |
| Candidate mounted output | `c3e74feadd5684db1f84f0b97f9d7b49d32db1df96d6f735b782d1072d00bffd` |
| Historical placement readback | `7ebbbe472aa23f89c8b2336fe40d58277b409cb63abb5ce74da007379de68bb7` |
| Linux test output | `51ee09e0cffed9d4761c2201b69ac5858a1b1f48454cd549fe0abea9d58b6b57` |
| Vacant-placement checkpoint test | `526f4feba449a941a931dff2ab4ee0c8a160bc81` |
| Linux output with vacancy case | `0742b32b96890aae5e3549b2d7d36ad4e700a3922b64bcd9f39ac7256c9234eb` |

### Pack new small maps before the Pool quote

The ordinary singleton writer now packs maps that already need a new
record. Each page covers one fixed inode range and holds at most 16 rows
and 4 KiB. It leaves clean standalone maps and unchanged pages in place.
The staged transaction records new births and page identities only after
the Pool selects its root.

Six focused Linux tests passed. One ordinary file-backed commit packed
18 maps into two pages. A directory-only commit on the same live owner
kept both page receipts and every map's birth. Checks also covered cold
reopen, filesystem growth, unlink, exported rebake, and full and
incremental receive. Receive used pages produced by the writer; an
altered incremental page failed without changing the selected target.

The mounted trial used the same `tidefsctl` binary for both policies on
Linux 7.0.0-44. Each arm imported a fresh test Pool, ran eight waves of
16 KiB writes, synced every file, exported, and checked every file after
read-only reopen. Both arms used the previous 128 KiB **QA-only** reclaim
queue allowance. They kept the Pool object, framed-byte, and receipt
limits unchanged. Both widths left one map alone at an inode-range edge.

| Files per wave | Packing | Maps per wave (pages + standalone) | Pool objects | Combined checkpoints | Median first `fsync()` |
| --- | --- | --- | ---: | ---: | ---: |
| 32 | off | 0 + 32 | 100–104 | 8/8 | 73 ms |
| 32 | on | 2 + 1 | 71–75 | 8/8 | 88 ms |
| 48 | off | 0 + 48 | 144–149 | 0/8 | 136 ms |
| 48 | on | 3 + 1 | 101–105 | 8/8 | 85 ms |

With packing, the 48-file quote consumed 144,748–180,003 framed bytes.
The unpacked seventh wave reached preflight with only 66 receipt
numbers left. These were independent Pool histories: packing changed
prior receipt consumption as well as the current object count.

At the stock 64 KiB queue-copy limit, both packed widths reopened
byte-exact. All 16 waves exceeded the queue-copy limit before the
combined Pool quote and used the existing separate publication path.
Packing does not fix that gate. The instrumented timing moved in
opposite directions at the two widths. Do not treat it as a production
speedup or a comparison with OpenZFS.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Ordinary writer | `7df38a37bc9ace2c51e04ee87c900d2a2e6925e6` |
| Focused Linux executable | `cd2379981d9c80bd069baed3a0c8f7f92cd0c34d3e995fd8e638af4e4f6e1a0b` |
| Focused Linux log | `0065c175e720e12eb49b9f213a5a2946841b1ec34f068732f83eb6f36ea44e16` |
| Instrumented writer | `d21f344cb4f0e7ea42218862276a339f3ca55b1d` |
| Mounted CLI | `be9c539cf4bc1d83fa8c18ee2c1fea48881d6c4b1238e44644fc8a97be1b8c66` |
| Mounted runner | `29546a813687955851d9b280af3289a3d3e99b043dbbd03ba2b4348358fc84c9` |
| Paired quote log | `3d63e31fa363543de9b5b0d1e96301eb67b2bf566098fb043d0cfc4afb392595` |
| Stock-limit log | `882fd4efa18c719bb99d1373b69456eb8cd8079ae783ec9747df7e543952441b` |

The prototype stays off `master`. Before enabling the format, qualify
writer-generated pages under mounted failure and recovery, native
replacement rename, and the complete named profile under production
limits. Compare the full durable cycle with matched OpenZFS.

### Stage reclaim changes within 64 KiB

The ordinary singleton checkpoint no longer needs to clone the live reclaim
queue to prepare a combined checkpoint. The experimental encoder merges
sorted additions with live rows and charges the existing 64 KiB staging
budget for the additions, new index, and rewritten page bodies. The Pool
still verifies each selected predecessor page. It selects the root and
queue together before the owner applies the additions to the live tree.
The on-disk format and the Pool append limits are unchanged.

One instrumented CLI ran both mounted policies on Linux 7.0.0-44 with
map packing enabled and the 64 KiB budget in both arms. Every arm synced
all files and reopened byte-exact after export. The control still needed
to copy the full queue and never reached the combined Pool quote.

| Files per wave | Old queue bytes | Overlay index + rewritten page bytes | Pool objects with overlay | Combined, control → overlay | Median first `fsync()`, control → overlay |
| --- | ---: | ---: | ---: | --- | --- |
| 32 | 69,848–80,138 | 18,834–21,564 | 71–75 | 0/8 → 8/8 | 185 → 206 ms |
| 48 | 114,284–129,278 | 31,854–35,760 | 101–105 | 0/8 → 8/8 | 148 → 87 ms |

The index and page column excludes the in-memory edit rows: 35 for the
32-file waves and 51 for the 48-file waves. The overlay still walks the
queue, encodes candidate pages and verifies the selected predecessor.
These measurements qualify the staging gate. The timing differences do
not establish a production speedup or a benchmark against OpenZFS.

All 16 focused tests passed. The new file-backed check matched the
full-copy encoder's exact index and pages, including replacement of an
existing row. One byte less than the exact staging charge refused the
candidate. Damage to an untouched page also refused it. Neither refusal
changed the selected generation or member frontier. Restoring the page
allowed the exact queue update to select.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Overlay and focused check | `ce57ad6dccbac160d3eecec695486ab42fc1b5bf` |
| Focused Linux executable | `81437df6962d81dd50e4d59566261fa41e0b3dd3cf846b522861047f638ab228` |
| Focused Linux log | `60dfa9756e86687c652eaffef6d5f2e7deb298c910036f43fe4c6623cc8dd0e8` |
| Instrumented writer | `dd1033985556d9c5a8675065ca24a003eff258af` |
| Mounted CLI | `73ca71ac3fd205aa784168ab0250d0958ae1c4476e613640b1f2a0f7c492b8e4` |
| Paired mounted log | `00aa020cb2976aaf4005f60d5b68f9f94718ddf0f16a9eb1b3c9cad0eead2713` |

### Recover the mounted root and reclaim queue together

On Linux 7.0.0-44, the mounted runner copied one exported singleton
member to three disposable loops. The seed had 384 precreated files,
32 with data, and 2,755 selected reclaim rows. Each copy attempted the
same 48-file wave at the stock staging budget. The inspector opened the
member read-only, authenticated the selected filesystem root and read
the entire selected queue. A fresh read-only FUSE mount checked all 384
file bodies or empty lengths for each outcome.

| Cut or fault | Selected queue | File contents on reopen |
| --- | --- | --- |
| Kill the owner after the first `fsync()` returns success through the combined path | Exact successor: 2,806 rows, matching the predecessor merged with 51 logged edits, and the planned index digest | The original 32 and all 48 newly written bodies |
| Exit after the prepare barrier and readback, before writing either normal selector | Exact predecessor: 2,755 rows. The prepared witness changed; both normal copies stayed byte-identical to the seed. `fsync()` did not acknowledge. | The original 32 bodies; all other files still empty |
| Flip one byte in a selected page outside the wave's edited prefixes, through the admitted loop device | `fsync()` returned `EIO`. The three selector copies stayed unchanged. After restoring the byte, the exact 2,755-row predecessor reopened. | The original 32 bodies; all other files still empty |

The acknowledged case retained the predecessor extent-map receipt
identities and all 32 existing files' birth transactions. It also kept
the inspected untouched reclaim page at the same physical receipt.
The inspector and read-only mounts left each member image byte-identical
to the image after the cut or restoration.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Instrumented CLI and inspector source | `d41735771a8758cfa65172d9c29555be56f1d489` |
| Experimental runner revision | `e5729128b8fb3cfad79acb7888ada720363d919c` |
| Mounted CLI | `a66b4854c84daecd7227999238310ccb37632930b2e1b72d83dc962eeb1e6590` |
| Read-only inspector | `c2ba786de0b18c1716141ab80e7667b95d739064633823f68c58445a45339a9b` |
| Runner | `4f791429993cc9deaf5cf968f48965c4c969199d2e5e59b5bb160b1c89dd5742` |
| Mounted log | `2f97bdc7f195d33a9bf345764900019222cad95c6dba877dab67e0836ee8436d` |

This test covers process cuts on the ordinary singleton path. It does
not cover power loss between selector writes, mirrors, or replacement of
a member in an existing group. The prototype stays off `master`.


### Compare untraced durable waves with OpenZFS

The overlay improved median throughput through export at both widths,
but missed OpenZFS first-file sync latency. Keep it off `master`.

The comparison alternated three runs per width and implementation on
one six-vCPU Linux 7.0.0-44 guest. Each run used a fresh preallocated
512 MiB loop member on the same scratch filesystem. One client wrote
16 KiB per precreated file, synced every handle in order, closed them,
and synced the directory. All 18 runs exported and reopened read-only
with exact names and bytes. Timed work starts with the first file open
and excludes precreation and verification. The throughput below also
charges clean export. No QA gate overrides or storage tracing were on.

Both TideFS arms use the packed extent-map writer and stock durability.
The control still stages a full queue copy. OpenZFS used userspace
`2.2.2-0ubuntu9.5` and kernel module `2.4.1-1ubuntu5.1`, one data vdev,
`ashift=12`, 128 KiB records, `sync=standard`, `checksum=blake3`, and
compression, deduplication, encryption, and atime disabled. The mounts
use different filesystem implementations and log layouts. This is a
comparison of the same application durability calls on equivalent
media, not of identical on-disk work or usable space at capacity.

| Files per wave | Arm | Through-export MiB/s | All-file `fsync()` p95 (ms) | First-file `fsync()` median / p95 (ms) | Loop flushes | Loop read / written MiB |
| ---: | --- | ---: | ---: | ---: | ---: | ---: |
| 32 | TideFS control | 0.782 | 26.48 | 244.04 / 605.18 | 66 | 0.137 / 5.496 |
| 32 | TideFS overlay | 1.070 | 22.36 | 208.59 / 568.93 | 41 | 1.121 / 5.426 |
| 32 | OpenZFS | 0.706 | 77.85 | 9.70 / 35.40 | 264 | 0.000 / 10.543 |
| 48 | TideFS control | 0.811 | 10.61 | 328.57 / 897.19 | 65 | 1.176 / 8.066 |
| 48 | TideFS overlay | 0.966 | 24.70 | 312.82 / 694.71 | 42 | 1.199 / 8.004 |
| 48 | OpenZFS | 0.847 | 52.52 | 11.51 / 108.00 | 387 | 0.000 / 14.949 |

Each entry is the median across runs. With eight waves per run, the
nearest-rank first-file p95 is that run's maximum. Pooling every file
sync hides the first file's wait: most later TideFS calls find a clean
file. Loop counters cover the timed wave and export, not precreation or
read-only verification, and do not identify which layer caused the wait.

At 48 files the overlay's all-file p95 also regressed against its
TideFS parent, from 10.61 to 24.70 ms. The candidate's final 48-file
round was slower than both round-matched controls. Throughput was noisy
and the first-file gap exceeded the 5% performance allowance at both
widths. This workload does not establish parity, or attribute the
remaining latency to any one phase. The next causal test should measure
fresh selected-page verification separately from dependency preparation,
selector sync, and reply. Do not trade away the current `EIO` check.

| Files per wave | Arm | Timed wave + directory sync (s), rounds 1/2/3 | Export (s), rounds 1/2/3 | First-file p95 (ms), rounds 1/2/3 | All-file p95 (ms), rounds 1/2/3 |
| ---: | --- | ---: | ---: | ---: | ---: |
| 32 | TideFS control | 4.969 / 5.679 / 4.173 | 0.147 / 0.164 / 0.220 | 605.2 / 931.2 / 429.2 | 57.5 / 26.5 / 2.8 |
| 32 | TideFS overlay | 4.232 / 2.736 / 3.642 | 0.164 / 0.134 / 0.096 | 568.9 / 450.1 / 670.2 | 64.3 / 22.4 / 20.2 |
| 32 | OpenZFS | 5.503 / 5.345 / 4.640 | 0.500 / 0.318 / 0.534 | 35.4 / 33.8 / 55.1 | 101.3 / 73.5 / 77.8 |
| 48 | TideFS control | 7.509 / 5.704 / 6.935 | 0.358 / 0.166 / 0.461 | 1014.0 / 467.5 / 897.2 | 23.1 / 2.1 / 10.6 |
| 48 | TideFS overlay | 6.023 / 6.048 / 8.012 | 0.185 / 0.162 / 0.262 | 583.5 / 725.2 / 694.7 | 32.8 / 24.7 / 10.3 |
| 48 | OpenZFS | 6.686 / 6.839 / 4.609 | 0.397 / 0.538 / 0.238 | 210.4 / 41.7 / 108.0 | 52.5 / 60.7 / 12.3 |

| Evidence | Revision or SHA-256 |
| --- | --- |
| TideFS control source | `7df38a37bc9ace2c51e04ee87c900d2a2e6925e6` |
| TideFS overlay source | `ce57ad6dccbac160d3eecec695486ab42fc1b5bf` |
| Control executable | `ca461f7e6e68c98e31da565b2ec60a4cf631e87658ec5d811b7bdfa57ace4d5d` |
| Overlay executable | `51c494cac20f0857820e8d9178537e9c7a22a685582ff193dbb449d5cd500b41` |
| Mounted loop runner | `9820e8b95388850da003638b775e897021ad1aac67fbd0810582c1872031629a` |
| All 18 runs, including per-call timings | `838739a30cc109df40e3dbff95cd205791f70f2ab6a3571ab3a1a24d958b274b` |


### Split the first-file sync into phases

Fresh reclaim-page verification was not the main source of first-file
latency in this diagnostic. The slowest 32-file wave spent 100.22 ms in
commit preparation and 113.51 ms in the FUSE callback outside the
inode-sync call. Its reclaim check took 9.33 ms. The slowest 48-file
wave spent 90.91 ms in selector completion and 25.41 ms in the prepare
barrier. Its reclaim check took 9.40 ms.

The same experimental CLI ran eight waves per width with timings on and
off on Linux 7.0.0-44. Sixteen first-file calls had a complete trace,
matched by inode. All four arms reopened read-only with exact names and
bytes. The trace collects elapsed wall time on the request thread and
emits once after each qualifying FUSE callback sends its reply. It does
not change the staging cap, write order, or verification.

| Files per wave | Client first `fsync()` median, off / on (ms) | Commit preparation (ms) | Fresh reclaim check (ms) | Queue encoding (ms) | Pool publication (ms) | Outside inode sync, inside callback (ms) |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 32 | 66.29 / 114.63 | 33.20 | 9.57 | 0.34 | 26.39 | 24.23 |
| 48 | 107.39 / 91.08 | 28.66 | 9.55 | 0.50 | 23.19 | 6.52 |

Phase columns show medians from the traced arm. Inclusive timings and
independent medians do not add up to the client median. The fresh check
accounted for a median 9.5% and 10.5% of callback time at the two widths.
The on/off wall times moved in opposite directions, and this run did
not reproduce the much longer tails from the untraced OpenZFS
comparison. It neither isolates tracing overhead nor attributes those
longer tails.

Before changing reclaim verification, separate the adapter's dirty
buffer barrier from engine lock wait, and time the all-inode buffer
drain in commit preparation. On the publication side, separate
selector activation from the final barrier. A held-I/O trial can then
show whether an independent request progresses while each measured
boundary is blocked. Preserve fresh selected-page verification and the
single Pool publisher throughout.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Experimental phase instrumentation | `7d3be4e276bcce0975780765d7611cfa10e874d1` |
| Linux CLI | `1caa5b5b90f7ec5918c05e454f26bafe2f4df04cb9b2257db0cdb47c96a6ae50` |
| Mounted runner | `c78a8dd32e6ef62f1bb255620a7c59308365c626aa52fb86b1778b964fc1b0b9` |
| Paired log with per-wave spans | `a089905d3fe61cea9ade10b72b9988213eb5cf6188d17c1303b231936812ec93` |


### Hold selector sync on the real FUSE path

An already-open direct read of a disjoint file waited in the Linux
FUSE kernel while `fsync()` held the normal selector barrier. The
runner paused the request after both normal selector writes and just
before their `fdatasync`. The read returned exact bytes after release,
and the selecting `fsync()` acknowledged. Read-only import after clean
export recovered the expected files. This is a negative progress control
for the experimental singleton writer, not a cut or a durability test.

A separate run timed eight 32-file and eight 48-file waves with the
hold disarmed. The same binary ran each width with tracing on and off.
All four arms reopened read-only with exact names and data. For each
traced width, the runner matched eight first-file calls by inode.

| Files per wave | Adapter handle flush | All-inode buffer drain | Fresh reclaim check | Prepare barrier | Normal selector `fdatasync` | Pool final barrier check |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 32 | 6.67 ms | 29.31 ms | 9.24 ms | 7.24 ms | 5.00 ms | 0.03 ms |
| 48 | 6.45 ms | 31.52 ms | 9.64 ms | 13.79 ms | 5.09 ms | 0.04 ms |

The table reports per-phase medians. Time acquiring either engine lock
was about 1 µs at both widths in this single-caller workload. The
slowest traced 32-file call spent 146 ms draining pending buffers and
97 ms in normal selector sync. The slowest 48-file call spent 73 ms in
the prepare barrier and 130 ms in normal selector sync. The shared
publisher's final check did not add a comparable wait. These timings
identify work on this path; they do not measure tracing overhead or
establish parity with OpenZFS.

Use the held selector as a regression test for the independent read
path. A candidate must return exact bytes before release, leave the
blocked `fsync()` unacknowledged, and preserve the single Pool publisher.
Reducing reclaim work alone cannot pass that test. Treat the all-inode
buffer drain as a separate write-path target: admit and prepare bounded
immutable work without waiting for unrelated writes on the receiver.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Experimental timing and hold | `37f4fef2a518a5ca9d9dbc953178e951fa20db86` |
| Linux CLI | `03490a11476d25bf0b88fcbbe0d78e41b77167d926d85f873d4b91d137c9c746` |
| Mounted runner | `134adbfd0c6e4fe41a343d575027653bda354e9cc5ab8b43417e08115794c504` |
| Hold log | `36c916a64e4ae9c58c5e37db89b4ac51f65ac33b40196036871a855f9473862a` |
| Paired timing log | `643b85aabc87a27ce5a2e359fce3a874626f9c6c0264f05300418c41cd613881` |
