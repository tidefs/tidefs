# Verify touched plain units on a held raw member

A private Linux singleton fixture read exact byte ranges from a 1 MiB
plain raw record without verifying its untouched 128 KiB units. The
existing mounted read already reuses the compact checksum from an
unchanged frame. The remaining production checks use different inputs
or domains, so this trial does not remove them from that read path.

The fixture selects a Pool root with the exact indexed location, a digest
of the header, footer and trailer, and one digest per unit. It checks
the frame bounds before issuing I/O on the held raw member. For a request
that crosses a unit boundary, it reads both complete units in one
positioned transfer and returns the requested slice only after both
verify. The fixture checks the current root receipt before delivering
any bytes. The raw pin protects addresses; it does not authorize replies.

On disposable Linux media the three focused tests passed. The reader
refused damage in the envelope or in a touched unit, even outside the
requested slice. An untouched unit's damage affected neither the exact
partial reply nor its authorization; the strict whole-record read and
a partial read of that damaged unit refused. After a successor root was
selected, the held predecessor's bytes still verified, but the reply
callback was not invoked. A fresh reader and a read-only reopen returned
the successor's exact bytes.

The reader is test-only. It does not change the ordinary FUSE path, the
receipt or scrub contracts, or the on-media format. The existing mapping
geometry and extent read proofs describe the bounds and authority rules;
the Linux tests exercise the implementation. No throughput was measured.
The next test needs a mounted mapping that publishes these witnesses and
keeps the pin through a live-view reply. Charge its metadata and write
costs in the matched comparison as well as read throughput.

| Item | Revision or SHA-256 |
| --- | --- |
| Source base | `bc1e6f5b7156fe14cda2f4db7242a2d88149636d` |
| Linux trial tip | `8ea67bcf77ece98c32ee43495a6808afd6a08b9c` |
| Linux test log | `748710b093c4808a0cd9558610f3ab041b912c4d69fce19aea5e8e1017e73ada` |

## Bind witnesses before parent selection

The fixture seals the dependency through the existing Pool path. It checks
the strict placement receipt and verifies the retained raw frame against
the submitted bytes. It derives the envelope and unit digests from that
verified frame, then records them with the exact location, length, and
receipt generation in the fixture root. This version deliberately pays for
an extra full read of the dependency; it is a correctness trial, not an
optimized writer.

A different submitted payload, damaged framing, and a damaged dependency
receipt all refused witness construction. The predecessor stayed selected.
A damaged receipt also prevented new partial-read admission. After
read-only reopen, a range crossing into the 819-byte final unit returned
exact bytes and a range past the end refused. All three focused Linux tests
passed. The object-store library suite on the preceding test revision
reported 1,386 passes, two ignored, and the same three known failures:
receiptless multi-device deletion, absent-segment capacity accounting, and
the short-payload error label.

The fixture still uses the existing root publisher. It has no production
filesystem consumer and does not qualify live reply rights, changed
publication cost, or throughput for ordinary mounts. The default 128 KiB
filesystem chunk already matches the trial's unit size. Start with a
larger plain chunk when evaluating whether partial-unit verification saves
work, and include the default layout as a control.

| Item | Revision or SHA-256 |
| --- | --- |
| Focused Linux trial tip | `d81874d041283730f061c73e6e72b6b303e69a34` |
| Focused Linux test log | `11a5e9947d94b1fc0be5012de13d6cd3aab6a06d00465eeab37ee6197ba1facd` |
| Preceding library-suite tip | `70bc99c2fbea5431875e51acb8d9f26898b6c1c2` |
| Library-suite log | `b084e38c85738445872ed00c6b92d55993aa255dc52dbc11a54f72422e5c9177` |

## Reuse the dependency seal readback

For one newly staged plain object on a raw singleton, the fixture now
derives the witness from the verified bytes the seal already loaded. The
existing path still verifies the full payload, frame, and exact receipt.
The fixture derives the envelope and unit digests before clearing that
buffer. It returns the witness only after the existing dependency finish
succeeds. It retains no reference to the buffer and adds no device read or
barrier. The extra hashing remains a cost. Reused objects have no fresh
batch witness and take no fallback in this trial.

The seal-derived witness matched the independent strict reread byte for
byte for both a full-sized group and a group with a short final unit. The
reread is a test oracle, not the witness source. A failed batch readback
returned no witness; the Pool refused a same-owner retry without moving
the member frontier. Reopen recovered the last selected root and its
exact bytes. The three focused Linux tests passed, and the existing Coq
models for readback scratch, recovery fencing, and authenticated extent
geometry and binding compiled unchanged.

These are fixture results, not production admission or speedup. Compare
the cost of hashing and publishing the witness against the read savings
on a disposable Linux mount. Use the same larger plain allocation with
strict full-object reads as one control and the default 128 KiB layout
as another. Include cold reopen and strict scrub in the correctness checks.

| Item | Revision or SHA-256 |
| --- | --- |
| Focused Linux trial | `1c40e4375ef77ad3a3bc874cd2ad5881898b5d53` |
| Focused Linux log | `43940a84c2ded2117eb99159e869ff78a4ed293c8f7a7c7098c271cb165e012c` |
| Coq log | `99a6704258822ca71cbc86001bd22c279bfa19b98dd2513510b2a59528c8e97f` |

## Member read amplification

For an interior 4 KiB read of a 1 MiB allocation, the unit path requested
134,977 member bytes, down from 1,053,467 on the strict path (87.2% less).
A 4 KiB read straddling a unit boundary requested 266,049 bytes (74.7%
less). Neither the 128 KiB allocation control nor the whole-allocation
read saved payload bytes. The unit path used three frame reads instead of
two in every case.

| Plain allocation | Requested range | Strict frame bytes | Unit frame bytes | Strict member bytes | Unit member bytes |
| --- | --- | ---: | ---: | ---: | ---: |
| 128 KiB | 4 KiB, interior | 131,296 | 131,296 | 135,963 | 134,977 |
| 128 KiB | Whole allocation | 131,296 | 131,296 | 135,963 | 134,977 |
| 1 MiB | 4 KiB, interior | 1,048,800 | 131,296 | 1,053,467 | 134,977 |
| 1 MiB | 4 KiB, crossing a unit boundary | 1,048,800 | 262,368 | 1,053,467 | 266,049 |
| 1 MiB | Whole allocation | 1,048,800 | 1,048,800 | 1,053,467 | 1,052,481 |

Each comparison read the same object after opening the disposable raw
singleton read-only. Both modes admitted the same selected root, held the
raw lease through the check, reconfirmed the root, and compared the reply
with the submitted bytes. The strict mode used `Pool::get_with_current_receipt`
before slicing. Each sample included 11 member reads for strict mode and
10 for unit mode. The 986-byte difference outside the frame reflects the
fixture's different receipt checks; it is not a payload saving or proof
of equivalent scrub coverage.

Three Linux `strace -f -yy` runs produced identical counts. The
`selected_plain_group_member_read_amplification` test emits `AMP-BEGIN`
and `AMP-END` on standard error. Count successful positioned reads on the
case's `member.img` between those markers; the frame total counts reads
inside the named object's frame, and the member total includes receipt
and root checks. These are bytes requested at the system call boundary,
not physical media traffic or timing. The 128 KiB raw-object control
matches the default allocation grain; it is not a mounted filesystem run.

The next comparison should use ordinary mounted reads with the same large
layout, retain the default layout as a control, and account for witness
publication, metadata, and whole-file reads. Keep full-object verification
for scrub and recovery.

| Item | Revision or SHA-256 |
| --- | --- |
| Linux trial | `948e34a2ba994ec7126d9db0c26c067c2e3969e2` |
| First trace | `07b5f5b20aac8c9bc3cbb2257ddb3814ef219ca2dbcfb9e78d68cd43bdd3311a` |
| Identical parsed CSV from three runs | `4374cd5fa252ce3c39b84517311774a3a1843d096716bf4be993f819806616fe` |

## Ordinary mounted strict read control

The existing strict path requested 1,051,172 member bytes for a 4 KiB
interior read at the 1 MiB allocation grain. The 128 KiB control needed
134,228 bytes. For a full 1 MiB read, the larger grain reduced member
read calls from 34 to 6, with little change in total bytes. These counts
support testing smaller verification units inside a large allocation;
they do not support reducing the default allocation grain.

| Application request | 128 KiB member bytes | Calls | 1 MiB member bytes | Calls |
| --- | ---: | ---: | ---: | ---: |
| 4 KiB at offset 8 KiB | 134,228 | 7 | 1,051,172 | 7 |
| 8 KiB crossing offset 128 KiB | 266,554 | 11 | 1,051,172 | 7 |
| 8 KiB crossing offset 1 MiB | 266,554 | 11 | 2,101,002 | 11 |
| 1 MiB starting at zero | 1,060,017 | 34 | 1,050,679 | 6 |

The [mounted fixture](mounted-strict-grain.py) uses the same pinned
baseline executable for both grains. It removes experiment environment
flags, writes separate files, syncs the files and directory, exports,
and reimports read-only. Each named sample then issues an `O_DIRECT`
read through Linux FUSE and checks exact bytes. Two isolated Linux
7.0.0-44 runs produced identical counts. The trace brackets the
application `preadv` and counts successful `pread64` calls on the member
file or its tracked duplicate, including layout and receipt work. Trace
`openat`, descriptor duplication and closes instead of using `strace -yy`
for the mount: the first attempt blocked while resolving a FUSE descriptor
and produced no read rows.

The mounted frame includes a 44-byte `VFSCHNK1` header above the raw
record framing. A plain 1 MiB logical chunk therefore exceeds the raw
fixture's 1 MiB body limit. A mounted candidate must cover that header and
anchor verification units to logical file offsets before comparing read
and publication costs. These results cover clean read-only reimport,
not power loss, physical media reads, scrub, or throughput.

| Item | Revision or SHA-256 |
| --- | --- |
| Baseline executable | `943a97ebec423e592c42a63d2d3185422dd7a5ee2596e2565b04924273f9e7b1` |
| Fixture | `79032f96821f444dbe672446d06d3937bdf9d7e3de35faa1273a7013ddea3882` |
| First successful trace | `cdbf71ad1ae25c44ae37e9abc8a9f47888098be83c4155fb707095b2c5724ed3` |
| Second successful trace | `3bac68c9818f3b6ad7b73f1dfd7fc72422dd88fc61e6e3e4a1caea80875dcd92` |
| Identical counts CSV | `2a2792efcb986078f033815ab7bef48c7448130d071ca27a22ec00e47f691118` |

## Verify logical units after the content header

The raw fixture sealed a v6-shaped plain content frame with a 44-byte
prefix and 1 MiB of logical data. It hashed the exact prefix with the
raw envelope and derived the eight file-aligned unit digests from the
existing verified seal buffer. The selected fixture root chose the
layout explicitly. The read path did not infer it from unverified bytes.

After read-only reopen, the fixture returned the exact authenticated
prefix and exact bytes from a range crossing a unit boundary. It rejected
an out-of-bounds request and a damaged prefix. A fault in the byte before
the second logical unit broke the crossing read and the strict whole-frame
read. A request wholly in the second unit still returned exact bytes.
Five focused Linux tests passed, including the unprefixed control.

This test uses the v6 byte shape without calling the filesystem encoder
or serving a FUSE request. The filesystem must check the authenticated
prefix against its selected inode, data version, chunk index, logical
length, and codec. It must also obtain the expected digests from committed
authority. Do not warm the trial by reading and blessing the target body;
keep scrub and recovery on the strict full-read path.

| Item | Revision or SHA-256 |
| --- | --- |
| Focused Linux trial | `46aa1972ab67c4a5967f0364ffe0dc5e7adbd8c4` |
| Focused Linux log | `9c7fd6010daf13d2467d88bfc41c41559b2674e0f82bfe3631e7c948a0e9fda1` |

## Mounted authenticated range trial

The private candidate serves real Linux FUSE range reads after a read-only
reimport. A normal write on an opted-in singleton seals one full plain
1 MiB chunk, then publishes its bounded witness in the same versioned
content mapping used by the existing inode path. The reader checks the
selected receipt, pins the raw frame, and verifies the content prefix and
touched logical units. Whole-file reads still use the strict path.

| Application request | 128 KiB strict bytes / calls | 1 MiB strict bytes / calls | 1 MiB unit bytes / calls |
| --- | ---: | ---: | ---: |
| 4 KiB at offset 8 KiB | 133,908 / 7 | 1,051,132 / 7 | 133,439 / 7 |
| 8 KiB across offset 128 KiB | 266,234 / 11 | 1,051,132 / 7 | 264,511 / 7 |
| Full 1 MiB | 1,059,697 / 34 | 1,050,639 / 6 | 1,050,943 / 6 |

Two runs used the same executable for all three modes. Each wrote its own
files, synced, exported, then issued aligned `O_DIRECT` reads after
read-only reimport in a disposable mount namespace. All replies matched
exactly and both traces gave the same counts. These are member syscall
bytes, including layout and receipt work, not physical traffic or timing.

The second run flipped one byte at a time on the disposable member.
A damaged content header or touched unit caused `EIO`. A small read of
an intact unit still returned exact bytes when another unit was damaged;
a full read of that same file returned `EIO`.

The trial is opt-in and limited to one full plain chunk. Its private
mapping adds 304 bytes and uses a separate dependency seal before the
parent write. The default writer emits no trial fields. This is not a
production format or shared-executor change. Measure the extra seal,
metadata and write credit before expanding the layout. Crash cuts, mapping
reuse, scrub, writable mounted read admission and matched OpenZFS
throughput remain unqualified.

| Item | Revision or SHA-256 |
| --- | --- |
| Candidate runtime | `6c369427e9a5397c8b730ca9a067dc9aed283b8a` |
| Trial branch with reproducer | `11d424ca31b0187f94aa5955f810fc8ea702e3c7` |
| Executable | `c212f1bb39ec438e3788b20de1552b46d1bb23225a5cacea71ad458f95b2b7b6` |
| First trace | `4c83aedbbc5727f714fa4b1d6e7eaf02a007ff236bc89fc5893d4206012da55e` |
| Trace with corruption checks | `a29fea52223a59910b0bcbe131637134275ee4b3c9a1e7ea837d54b2c9511a6b` |
| Corruption run log | `f5d593b1c521291b4c0f31f5ec753af3f240d4205cdfee1ea15a9511e88178d7` |

## Publication cuts and scrub

Killing the mounted owner after the leaf seal or after the mapping seal
recovered the previous empty file. After the mapping cut, the new mapping
was already on the member but had not become visible. Killing the owner
after acknowledged `fsync` recovered the exact 1 MiB file. A previously
synced guard file recovered unchanged in every case. The first two cuts
failed the writer's pending request. These are owner process-loss tests,
not power-loss tests.

The trial now reserves space for the 304-byte witness once per buffered
epoch on opted-in singletons. The completed-write trace counted these
successful member syscalls from the application write through `fsync` and
close. The repeat confirmed the call counts; strict write bytes varied.

| Mode | Member writes | Member write bytes | Member `fdatasync` | Member `fsync` |
| --- | ---: | ---: | ---: | ---: |
| Strict 1 MiB | 5 | 1,060,559–1,060,593 | 4 | 1 |
| Unit trial 1 MiB | 6 | 1,061,027 | 5 | 1 |

On the recovered, read-only mount, `tidefsctl pool scrub --json` first
passed. After a byte flip in an untouched unit, a 4 KiB direct read still
returned exact bytes. Scrub exited nonzero with one corrupt or unreadable
block. The fixture restored the byte before export. Scrub retained its
whole-object check.

The extra barrier remains a cost. These traces do not measure write
latency or whether a mixed workload earns that cost back. Keep the
private format off master while measuring that tradeoff and qualifying
physical relocation, admission under pressure, and power-loss recovery.

| Item | Revision or SHA-256 |
| --- | --- |
| Candidate runtime | `7e62121f33c1c40aa58314a94d652e7d2a909387` |
| Trial branch with reproducer | `ffb1c95a443eae42425bd4cd507f2463730e4ce7` |
| Executable | `cc7c44f29c34a44b7e6b892adefe670d142e38d27db0046810b670f1ee076a93` |
| Repeat log | `2817c41f03658939b8c897748ae34b0002b0afaf9632ebb8c48840155a775207` |
| First trace | `e63fd767e7d253267279ee4b5b3709610ec29ae2ec475812787196cc9c09b09c` |
| Repeat trace | `72c65fd07564601036800d4fe29245b4849d25af7121cd72ce148bfdadd2f29d` |

## Durable write cost and read payback

The unit trial paid back its slower writes in the read-heavy sequence.
It beat both strict controls on small reads in all six rounds. Durable
writes lost to both controls in all six rounds. The whole-file phase
showed no improvement over the 1 MiB strict control.

| Phase, median ms per run | Strict 128 KiB | Strict 1 MiB | Unit 1 MiB |
| --- | ---: | ---: | ---: |
| Write 12 files, sync each file and the directory | 298.1 | 299.8 | 377.2 |
| Read-only import through owner readiness | 117.5 | 122.9 | 131.7 |
| First 12 small reads after import | 7.5 | 43.4 | 3.4 |
| 768 small reads, including 192 crossing unit boundaries | 538.9 | 2,644.4 | 223.7 |
| Read 12 whole files | 43.4 | 56.2 | 57.8 |
| Sum of timed phases, calculated per run | 1,013.7 | 3,179.5 | 808.3 |

Each mode used the same executable on disposable Linux pools. The
fixture ran all six mode orders with one issuing client and no syscall
tracer. It wrote the same 12 unique 1 MiB files, exported, reimported
read-only, and checked every `O_DIRECT` reply byte for byte. It checked
that the pilot wrote 12 witnesses and the strict modes wrote none. Read
times sum application read calls; they exclude application verification,
open, and close. The timed sum excludes setup and export. The first-read
phase follows a fresh import without clearing the backing file's Linux
page cache; it is not a cold-media result.

Compared with strict 128 KiB, the pilot took 79 ms longer to write and
315 ms less for the 768 small reads. The total is specific to this
read-heavy mix. Before widening use, remove or justify the extra seal,
then measure write-heavy and concurrent workloads. These runs do not
qualify matched OpenZFS performance, host-wide scheduling, or a release.

| Item | Revision or SHA-256 |
| --- | --- |
| Candidate runtime | `7e62121f33c1c40aa58314a94d652e7d2a909387` |
| Trial branch with timing reproducer | `acfac1d0cb077721d60ada4e871fe16e01496646` |
| Executable | `cc7c44f29c34a44b7e6b892adefe670d142e38d27db0046810b670f1ee076a93` |
| `validation/performance/hosted-singleton/mounted-unit-timing.py` | `a1c1b71703bd64abe85f028863a098b9166f8808763a89cd1d4c98dc5fb69cd7` |
| 18 measured rows | `02b2c4a327d4b013ccf0ce8369d5800ae8ef0b9daa3075bc19428522451aade1` |
| Environment log | `7ce2de344b0973378b93595d8e32cdb0413a11fc17d45024505c7a323bf568a0` |

## One seal for content and witness

The revised pilot uses the existing dependent batch to seal the content
and its mapping together. Before staging, the writer hashes the submitted
plain chunk and its eight logical units. The parent encoder binds these
digests to the reserved leaf receipt generation. The normal Pool seal
still verifies the exact submitted leaf and parent before returning.
The filesystem selects the inode separately, as before.

The 288-byte witness no longer stores a physical offset, sequence, or
raw envelope hash. The read-only path uses the current exact receipt
and pins the indexed raw frame. It checks the raw header, footer, and
trailer format, then compares the filesystem prefix with the selected
chunk identity and verifies the requested logical units. It does not
recompute the raw frame digest for partial reads. Whole reads and scrub
retain full verification. The format is private and the two pilot
revisions are not interchangeable.

Before the batch, the new payload and witness were absent from the
member. After the sealed batch and before selection, both were present,
yet a process kill still recovered the previous file and synced guard.
After acknowledged `fsync`, the new 1 MiB file and guard recovered
byte for byte. The mounted fault tests rejected damaged prefixes and
covered units. An unrelated fault left a small read exact; scrub and
whole-file reads detected the fault.

Both modes issued five member writes, four `fdatasync` calls, and one
`fsync` for the traced durable write. The combined batch added 288 bytes
to the first write. The complete pilot interval wrote 280 more bytes
than strict; later publication records differed by eight bytes.

| Phase, median ms per run | Strict 128 KiB | Strict 1 MiB | Unit 1 MiB, one seal |
| --- | ---: | ---: | ---: |
| Write 12 files, sync each file and directory | 300.8 | 302.6 | 322.0 |
| Read-only import through owner readiness | 118.0 | 123.9 | 129.8 |
| First 12 small reads after import | 7.7 | 43.4 | 3.3 |
| 768 small reads | 541.7 | 2,645.1 | 226.3 |
| Read 12 whole files | 47.4 | 55.4 | 58.9 |
| Sum of timed phases, calculated per run | 1,024.2 | 3,194.2 | 738.5 |

All six mode orders completed with the same executable and exact
reimport checks. The extra barrier is gone, but the pilot still costs
about 6% more on the durable write median than strict 1 MiB. The read
workload, scope and cache caveats match the earlier timing runs. This
does not qualify OpenZFS throughput or general write-side use.

| Item | Revision or SHA-256 |
| --- | --- |
| Candidate runtime | `f9c3ecfe2` |
| Trial branch with corrected cut harness | `20a558a9efd075857f38182b5abe6b9f60351e7c` |
| Executable | `1f2975ff69514fafeda803f81860a9de7b817e302867eedf6a210340739d4d0e` |
| Cut and corruption log | `87649a921ac6dd9725c787b5938ee6bca7636e06221e07de99e9dcc54aedc825` |
| Write trace | `8b61e5341dbece0ac7476f732cad60b532abc718e961635fa3be083982a66a85` |
| 18 measured rows | `e0e3193eeff24173e90e0698c53199350b1428354c8135636f8ca6302d8141eb` |

## Failed readback after the member barrier

A successful member `fdatasync` did not authorize publication on its own.
The fixture returned `EIO` once from the subsequent coalesced readback.
It matched the owned member and the exact offset and length of the
append containing the private mapping. The trace showed one complete
member write and one data barrier before the injection. The owner thread
issued no further writes or syncs before the fixture killed the owner.

The initial `fsync`, a second `fsync` on the same descriptor, and
`close` all returned `EIO`. The new payload and mapping bytes were on
the member. Read-only import still returned the previous empty file
and the exact synced guard. A fresh writable import accepted a retry;
the next read-only import returned the exact 1 MiB file and guard.

The fixture used the same executable as the one-seal trial. It added
no runtime fault hook. Build `unit-readback-fault.c` as a shared library
and pass it to `mounted-unit-cuts.py` with `--readback-fault` in the same
private Linux mount namespace. This qualifies the post-barrier readback
error for this singleton batch, not a power-loss event or other layout.

| Item | Revision or SHA-256 |
| --- | --- |
| Trial branch with failure reproducer | `45d13a3345e652fc82287e6b3b718a4e302523bb` |
| Executable | `1f2975ff69514fafeda803f81860a9de7b817e302867eedf6a210340739d4d0e` |
| Mounted failure log | `15713c32f8f21dee21452d743c89df776e4071eac30e99bd8e0a0c313cf79885` |
| Member and FUSE trace | `5d5e25eb62598bdfcb8011937c083bf543568f1882366898d1f987fb29c79160` |

## First unit on the shared host read lane

The private host worker returned the first 128 KiB from a selected
1 MiB allocation without reading the rest of the payload. This trial
used ordinary `O_DIRECT` reads at offset zero on clean, read-only file
handles in writable Linux FUSE mounts. The owner read the selected
mapping and checked the exact placement receipt under a raw generation
pin. The worker copied the receipt frame, raw header, content prefix,
first unit, and raw tail into the existing sealed response buffer.
The owner confirmed the receipt, checked framing, matched the content
prefix to the selected inode, verified the first unit digest, and
rechecked the open view and handle before replying. This did not hash
the entire raw frame. Whole-file reads kept the strict path.

| Disposable Linux test | Result before releasing Pool A's write worker |
| --- | --- |
| One read worker, A's read worker held | Pool B waited without reaching the member. After A's read worker was released, both reads returned exact bytes. |
| Two read workers, A's read worker held | B's read reached its worker and returned exact bytes before A's read worker was released. A's read then returned exact bytes while its write worker still waited. |
| Two read workers, covered byte flipped before A's transfer | B returned exact bytes. A's read returned `EIO`. The fixture restored the byte before export. |

Pool B's `fsync` also returned while A's write worker waited in all
three cases. A queued rename on A completed after release. Both Pools
reopened with exact guards and synced payloads. The worker probe required
the first-unit protocol, so a native read or the old full-frame request
could not satisfy the test. The probe held workers before member I/O;
this was not a stalled-device or power-loss test.

The trial retains the host socket handoff and still admits one hosted
read per mount. It does not qualify small or crossing requests, general
host scheduling, or matched OpenZFS throughput. Measure this exact
route against native and strict hosted controls before widening it.

| Item | Revision or SHA-256 |
| --- | --- |
| Candidate runtime | `a304f830b27b2b5be358aa92c15f8eb917cfacac` |
| Trial branch with progress and fault fixture | `9cb710709272a69b26f1ba20bce3212144de9205` |
| Executable | `ab38fbeb6c79957436bb1342cba51b2ef9ac5b39ec2af1a9932b147dfb1b98b2` |
| Read worker probe | `34f0c39b6e115658eaef1ad6005e337ebe1c9ad21f5946e6ad4f534abeba2f07` |
| Write worker probe | `3358fee792bf714955b546a9056f4bdb55449dcd2936b2948411f797ab19bc13` |
| Mounted Linux log | `2303100424a7fa01d6f817faa250434cfefee7d4e487ebada4c81a23ab6035ce` |

## Hosted first-unit performance

The hosted first-unit route led the TideFS controls with one client,
then slowed with two. It fell short of the matched OpenZFS workload
in both cases. Keep the runtime private: a second untraced pass also
stopped on `EAGAIN` in the one-client first-unit arm.

| Read path | One client, MiB/s | One client, file p95 ms | Two clients, MiB/s | Two clients, file p95 ms |
| --- | ---: | ---: | ---: | ---: |
| TideFS native, 128 KiB allocation | 117.06 | 1.835 | 137.60 | 2.624 |
| TideFS native, 1 MiB allocation | 31.76 | 5.844 | 33.80 | 9.854 |
| TideFS strict hosted, 128 KiB allocation | 94.70 | 2.147 | 134.06 | 2.607 |
| TideFS hosted first unit, 1 MiB allocation | 134.07 | 1.585 | 47.67 | 7.008 |
| OpenZFS direct, 128 KiB records | 219.92 | 1.017 | 323.78 | 1.318 |

Each cell is the median of five untraced runs from the first complete
bracket. The fixture used identical 1 MiB files and read the first
128 KiB of each of 16 files after writable import. Timing includes
open, read, and close. All timed replies were exact. The fixture synced
files and the directory before export and verified all files again on
read-only import. The OpenZFS counters recorded 16 direct reads and
2 MiB per run. Both systems used disposable single file-backed members;
the fixture did not clear the backing-file page cache.

A separate routing diagnostic identified the exact worker request and
counted successful output seals. The native controls had zero worker
requests. With one client, the strict hosted arm sealed 16 results
and the first-unit arm sealed 16. One first-unit request in that sample
returned `EAGAIN` at the application despite worker completion. With
two clients, 4 of 16 strict requests and 8 of 16 first-unit requests
completed on the worker. All 16 application reads were exact in each
of those two traced arms. These samples establish mixed routing, not
routing percentages for the untraced runs. The untraced repeat stopped
after 21 completed runs; its results are not pooled with the first
bracket. The fixture did not retry either application error.

The runtime has one pending hosted read per mount. A concurrent read
can take the native path, where a strict read of a 1 MiB allocation
still verifies the whole object. That is a plausible contributor to
the two-client result. The benchmark did not attribute each fallback
or the cause of `EAGAIN`. The next gate is to identify why a completed
worker reply loses its selected view, then give qualified concurrent
reads bounded admission without relying on strict fallback for progress.

| Item | Revision or SHA-256 |
| --- | --- |
| Candidate runtime | `a304f830b27b2b5be358aa92c15f8eb917cfacac` |
| Reproducer branch | `09824de66f3d86ca2f8445e5ca404374ee2d4244` |
| TideFS executable | `ab38fbeb6c79957436bb1342cba51b2ef9ac5b39ec2af1a9932b147dfb1b98b2` |
| Host read worker | `c8e7db90faa3f9c5f62f0e262b3af87623a4c04640da2a48ec91d49b5377c819` |
| Linux kernel | `7.0.0-44-generic` |
| OpenZFS userspace / module | `2.2.2-0ubuntu9.5` / `2.4.1-1ubuntu5.1` |
| 50 untraced rows | `8878adeaed876257dc0d698ae1e21fc60700c513c11f798e2d9d193d2a04ed45` |
| Eight routing rows | `fab46ece6b3acf188defead47574dbd8c61cedddd9d4b4deb47744c70f87a1af` |
| Aborted untraced repeat log | `6cab4ac305301ae54224aff54b05564b50472b2006fb77a887bcfe58ab5b0f2f` |

## Why a completed read can return EAGAIN

A real scheduled reclaim turn drained four entries and withdrew the
open view of an unchanged file. The held worker then returned a verified
128 KiB result. The owner refused that exact FUSE request with `EAGAIN`
because the view no longer matched. The file stayed exact before and
after reopen. This trace identifies one cause of the refused reply;
it does not attribute every error from the timing runs.

| Control | Result of the same original hosted read | Reopened file |
| --- | --- | --- |
| Maintenance held at the fixture gate | Exact first 128 KiB | Exact original 1 MiB |
| Release scheduled reclaim with the worker held | `EAGAIN` after view withdrawal and a completed turn | Exact original 1 MiB |
| Truncate while the worker is held | `EAGAIN` after view withdrawal | Exact truncated file |

The fixture joined the FUSE request ID to the verified reply and matched
its inode and handle to the reclaim withdrawal. The scheduled turn reported
four drained entries and zero checkpoint bytes. This shows progress on
reclaim debt, not a physical checkpoint or reuse of the held extent.
There was no runtime behavior change outside the disposable instrumentation.

Use a separate admission decision and reply check for reclaim that can
prove the selected logical file has not changed. Keep terminal custody
and physical pin rules intact. Re-run this positive-work fixture and the
truncate control before changing same-mount worker admission.

| Item | Revision or SHA-256 |
| --- | --- |
| Trial branch with instrumentation and fixture | `5cf38e7d902ccef7b524649e42d71d4328f56e32` |
| Instrumented CLI | `38c33709199980cc01a4b9f1e771ed628fe7aae77c28aeeae328350467b6da36` |
| Host read worker probe | `34f0c39b6e115658eaef1ad6005e337ebe1c9ad21f5946e6ad4f534abeba2f07` |
| Mounted Linux log | `b0761270f7439dd282b68f2baac362e106cd68f0e30517d7c7c3fef27156a109` |

## Reply after protected reclaim

The opt-in join returned the original first-unit read after a scheduled
reclaim turn drained four entries. While the turn ran, the owner closed
new admissions from the old raw source. The verified 128 KiB result
waited on the turn's completion descriptor. The owner reopened admission
only after confirming the same mount, clean inode record, and a valid
raw source. The original request still needed its exact open-view and
handle binding. The worker's pin and byte verification were unchanged.

| Disposable Linux control | Original FUSE reply | Reopened file |
| --- | --- | --- |
| Maintenance held at the fixture gate | Exact first 128 KiB | Exact original 1 MiB |
| Protected reclaim, join off | `EAGAIN` after four entries drained | Exact original 1 MiB |
| Protected reclaim, join on | Verified result parked, then exact first 128 KiB | Exact original 1 MiB |
| Truncate, join on | `EAGAIN` for the withdrawn view | Exact 64 KiB |

The fixture released the worker while reclaim was held. It required
proof that the original result parked before allowing reclaim to finish.
Both reclaim rows reported zero checkpoint bytes. Physical checkpoint
and volume-release handoffs still withdraw views. Error paths discard
joined views rather than treating an uncertain turn as success. The
private `HostedReadProtectedReclaim.v` model checks those reply guards;
it does not prove that the real retire operation preserves selected
files or that the Rust runtime matches the model.

This test does not qualify performance, physical extent reuse, or
multiple concurrent hosted requests from one mount. Keep the prototype
off master pending those gates.

| Item | Revision or SHA-256 |
| --- | --- |
| Candidate runtime | `56533ebe104301d0552249be1455b5534f1406af` |
| Trial branch with fixture and model | `047bc0cf960ef043cef7ebfe90c626994d6aeb17` |
| Instrumented CLI | `6b6fad6da0678a6609cc303575cbdb266ebc34acbc99a6449bec2c751f15c3af` |
| Host read worker probe | `34f0c39b6e115658eaef1ad6005e337ebe1c9ad21f5946e6ad4f534abeba2f07` |
| Mounted Linux log | `fdbe268ebbc51dbe3b83a3a099dd4f14d6d4f371a3d9559e4790990c2024eebb` |
| Rocq log, five new theorems and three prior theorems closed | `7c97b18da34e49eb514d1cad5901f51c328894ece2ffd401a7bec2d34c3040ac` |

## Two hosted reads on one mount

One writable FUSE mount sent two ordinary aligned 128 KiB direct reads
to the same host service. Each file had a 1 MiB allocation with a
first-unit witness. Both requests reached the worker at distinct offsets
in the same member. The worker probe accepted only the first-unit
protocol. The mount kept two completion slots and did not start a
worker of its own.

| Disposable Linux control | Observed result |
| --- | --- |
| One host read worker | B waited until A was released. Both reads then completed through the worker and returned exact bytes. |
| Two host read workers | B reached its worker and returned exact bytes before A was released. A then returned exact bytes. |
| Two workers held | A third direct read returned `EAGAIN`; the original two reads completed exactly after release. |
| Host read process killed with both workers held | Both reads returned `EIO` and the Pool owner stayed live. |

Both files reopened byte for byte in all four cases. Saturation is an
explicit refusal for the tested route, not a third admitted transfer.
The trial held workers before member I/O; it did not stall the device.
The FUSE poll tests covered independent completion readiness and
kernel teardown. The Rocq model checks only the bounded slot rules.

Keep the prototype private. The result does not qualify performance,
general requests, end-to-end cancellation, or host-wide fairness. Re-run
the matched OpenZFS bracket with both slots enabled and count the exact
worker protocol separately from timing. Test credit retained across
interrupt and timeout before widening admission.

| Item | Revision or SHA-256 |
| --- | --- |
| Candidate runtime | `fd2c49cd8a4b7ac4ebf836a9f7faa7cc560a74da` |
| Trial branch with fixture and model | `e567ee819c79e1d039c96d91c0d8a3460b3edfcd` |
| TideFS CLI | `7c624f65184bc5f04a32162d308d57d022ea2186591ab510099bdf2032aea872` |
| Worker probe | `2d29baa99c512c24385c3e334918ae555b55b3ec063750a7245780c15f73e05d` |
| Mounted Linux log | `4a16f1bc190d01c3eb1877ebf70f4642916ba88d5076085351ebdaa514f201b8` |
| Build and three FUSE channel tests | `e62c77fc4e12f1a36113266f7665abade2b3541ada3bb80c0fad5b6ba97f8890` |
| Rocq log, four closed theorems | `f0532d0e8a885018e887fe9f2fc1415078fabe8f12825919a931ee3c625a3996` |

## Two-slot performance

With two clients on the same mount, two hosted first-unit slots raised
median throughput from 48.38 to 204.89 MiB/s. The two-slot arm won all
six paired rounds. It beat the native TideFS controls at two clients,
but reached 65% of the matched OpenZFS median. The single-client
measurements show no consistent gain from a second slot.

| Read path | One client, MiB/s | One client, file p95 ms | Two clients, MiB/s | Two clients, file p95 ms |
| --- | ---: | ---: | ---: | ---: |
| TideFS native, 128 KiB allocation | 96.12 | 2.275 | 136.89 | 2.618 |
| TideFS native, 1 MiB allocation | 31.31 | 5.829 | 32.81 | 10.117 |
| TideFS strict hosted, one slot | 77.14 | 6.760 | 84.90 | 10.742 |
| TideFS hosted first unit, one slot | 135.38 | 1.567 | 48.38 | 6.822 |
| TideFS hosted first unit, two slots | 127.44 | 1.768 | 204.89 | 2.045 |
| OpenZFS direct, 128 KiB records | 207.82 | 1.027 | 317.32 | 1.410 |

Each cell is a median of six untraced runs. All TideFS modes used the
same executable, and both first-unit modes enabled the protected
reclaim join. Each run synced the same 16 files, then timed open, read
of the first 128 KiB, and close after writable import. There were no
`EAGAIN` replies across 1,152 timed reads. All replies and read-only
reopens matched byte for byte. OpenZFS counted 16 direct reads and
2 MiB per run. Both systems used one disposable file-backed member.
The fixture did not clear the backing-file page cache.

In separate traces with two clients, the strict hosted arm sealed 4
of 16 results, first-unit with one slot sealed 8, and first-unit with
two slots sealed all 16. The two native controls issued no worker
requests. With one client, the three hosted arms each sealed 16 results.
All traced reads returned exact bytes. The trace parser joined unfinished
and resumed seal calls by thread ID; treating each trace line as a
complete call undercounted the two-slot control.

The first-unit route remains private. The result does not establish
sustained or cold-media throughput, host-wide fairness, or behavior
outside the qualified request. The [deadline trial](#deadline-custody-and-write-progress) covers retained
credit while a second Pool writes. The [signal trial](#signal-interrupt)
checks the same retention after a FUSE interrupt. The [held append
trial](#two-reads-during-a-held-append) covers two reads on the writing
mount.

| Item | Revision or SHA-256 |
| --- | --- |
| Candidate runtime | `fd2c49cd8a4b7ac4ebf836a9f7faa7cc560a74da` |
| Trial branch with benchmark and parser | `d296e2e395cdb85ece62b63a0ee2f0eebc54d0bb` |
| TideFS CLI | `7c624f65184bc5f04a32162d308d57d022ea2186591ab510099bdf2032aea872` |
| Host read worker | `c8e7db90faa3f9c5f62f0e262b3af87623a4c04640da2a48ec91d49b5377c819` |
| Linux kernel | `7.0.0-44-generic` |
| OpenZFS userspace / module | `2.2.2-0ubuntu9.5` / `2.4.1-1ubuntu5.1` |
| 72 untraced rows | `5a0db6dd15d45a357d7a40554f5936d0ee4978f78186d9bebbdf50226a7bac50` |
| 10 routing rows | `3059d61c9182ae2bb781cbe8aaf318e15d2d0dffc43bf2caa91e4cfe07e2d4ae` |

## Deadline custody and write progress

A two-second deadline ended the caller's wait without freeing the read
slot. A held peer transfer occupied the second slot, so a third read
returned `EAGAIN` before either gate opened. The peer read returned exact
bytes after its own gate opened. The timed-out worker was still held.

While that worker was held, a distinct Pool process completed an append
and `fsync` through the separate `append-write` service. The append probe
marked the transfer into that Pool's member; an `fsync` that fell back to
local I/O would not satisfy the marker check. After releasing the timed-out
worker, the fixture held two fresh reads at the service at once and checked
their exact replies. Both Pool processes exported normally and both Pools
reopened byte-exact. Three repetitions passed on disposable Linux mounts.

The one-worker, two-worker, saturation, and shared worker exit controls also
passed with the same fixture. The four occupancy and readiness lemmas in
`HostedReadTwoSlots.v` closed under the global context. They model slot state,
not the transport or kernel. The deadline trial does not qualify
nonterminal EOF retirement or same-Pool write progress with this exact pair
of held reads. The fixture changed; the runtime did not.

| Item | Revision or SHA-256 |
| --- | --- |
| Candidate runtime | `fd2c49cd8a4b7ac4ebf836a9f7faa7cc560a74da` |
| Deadline fixture revision | `ab9a67dac2f1c19e16a9d3bd12e26e8d4abe06c4` |
| Deadline fixture bytes | `708f30f5732b81531ec5028bad0e8e9c84b4103951df4a36d2950d8e9355021d` |
| Read worker hold probe | `2d29baa99c512c24385c3e334918ae555b55b3ec063750a7245780c15f73e05d` |
| Write worker transfer probe | `3358fee792bf714955b546a9056f4bdb55449dcd2936b2948411f797ab19bc13` |
| Three deadline runs | `fb7748d9ca70e68c3a8429243854d9bc36c87d0be59983377ed2a3e8c8b86c08` |
| Four controls | `68178870f9824240c5dc69b22602277ed6945a84d576806145edc48b8bfddd8b` |

## Signal interrupt

A signal changed the original caller's deadline reply from `EIO` to
`EINTR`. The caller still waited about two seconds. This test does not
show prompt cancellation or cancellation of the worker's transfer.

The fixture used a non-restarting `pread` and signaled the caller after
the worker held the exact first-unit request and the caller was asleep
in FUSE. After `EINTR`, the worker still held its slot. A third read
received `EAGAIN` while the peer held the second slot. The peer then
returned exact bytes before the interrupted worker resumed. After that
worker drained, two fresh reads reached both workers and returned exact
bytes. The Pool reopened byte-exact.

Three signal trials and three no-signal deadline controls passed on the
same Linux build. The no-signal controls again verified an append and
`fsync` on a second Pool while the first read worker remained held. The
runtime did not change.

| Item | Revision or SHA-256 |
| --- | --- |
| Fixture revision | `e86c78971260a58272afebef5f1de58f59e23471` |
| Fixture bytes | `19a1127b84112980b61571133966153a698e2a8a74d9c6b04287fc4865c353fc` |
| Paired signal and deadline log | `30428a968ef6f0f7459d717383b3bff760e8133c61fdca81b262c7153c80f6df` |

## Two reads during a held append

Two ordinary direct reads on the writing mount returned exact bytes
before the hosted append resumed. Both were first-unit requests to the
host read service, at distinct member offsets. With one read worker,
the second read waited until the fixture released the first worker.
With two read workers, the second read returned before that release.
Both configurations used the same two-slot mount and executable.

The fixture held the append before transfer into the member and kept its
`fsync` outstanding through both read replies. A rename on that mount
waited until the append resumed. Another Pool process completed its
hosted append and `fsync` through the other write worker while the first
append stayed held. After export and read-only import, both Pools held
the exact payloads and guard files, and the rename persisted.

Three paired Linux runs passed. This covers reads of disjoint clean
files, not a read of the writer's dirty range. It does not establish a
throughput improvement or broaden the eligible request class. The
fixture changed; the runtime did not.

| Item | Revision or SHA-256 |
| --- | --- |
| Candidate runtime | `fd2c49cd8a4b7ac4ebf836a9f7faa7cc560a74da` |
| Fixture revision | `77306df2ef9b67de43e76183b7dea00dc4a55ab3` |
| Fixture bytes | `22cb5e5ad797c74f8d9bcc26aa2c70c08e1e567d952556e056d2f38b84ab1d67` |
| Three paired runs | `0b876e4d3035493aa69d114a3a5b7560b0f4281f694b69f0c117af660b9d74d2` |

## Open, read, and close costs

The two-client latency gap spans `pread` and pathname open/close.
Comparing the bytes in the fixture costs about the same on both
systems. Keep these costs separate when evaluating a worker change.

| Ordinary open/read/close, two clients | Open, µs | `pread`, µs | Compare, µs | Close, µs |
| --- | ---: | ---: | ---: | ---: |
| TideFS hosted first unit, two slots | 183 | 692 | 75 | 188 |
| TideFS native, 128 KiB allocation | 677 | 798 | 77 | 140 |
| OpenZFS direct, 128 KiB records | 97 | 513 | 75 | 24 |

Each entry is the median of six per-run means over sixteen files.
These are per-request elapsed times, with possible overlap across
clients. They are not additive throughput contributions. The 72
untraced runs used the same single-member file-backed comparison as the
[width bracket](#two-slot-performance). Every request returned exact
bytes and every pool reopened byte-exact. OpenZFS counted sixteen
direct reads and 2 MiB per run.

Opening all sixteen files before issuing reads changed the route. At
both client counts, separate traces showed two sealed first-unit
requests with all files held open, versus sixteen with ordinary
open/read/close. The ordinary root reserves two distinct inode views.
It does not publish a view for another inode while both are occupied.
The two completion slots are a separate bound. The remaining reads
succeeded without the host service. Their mixed-route latency cannot
isolate hosted `pread` from open/close.

Before widening this route, move eligibility away from the lifetime of
unrelated idle open files. Bound views and generation pins by admitted
work, retain exact handle and generation checks, and keep metadata
selection off the FUSE dispatcher when it needs I/O. Use sixteen held-open
files at depth two as the routing regression: require sixteen sealed
requests and sixteen exact replies with no extra simultaneous pins.
Keep the ordinary bracket as a separate matched performance check.
Internal handoff and worker phase costs have not been attributed yet.

| Item | Revision or SHA-256 |
| --- | --- |
| Candidate runtime | `fd2c49cd8a4b7ac4ebf836a9f7faa7cc560a74da` |
| Fixture revision | `4f1124fa2ab7f95e5013b92c57ca0a0052b3bf55` |
| 72 duration rows | `827bb0887a5ef2ecd6a8a00076cf3e202ef78dcf1ba0f07b0293171f2a837eb7` |
| Four routing controls | `ecb4d2cb76cf35679b823571250aad36fff562c3a19727b4cc16873bfdb9bcd9` |
| Final fixture smoke bracket | `d7081db92f6d021ba3d88841467130adeb239c12f64b6b1509d48ad45a782a21` |

## Request-scoped view trial

The first prototype removed idle handles from the two-slot budget.
One client routed all sixteen held-open files through the host service.
The two-client traced run failed qualification: two reads reached the
service and returned exact bytes, and fourteen returned `EAGAIN`.
The same binary with request views off routed two and returned all
sixteen exact with the existing fallback.

| Held-open trace | Sealed host replies | Exact caller replies | `EAGAIN` |
| --- | ---: | ---: | ---: |
| Open-owned views, one client | 2 | 16 | 0 |
| Request-owned views, one client | 16 | 16 | 0 |
| Open-owned views, two clients | 2 | 16 | 0 |
| Request-owned views, two clients | 2 | 2 | 14 |

Three untraced rounds covered ordinary and held-open reads at both
client counts. All 192 reads returned exact bytes, with no `EAGAIN`.
Those rows do not prove which path served each read. Every routing and
untraced trial reopened with exact file bytes. The separately mounted
controls passed two-slot overlap, saturation, worker exit, signal
interruption, and deadline with a write on another Pool. Four Rocq
lemmas checked registration identity in an abstract model.

The prototype tries the live Pool lock to acquire a request view and
raw pin. It releases that lock before selecting the manifest and
receipt, but the FUSE dispatcher still performs those reads. Busy
admission and raw pin refusal can both return `EAGAIN`. The [follow-up](#request-view-refusal-attribution) identifies owner
lock contention in three reproduced failure rows. Keep the candidate
off master.

| Item | Revision or SHA-256 |
| --- | --- |
| Request-view prototype | `55991aaf936e7d07fc02434ab1ce1ee1439a092b` |
| Trial fixtures and proof | `c0684cfeaa3ad4cc79758cff4c76f31ee48ab1ea` |
| Linux CLI | `d420390dff4d63f0f0a0c668a9018f01dc01f6af4941a3c396986a9daf649afa` |
| Untraced rows | `b8707418612de7cb2fa23f6f1127a7f03156e7e3af9a6cc53d36b59b341a2087` |
| Trace failure and setup | `847049c54f57c3787a7f1d6664d42b012e2b1cb9be9ca6ccc376b287c0a2ba3c` |
| Lifetime controls | `3b28b3c7114d6619c07e09c90034cbdbe18ff6b8ca6dcc196f24e28106048408` |

## Request-view refusal attribution

The Pool owner try-lock accounted for every `EAGAIN` in three fresh
failure rows. The diagnostic build recorded which admission branch
returned, which transfers sealed at the worker, and which read replies
the owner accepted. The successful cases had one seal and one accepted
reply per caller success. The failing requests did not reach the worker.

| Diagnostic failure row | Clients | Syscall trace | Exact reads | Owner-busy refusals |
| --- | ---: | --- | ---: | ---: |
| First bracket | 1 | No | 0 | 16 |
| Second bracket | 2 | No | 8 | 8 |
| Second bracket | 2 | Yes | 2 | 14 |

No refusal in these rows came from the raw pin, completion slot, view
registration limit, or reply withdrawal. The probe did not identify
which code held the Pool lock. Syscall tracing was not required to
reproduce the failure.

In the final diagnostic bracket, the open-owned control served two
reads through the worker and fourteen through the native path. All
12 request-owned batches, including eight without syscall tracing and
four at depth two with tracing, produced sixteen sealed transfers and
sixteen exact replies each. The fixture waited for export before
collecting the owner markers and used separate owner and worker logs.
All trials reopened byte-exact. The successes do not cancel the
observed contention failures, and these are not throughput numbers.

Do not turn the try-lock into a blocking wait in the FUSE dispatcher.
The [published descriptor trial](#published-descriptors-under-a-held-owner)
checks admission without the contested lock. It does not qualify
mutation or performance.

| Item | Revision or SHA-256 |
| --- | --- |
| Diagnostic fixture revision | `34fc9c20913ae01f907a7281c882559a5dcc9181` |
| Diagnostic CLI | `b349bd773f723b2ff8f851e8bc6619b6da38497c379fdcf80d07c1c294ca394e` |
| Diagnostic worker | `3c2c08e628f488ce1515bd01ba345242ed1a9c6e7f13f9583c4496b913ddce0a` |
| First diagnostic bracket | `edef2166097b6fcb37b923aa8f32d76dae50ef1b46d26bb0a03ddd764c1ca300` |
| Second diagnostic bracket | `f8ad3e148cffe74c36771e75ab89c25b89fdecffa715d837971e62cdb01669d6` |
| Final diagnostic bracket | `2bbb6e23c4b4de1ccbabc1a5d46cfc1cd60de809d8bef7879651dfd94e3669e2` |

## Published descriptors under a held owner

All sixteen held-open files returned exact bytes through the host read
service while a test probe held the Pool owner lock. The old try-lock
route refused all sixteen with `EAGAIN` before a worker saw a request.
The comparison used the same binary and ran three times at each of
one and two clients. The fixture released the lock after the batch's
read replies and before closing its handles. All twelve Pools reopened
with the exact file bytes.

The prototype publishes owner-validated descriptors at open for a
qualified clean inode and its exact handle generation. It keeps at
most sixteen inode descriptors and rejects records with inline extended
attributes in this trial. Idle descriptors hold no raw generation pin.
A read takes a pin and a unique registration in one of the existing
two request slots **before** it selects the manifest and receipt. It
looks up the descriptor under the existing withdrawal mutex without
acquiring the Pool owner lock. Final reply validation still checks the
exact request registration and handle.

The probe holds the owner without modifying the Pool or running normal
reclaim. The result does not cover descriptor withdrawal during real
mutation or recovery, descriptor renewal after withdrawal, or workloads
that exceed the descriptor cap. The FUSE dispatcher still reads the
manifest and receipt. No throughput was measured. Keep this prototype
off master until those boundaries have been tested.

| Item | Revision or SHA-256 |
| --- | --- |
| Candidate runtime | `78d32465ec30b04b7b419b0de929e42117e65a86` |
| Trial fixture | `cf8a7d2ad448ea66fe17a1a6ecbc391a6f498da5` |
| Diagnostic CLI | `6b154abfc6c8306f16799040f860ec17a81b04975507df1d1030c201d7ce0c45` |
| Diagnostic worker | `3c2c08e628f488ce1515bd01ba345242ed1a9c6e7f13f9583c4496b913ddce0a` |
| Twelve result rows | `a83fde0635d552f723c77ab4ec75f96fc7de0b8c348869b021c348340defa56c` |
| Owner and worker markers | `cb71b7dbb45610be4fc7eb4f62cf44a629f421fc2cc2cc2229c228e0103e3602` |

## Truncate with published descriptors

The published-descriptor prototype rejected a stale worker reply after
`ftruncate`, but also refused reads through an unchanged file's
existing handle. Both refusals occurred before the writer called
`fsync`. A new open restored the unchanged file's hosted read without
reauthorizing the old handle. Three disposable Linux trials reproduced
that order.

The fixture first held the original file's first-unit transfer at the
worker and read the unchanged file through the other worker. After
`ftruncate` returned, the fixture released the held worker. The owner
rejected its reply with `EAGAIN`, and further reads through both old
handles returned `EAGAIN` without reaching the worker. After `fsync`,
the new handle reached the same worker offset and returned exact bytes.
Read-only import verified a 64 KiB prefix for the truncated file and
the complete unchanged 1 MiB file.

This behavior matches the generic mutable owner guard, which clears the
whole read-view table before applying `SETATTR`. It prevents stale
replies but does not preserve unrelated open descriptors across
mutation. Do not remove that withdrawal without replacing it with a
proven, narrower validity check. The runtime remains experimental.

The same build passed overlap, saturation, worker exit, signal, and
deadline controls, including the second Pool's hosted write during a
held read. Four Rocq lemmas checked withdrawal and identity in an
abstract model. The mounted test does not qualify renewal on an
existing handle, reclaim overlap, or throughput.

| Item | Revision or SHA-256 |
| --- | --- |
| Candidate runtime | `78d32465ec30b04b7b419b0de929e42117e65a86` |
| Fixture and model | `ac6148f666ffe078409f18c76444620d4348c701` |
| Fixture bytes | `8bcfc4403e9aa55d48582437c94d1b03b61dba1acdea3af87f0a4af36b9bf93c` |
| Three truncate trials | `3d895a1762f59918088a860e305c19e38192f82a559b6f02885110ea31d05aa9` |
| Five custody and progress controls | `51871b272b92574c4a5ae5b5a900009072a7fa5d388c065b5a859c10bd7b24d6` |

## Renewing unchanged descriptors after truncate

With renewal enabled, the unchanged file's original handle returned
exact bytes through the host worker before and after the writer's
`fsync`. The truncated file's in-flight reply still returned `EAGAIN`,
and a fresh read on its old handle did not reach the worker. With
renewal disabled on the same binary, the unchanged file's old handle
still returned `EAGAIN`. All six disposable Pools reopened byte-exact.

The first candidate renewed descriptors after the shrink only. Mounted
`SETATTR` also applies the effective attributes in a second engine call
at the new size. The second call withdrew the renewed descriptors.
The tested candidate renews after each successful size-bearing pass
that does not grow the file. It keeps both broad withdrawals.

The live owner captures only the bounded published descriptors for
other inodes. After each mutation pass, it compares the exact clean
inode record, validates the live handle and generation, and captures
an eligible raw read source on the same mount. It renews descriptors,
not the old request registrations or their replies. Two additional
Rocq lemmas checked these distinctions in the abstract model.

The mounted trial isolated the truncate from scheduled reclaim. It did
not measure the cost of checking descriptors under the owner or
qualify other mutation classes and failure paths. The runtime remains
experimental.

| Item | Revision or SHA-256 |
| --- | --- |
| Candidate runtime | `58a5ba8eddc07fedee3ffebcb4a66b0fcc646531` |
| Fixture and model | `86f806dad415d43a8d65e5e12c958375ef105e09` |
| Diagnostic CLI | `cebbca83a8696deca68d9b6c4c26c1beb402ae89a7379a97cf56b0735e11605f` |
| First candidate failure | `3eac579f64329656862ebc7897dd8de132a23aaed501776a63b3fac6952217d6` |
| Three paired runs | `48c88753b11568e193ce4c51124699a2dc71fe7cbd934fe798077541b70ebb52` |

## Two published reads during protected reclaim

Two original hosted requests returned exact bytes after the scheduled
protected-file reclaim turn settled. Both worker results were verified
and parked while reclaim was held. A third read returned `EAGAIN` and
did not reach a worker. Three disposable Linux trials reproduced the
same order.

Each trial put two first-unit reads at distinct worker frames before
starting reclaim. The turn joined both active registrations and both
published descriptors. It drained four reclaim entries and wrote zero
checkpoint bytes. The original request IDs received their replies only
after the turn settled. Both original handles then issued another
hosted read of the same frames, and both files reopened byte-exact.

The runtime did not change. The trial covers the successful
protected-file turn; it does not qualify reclaim failure, checkpoint
or volume-release turns, or matched performance. The existing Rocq
models for reclaim join, slot custody, and descriptor withdrawal
compiled. They do not model the mounted transport.

| Item | Revision or SHA-256 |
| --- | --- |
| Candidate runtime | `58a5ba8eddc07fedee3ffebcb4a66b0fcc646531` |
| Fixture revision | `368c6c39721ab7330a6ab5ffed7e513793c7969a` |
| Diagnostic CLI | `d1150df3334d34d8ec68627625895e8917185636775f3f8ddf301e80aa1a286d` |
| Read worker hold probe | `2d29baa99c512c24385c3e334918ae555b55b3ec063750a7245780c15f73e05d` |
| Three mounted trials | `fa69888f18350875bdb268e647e8d6595d7b199adbe77a2c12e5a0156b868934` |

## Matched performance with published descriptors

The published descriptors fixed worker coverage for held-open files.
They did not close the throughput gap to OpenZFS. With two clients,
the prototype reached 61% of OpenZFS in the open/read/close test
and 69% with all files held open. The ordinary two-client result
remained close to the old hosted admission path.

Each batch read the first aligned 128 KiB from each of sixteen distinct
1 MiB files, without cache eviction. Six rounds rotated the test order
on the same guest and backing storage. The held-open bracket started
with all sixteen descriptors open and stopped before the clients
closed them. Timing used release binaries without diagnostic markers,
tracing, or artificial holds. Each batch returned sixteen exact reads
without `EAGAIN` and verified all 16 MiB after read-only reopen.
OpenZFS counted sixteen direct reads totaling 2 MiB per batch.

Median batch throughput in MiB/s:

| Admission path | 1 client, open/read/close | 2 clients, open/read/close | 1 client, held open | 2 clients, held open |
| --- | ---: | ---: | ---: | ---: |
| TideFS native | 115.20 | 111.81 | 165.24 | 202.23 |
| TideFS old hosted path | 126.33 | 204.49 | 37.67 | 40.14 |
| TideFS published descriptors | 133.27 | 197.59 | 188.33 | 285.55 |
| OpenZFS | 212.40 | 325.16 | 242.71 | 414.08 |

Separate trace runs observed sixteen sealed worker replies in each of
twelve published batches. The old hosted path gave sixteen in each
open/read/close control but only two in each held-open control. The
old held-open timings therefore mix hosted and native reads. In the
clean held-open test with two clients, the median batch mean `pread`
was 768 µs for the published prototype and 494 µs for OpenZFS.
The gap remains without handle setup and teardown; this test does not
attribute it to any one dispatch or worker stage.

| Item | Revision or SHA-256 |
| --- | --- |
| Candidate runtime | `58a5ba8eddc07fedee3ffebcb4a66b0fcc646531` |
| Benchmark fixture | `bf2f6c529f5f79a2991f9b9d25ba39161a7bff22` |
| Clean TideFS CLI | `2d661f8a3900fdfeb7349f411ab1992c880d4a963b80eb2cc9b33300000e07d3` |
| Clean read worker | `f7ab59a2b81fd321b61b5cd43f5865a1e32e62d0b52978818d856630297c3345` |
| 96 timing batches | `49ec128d2c5f2a4fe5edb0f5437e1f5039cf935cc59834e9c7573890b3349467` |
| 16 separate routing batches | `d21c048fde84ccace8fc366c4cb1e65655e2f999d0bc26ab4a7abfd1306bc994` |
| Linux / OpenZFS | `7.0.0-44-generic` / `2.2.2-0ubuntu9.5` tools, `2.4.1-1ubuntu5.1` module |

## Dispatcher and completion spans

For two clients with held-open files, the dispatcher spent about 34 µs
per read on manifest and receipt preparation. Submission took 59 µs,
and completion collection and verification took 151 µs. Moving only
the manifest and receipt work has limited room to recover the gap in
the clean bracket. Test transport setup and completion copies before
changing metadata ownership.

The published view pins a raw generation before lookup. The dispatcher
selects the manifest by its strict receipt, reads and verifies the
manifest bytes, decodes the first-unit witness, and selects the data
chunk by a second receipt. It submits the exact receipt and unit ranges
to the shared read worker. On completion, the dispatcher reads the
sealed output and verifies the receipt and unit before applying the
existing reply-authority check. The worker transfers the bytes; its
reply does not grant visibility.

Each cell is the median of 96 diagnostic read spans, in µs. The posted
to poll column includes worker progress and time waiting for the
dispatcher to run its successful poll. It is not a worker service time.
Prequeue total is the per-read sum of the first four measured spans,
excluding ingress and pin acquisition. Do not add independent medians
or subtract these diagnostic spans from clean benchmark timings.

| Clients | Handles | Read manifest and verify | Decode manifest and witness | Select chunk receipt | Submit | Prequeue total | Posted to successful poll | Collect and verify |
| ---: | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | Open/read/close | 21.8 | 3.6 | 10.7 | 57.1 | 95.7 | 184.0 | 147.5 |
| 1 | Held open | 21.0 | 3.4 | 10.5 | 63.4 | 98.4 | 178.8 | 143.8 |
| 2 | Open/read/close | 21.9 | 3.5 | 10.6 | 61.3 | 98.7 | 268.1 | 142.2 |
| 2 | Held open | 20.0 | 3.3 | 10.4 | 58.6 | 94.3 | 262.0 | 151.1 |

All 24 mounted batches returned sixteen exact hosted replies, with a
separate worker seal for every request. All files passed exact read-only
reopen. The instrumentation did not change placement, scheduling, or
reply semantics. It supplies no clean throughput result.

| Item | Revision or SHA-256 |
| --- | --- |
| Candidate runtime | `58a5ba8eddc07fedee3ffebcb4a66b0fcc646531` |
| Diagnostic instrumentation | `d8cfc51bec253d8ed9621d34130bf23dfff6aee8` |
| Diagnostic CLI | `1cd50c7ec97f9d67ec2c73b73b2b8eac9336d893b61168d12cbc3c7647d5c0d4` |
| Diagnostic read worker | `3c2c08e628f488ce1515bd01ba345242ed1a9c6e7f13f9583c4496b913ddce0a` |
| Batch results | `64634f9ae23372daa6cd61cb568478149ec18ae0c6025548e50bc38778ec2fc6` |
| Batch and span checksum manifest | `a21612f250aefc7f71291f8d7336e18b10726eb5d5daa389b63ca1fddfa1b221` |

## Checked first-unit reply window

The candidate avoids moving the first-unit bytes twice before the FUSE
reply. It keeps the original read buffer and passes a checked slice
past the record and content prefixes. Collection still reads the
exact-sized sealed output into memory. The Pool still verifies the
raw frames, receipt, and unit digest; the filesystem checks the content
prefix and the adapter checks reply authority. Reclaim can park the
same buffer without changing slot or generation custody.

With two clients and held-open files, median throughput rose from
249 to 276 MiB/s, and the candidate won four of six pairs. The ordinary
open/read/close path did not show a consistent gain. This trial compared
TideFS against the previous TideFS build, not a simultaneous OpenZFS
arm. Keep the candidate on the experimental branch.

| Clients | Handles | Baseline median MiB/s | Candidate median MiB/s | Median paired change | Candidate wins |
| ---: | --- | ---: | ---: | ---: | ---: |
| 1 | Open/read/close | 131.55 | 120.61 | −7.0% | 2/5 |
| 1 | Held open | 177.47 | 183.95 | +0.4% | 3/6 |
| 2 | Open/read/close | 185.06 | 203.85 | +0.8% | 3/6 |
| 2 | Held open | 249.26 | 276.15 | +16.0% | 4/6 |

The baseline returned one `EAGAIN` in the one-client open/read/close
bracket. Its incomplete batch has no rate; the paired change and win
count exclude that pair. The candidate completed all timed batches.
Each of the ten separate routing runs confirmed 16 worker replies,
including the strict whole-record control for each build. Every batch
passed exact read-only reopen.

Seven mounted lifetime cases passed on the candidate: overlap,
saturation, dual worker loss, interrupt, deadline with a second Pool's
append `fsync`, stale reply withdrawal on truncate, and protected-file
reclaim with two parked reads. These trials did not inject corruption
into the candidate's output buffer.

| Item | Revision or SHA-256 |
| --- | --- |
| Candidate runtime | `62315118038107e809f8ffc504c062f3e470cf51` |
| Lifetime instrumentation | `f5464cbc783292ad71e1775ab5162fab81cb3f7c` |
| Benchmark runner | `bf2f6c529f5f79a2991f9b9d25ba39161a7bff22` |
| Clean candidate CLI | `770ac1dce49aa37ee31a13416b0b429a02bd6ad7a9cfcae785dba5d78d4174e7` |
| Diagnostic candidate CLI | `9ca3cac5f79b374a03748c295738af87d41f80e5c36962b216125f845aa74c4f` |
| Timing and routing batch results | `a793e23c2fe287ea43f1ae30a34c7410a02f04cc971fe559088ed4286d138cc1` |
| Mounted lifetime log | `2aa1aed17ff2d9dcc041b7b4778945e51ddf4d61b5a878521fe00f27cb3f6d9c` |

## Mapping sealed first-unit output

With two clients in the open/read/close test, the mapped variant won
five of six pairs. The median paired gain was 9.6%. With two clients
and held-open files, it won two of six pairs. This bracket used a copied
TideFS control, not a simultaneous OpenZFS arm.

The Linux file-descriptor wrapper checks permanent write, grow, and
shrink seals and exact file size before creating a private read-only
mapping. The storage crate still forbids unsafe code. It uses the same
receipt, frame, digest, content prefix, and owner reply checks for both
variants. Only the opt-in first-unit path maps the output. The mapping
lives with the existing bounded reply slot, including during reclaim.

| Clients | Handles | Copied median MiB/s | Mapped median MiB/s | Median paired change | Mapped wins |
| ---: | --- | ---: | ---: | ---: | ---: |
| 1 | Open/read/close | 125.77 | 138.78 | +8.8% | 5/6 |
| 1 | Held open | 200.89 | 201.55 | +2.0% | 4/6 |
| 2 | Open/read/close | 199.85 | 216.16 | +9.6% | 5/6 |
| 2 | Held open | 297.99 | 305.42 | −1.2% | 2/6 |

All 48 timed batches returned exact bytes without `EAGAIN` and passed
read-only reopen. Each of the eight separate routing runs confirmed 16
worker replies. On a disposable mount, a test peer returned successful
status with unsealed, short, wrong-digest, and wrong-prefix output. Both
variants rejected all four with `EIO` and returned exact bytes on the
same handle when the peer sent valid output again. All seven mounted
lifetime cases passed with mapping enabled. The Rocq model checks
admission and reply predicates; it does not prove Linux mapping semantics.

| Item | Revision or SHA-256 |
| --- | --- |
| Candidate runtime | `6dba0ffc87950365e20256b3d5888bb59ef5c0b2` |
| Fixtures and abstract model | `2529c4a9f18a3e2c74824102b7b72ce1555a40e1` |
| Clean CLI, both variants | `ed2b8b699f7c8bb8c9278beca6eef474cb41f4c161aa25dfec59062fa8fdb77b` |
| Clean worker, both timing variants | `f7ab59a2b81fd321b61b5cd43f5865a1e32e62d0b52978818d856630297c3345` |
| Timing and routing batch results | `5ba16e1f49a5020a6f33a44f0ecb8cf1721b33d4cdc7fb7c5c1e42062852b81c` |
| Invalid worker output log | `0a16a76403a604bbd3587f259fa91084408a557aa73fa16fbccdbb8272bc9c75` |
| Mounted lifetime log | `b8ae01db97ffd7e10a4f65c31af07641719fcd5e19f561d7ec617aa353ea384b` |

## Socket handoff and worker transfer

With two clients and held-open files, socket creation, connect, and
peer authentication took 25.7 µs together. The whole dispatcher
handoff took 48.3 µs. The worker's frame transfer and output sealing
took 119.6 µs. This does not justify leaving each pooled worker tied
to an idle connection. With the current accept loop, a worker services
one connection and returns to the shared listener. Reusing the socket
inside that worker's loop would let an idle client hold the worker.

Each cell is the median of successful spans, in µs. The send span
includes encoding the request and attaching three file descriptors.
Worker transfer starts after request and descriptor checks. It includes
pipe creation, frame splicing, and sealing; it excludes queue wait and
status delivery. These diagnostics are not clean throughput measurements.

| Clients | Handles | Reads | Socket | Connect | Peer check | Output `memfd` | Encode and send | Whole handoff | Worker transfer and seal |
| ---: | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | Open/read/close | 96 | 7.8 | 17.1 | 2.5 | 12.3 | 9.4 | 51.2 | 117.4 |
| 1 | Held open | 80 | 6.9 | 16.9 | 2.4 | 12.5 | 9.9 | 50.7 | 115.8 |
| 2 | Open/read/close | 96 | 7.7 | 17.3 | 2.6 | 13.7 | 10.0 | 55.1 | 119.1 |
| 2 | Held open | 96 | 6.8 | 16.4 | 2.4 | 11.5 | 9.1 | 48.3 | 119.6 |

In 23 of 24 mounted batches, all sixteen reads returned exact bytes.
The analyzer matched each submission to the worker seal at the same
frame offset. In one single-client held-open batch, all sixteen reads
returned `EAGAIN` before any preparation or handoff marker. The trace
cannot distinguish a missing descriptor from a failed pin or another
early refusal. This batch contributes no timing sample. All 24 Pools
passed exact read-only reopen. No runtime source changed.

| Item | Revision or SHA-256 |
| --- | --- |
| Candidate runtime | `6dba0ffc87950365e20256b3d5888bb59ef5c0b2` |
| Diagnostic instrumentation | `d2657999781d3b1d0a855c41c4c606e34bd1850a` |
| Diagnostic CLI | `006c32cfebcba3d5d2c542fe974fc7ac8b1de759f80dc1036469dd13bfb69591` |
| Diagnostic worker | `dc876892f95d7f3c3ef0ff457e718729b9607c5f1a97fc9a0488e1717fa59825` |
| Batch results | `4bb79d3eb79078dc8eb5e1d8190d91c16e030db8a9863a82d1754ca273bdb15e` |
| Batch and span checksum manifest | `0a661ea49325acd84f9acfd9e356b08950bf8eb100a24bb9de71e49be3fd49e8` |

## Held-open admission follow-up

The all-read refusal did not recur. Across 32 disposable Linux imports,
a single client held sixteen files open and issued the same first-unit
reads with maintenance enabled. The owner published all 512 descriptors,
and all 512 requests returned exact bytes through the worker. Five
protected-file maintenance turns reached broad withdrawal with no
published descriptors present. All 32 Pools reopened byte-for-byte.

The truncate control checked that the new markers distinguish a
withdrawn in-flight reply from a later request missing its binding.
With renewal off, both old bindings stayed refused after truncating
one file. With renewal on, only the changed file's old binding stayed
refused. Both controls passed exact reopen. Neither control attributes
the earlier spontaneous batch failure to truncate or maintenance.

The diagnostics mark publication, broad withdrawal, failed pinning,
and a parked or missing binding. No runtime source changed. If the
failure recurs, capture those markers before changing the renewal rules.

| Item | Revision or SHA-256 |
| --- | --- |
| Candidate runtime | `6dba0ffc87950365e20256b3d5888bb59ef5c0b2` |
| Diagnostic instrumentation and control | `c5e2d53c0b6f906405e9ac44a098aebea252b679` |
| Diagnostic CLI | `d8e66ec095b8c03ffc5591d57077cbe8582f55c415aaf018ab2764b5f48d7d91` |
| Diagnostic worker | `6ae1693e66cd65adb3e59e38d73bb28b447e65183543791edff62050d3c14cca` |
| Batch results | `58435a8ce59fd3c04fd57b5e44416a1d69d9313bb2a6043713aebd2e1bcef7cc` |
| Batch and marker checksum manifest | `4f91c264390aa023d93976e493bf5799de8faa9ddb76c592845d7ead4461a02e` |
| Mounted truncate controls | `0edf87bf9a259d6a7bbb6afd4856f2f05ffa26b1fcdcbb02dac30673bee898ea` |

## Worker capacity across Pool processes

Two independently mounted Pools used the same host read service.
With two workers held on Pool A, Pool B's read posted but did not enter
a worker. When one worker finished its Pool A transfer, the same
thread took Pool B's request. Pool B read exact bytes while Pool A's
other read stayed held. No worker was reserved for either mount.

The fixture traced separate owner process IDs and matched worker
thread IDs against raw member inode and frame offset. It paired each
original FUSE request with its exact reply. Three two-worker trials
reproduced the handoff. In three one-worker controls, Pool B could not
enter the worker until Pool A's transfer finished. All twelve Pools
reopened byte-for-byte on the disposable Linux guest.

This test covers the published, mapped, first-unit read path. It held
transfers after descriptor checks and before copying frames. It does
not establish general queue fairness, larger admission limits, or
throughput. No runtime source changed.

| Item | Revision or SHA-256 |
| --- | --- |
| Candidate runtime | `6dba0ffc87950365e20256b3d5888bb59ef5c0b2` |
| Mounted fixture and instrumentation | `bf0353a76f4bf61d247cc6e9f45d0c8857a98f07` |
| Diagnostic CLI | `296cbf1ba0d21fb7daa7746b03ed7f8dc283642b8a8abeb6e54e654955113d08` |
| Diagnostic worker | `fe1bd70df5d3aede166ffe598bed4d0c37a26f36de2d59087006b783363da8f5` |
| Six mounted trials | `8279c4ec07f0ef974e4923938c357f913f9607f75afc991594a05343df156fcd` |

## Four hosted reads per mount

One mount held four first-unit reads on four distinct host workers.
The mount refused a fifth local read with `EAGAIN` before it reached a
worker. A second Pool posted a read and waited for capacity. The first
worker released from Pool A then served Pool B while the other three
reads stayed held. After draining, Pool A admitted a fresh read of the
same frame it had refused at saturation.

The prototype raises three bounds together: the FUSE completion poll
set, the owner's request registrations, and shared raw-generation
pins. Only the opt-in published first-unit configuration enables four
requests. Legacy shared acquisition keeps its limit of two. The pin
encoding still reserves an exclusive state, and physical reuse still
requires zero pins. The encoding is process-local, not an on-disk
format change.

Three four-worker trials and three two-worker controls paired the
original FUSE requests with exact replies. All twelve disposable Pools
reopened byte-for-byte. The existing two-request lifetime suite also
passed on this build. Four Rocq lemmas checked the abstract pin bound
and exclusion rules; they do not prove the FUSE loop or raw CAS.

These admission runs did not time throughput or verify fairness under
sustained load. See the follow-up trials for timeout, worker loss,
protected reclaim, and matched throughput.

| Item | Revision or SHA-256 |
| --- | --- |
| Candidate runtime | `132901f3e0f574cb76093c9aec542b9b8106d13a` |
| Mounted fixture and abstract pin model | `4b99002a5be62429519931d3985575bc8bd9eea5` |
| Diagnostic CLI | `2ac0326c31ee46d3a81c6310537798423ca2b05b630957a05218824f46a23f9e` |
| Diagnostic worker | `c666759c03bee4d0038a876f1fa36a9401594deaf4bb79ce17b561d0d370e587` |
| Six mounted depth trials | `63b0d40626f742c6e344e0aba554ae76e7360d54e8539366ac0c396c81d67028` |
| Two-request lifetime suite | `71479d93b683cf6563ecc5b99eaf278e552382fdf8170d12d5b5af78c4d91239` |

## Deadline and worker loss at depth four

In three deadline trials, four replies returned `EIO` while their
transfers remained held. A fifth local request returned `EAGAIN` before
worker admission. After one transfer returned terminal status, its
slot admitted a fresh exact read while the other three transfers stayed
held. The fixture then released and observed retirement of all three.

In three worker-loss trials, killing the service with four transfers
held returned `EIO` to all four callers. A replacement service did not
restore capacity to the still-mounted owner: the next read returned
`EAGAIN` without entering a worker. In this case the old connections
closed without terminal status, so the owner conservatively kept the
raw pins charged. The trials verified exact read-only reopen of both
Pools in each case.

The fixture extended the worker hold so it could outlast the unchanged
caller deadline. It also marked terminal retirement so a successful
new reply could be tied to a freed slot. No runtime source changed.
The next trial covered protected reclaim; matched performance remains open.

| Item | Revision or SHA-256 |
| --- | --- |
| Candidate runtime | `132901f3e0f574cb76093c9aec542b9b8106d13a` |
| Mounted failure fixture and instrumentation | `deb063b322d4461ccc473205dbfb1b6fc4ae539c` |
| Diagnostic CLI | `63d6b5678f8b432d8f1ac3df3ca5c3d9d819a19138b947a2e1f777b8fdc41604` |
| Diagnostic worker | `86b91185f7c107f0a3f1dd4a3f32f099ea383d9b6feee699eeeb80bf22bd99e6` |
| Six failure trials | `07db8d3ebdeeedda6495f9c095858b4b3ae5919b2cc1311075950e6b93c474c0` |

## Retire a hosted read after losing its status connection

The optional Linux read endpoint sends a separate pipe writer with each
read offer. The worker holds that writer through the synchronous copy
and releases it after dropping the read member, import fence, and result
file. If the status connection fails first, the owner fails the FUSE
reply and keeps the slot charged. The owner then watches the pipe without
reading or authenticating discarded data. A successful status cannot
release the pin or deliver data before pipe release. This contract assumes
a trusted worker that keeps the writer for the full lifetime of the lent
references. It does not apply to a worker that delegates a reference or
uses asynchronous member I/O without retaining the writer through drain.

Six disposable Linux runs exercised two native Pool owners and four
shared READ workers. In two early-status-loss runs, the first caller
received `EIO` and an additional same-mount read received `EAGAIN` while
all workers were still held. When the held worker dropped custody, that
thread served a different Pool, then an exact retry on the first Pool.
The other three reads on the first Pool stayed held during both replies.
In two worker-kill runs, all four held callers received `EIO`. The new
worker served a fresh exact read without reopening the owner. The
switch-off deadline and worker-kill controls retained the previous
behavior. Both Pools exported and reopened byte-exact in all six runs.

The [Rocq model](../../../proofs/local-root/HostedReadCustodyPipe.v) checks
that early status loss cannot free credit and later collection cannot
send a second reply. It assumes correct release evidence from the
carrier. The mounted fixture gated idle maintenance to isolate the
read lifetime from published view withdrawal. Two focused Linux tests
also exercised early socket close and premature success status.

Keep this opt-in experiment off `master`. It adds a pipe and a descriptor
transfer per posted read. Measure those costs before considering it for
default use. This trial does not qualify broader foreground routing,
restart during an active reclaim, or a write-side use of pipe custody.

| Custody evidence | Revision or SHA-256 |
| --- | --- |
| Experiment and fixtures | `7be71bf69cc6628ae01eec7477e7f6ac2e6ef32e` |
| Six mounted runs | `5d151e4d2ed1d9efacd4e4f0e61843454bf68fc7bb7fbb3740c1df4d5c561f13` |
| Two Linux transport tests | `a5c07453af4be74d87b593f8e146aaadaaff85580079f60bc7646581b9fc561c` |
| Rocq compile and kernel check | `d7e8966dee3e783b9f7af07b8d45afc614b38ea32059cf1accf4698df0d62035` |


### Measure clean reads with and without the custody pipe

The cost comparison used one uninstrumented binary, with the pipe on or
off, and an OpenZFS file-vdev reference on the same disposable ext4
backing. On each mount, one or four clients read sixteen preopened
128 KiB ranges with `O_DIRECT`. The two TideFS arms used the same
published views, sealed output mapping, four host workers, and four
owner slots. The OpenZFS reference used `sync=standard` and `blake3`;
this matches member length and the application workload, not usable
capacity, layout, or the TideFS authentication contract.

All 36 timed arms returned all sixteen exact reads without `EAGAIN`.
Every arm exported and verified all 16 MiB on read-only reopen. Four
separate traced controls counted sixteen worker requests and sixteen
sealed results each, without a strict or manifest request. The OpenZFS
counters recorded sixteen direct reads per arm.

| Clients | Arm | Median MiB/s | Median run p95 `pread` (ms) | Median export (ms) |
| ---: | --- | ---: | ---: | ---: |
| 1 | No pipe | 28.0 | 15.86 | 826 |
| 1 | Pipe | 87.5 | 2.62 | 732 |
| 1 | OpenZFS | 69.5 | 5.35 | 253 |
| 4 | No pipe | 195.8 | 3.27 | 761 |
| 4 | Pipe | 206.2 | 2.80 | 809 |
| 4 | OpenZFS | 222.8 | 3.66 | 158 |

Each cell contains six rotated runs. Guest CPU steal ranged from 25%
to 50% in the short timing windows. The paired throughput differences
changed sign at both client counts. At four clients they ranged from
−41% to +208%. The apparent gain in the medians does not establish a
speedup or bound the cost of the extra descriptors. Export is a separate
end-to-end measure and includes daemon shutdown. Keep the pipe opt-in
and require a quieter paired bracket before promotion.

| Timing evidence | Revision or SHA-256 |
| --- | --- |
| Comparison runner | `21e93dac4fa36c54e4b7a5472c6e8d65f4c22998` |
| Complete timed arms | `14473ca5fddab834ed4ea5d4a18765a1dba4338d86dbeea4999106126ddbcd2d` |
| Separate route traces | `e41b0bff1d345cfbf5b27d8367a63a876e696a11434b75cccabb7358922c15f3` |
| Uninstrumented CLI | `cca70e9f57dd36ade8d7f5d60490596bb7af0f6a8c89a1ca732a585bd6814675` |
| Uninstrumented worker | `47d78b33f6c76e004a155c51a6723d023aacf7f9000810fa995937fd50211d50` |


### Reuse the worker's empty copy pipe

The worker can retain one scratch pipe after a complete copy. It takes
both ends out of the idle slot before copying and returns them only after
all queued bytes have moved to the output and the output is sealed.
Any copy error closes both ends. The scratch pipe never leaves the
worker. Each read still has its own output file and custody pipe; the
owner can retire one read without waiting for any other request.

Separate Linux traces counted **4 instead of 16 copy-pipe allocations**
for sixteen exact mounted reads at both one and four clients, with four
shared workers. Two mounted fault runs sealed a result before the output
splice, forcing the worker to discard its scratch pipe. The caller got
`EIO`. The same worker then returned exact bytes for a different Pool
and for a retry on the original Pool while three peers remained held.
Two switch-off custody controls covered early status loss and worker exit.
All eight traced or fault arms reopened byte-exact. Four focused Linux
tests checked copy reuse, stale-byte isolation after a failed output,
and the independent custody boundary. The [Rocq model](../../../proofs/local-root/HostedReadCopyPipe.v)
checks the scratch state transition assuming a successful splice loop
has drained the bytes it queued. It does not model Linux syscalls.

The 36 uninstrumented arms used one binary, with identical per-request
custody in both TideFS configurations. All completed sixteen exact,
preopened 128 KiB direct reads with no refusals, exported, and checked
16 MiB on read-only reopen. The OpenZFS reference matched backing,
member size, and application access, not usable occupancy or the
TideFS authentication contract.

| Clients | Arm | Median MiB/s | Median run p95 `pread` (ms) | Median export (ms) |
| ---: | --- | ---: | ---: | ---: |
| 1 | Fresh worker pipe | 81.5 | 2.84 | 768 |
| 1 | Reused worker pipe | 56.6 | 10.07 | 763 |
| 1 | OpenZFS | 39.6 | 11.25 | 323 |
| 4 | Fresh worker pipe | 202.3 | 2.77 | 882 |
| 4 | Reused worker pipe | 205.0 | 2.98 | 797 |
| 4 | OpenZFS | 229.1 | 3.53 | 217 |

Each cell contains six rotated runs. Guest CPU steal ranged from 19%
to 44%, and paired throughput differences changed sign at both client
counts. The traces establish the allocation saving, not a latency or
throughput gain. Keep the runtime experimental rather than adding
persistent descriptors to the default worker for an unproven benefit.

| Copy pipe evidence | Revision or SHA-256 |
| --- | --- |
| Experiment and fixtures | `4c49c426f599511bf50d4966fcf78d243715d564` |
| Traced worker allocations | `788fbfeaa6d91b99df6d565f7476d956c6802bde1e96ad3e81d0720d999c7603` |
| Mounted failed outputs and custody controls | `a26bb7ceb3b822cc0d4d7861d414c7005d301592aad11fe15c01b3c5ea1c31a9` |
| Complete timed arms | `93a6e7fc9010212fa9ad23677873b64ffd4cb572961a30a44b035f13837930dd` |
| Focused Linux tests | `fbce0a29fcd11210cfccedc6d413eadabc728ce0962587110df0f47b264654d0` |
| Rocq compile and kernel check | `c1f163b89789820ecaf0836f173d14928e87216e6f71480f3555fcdd94e03be3` |


## Protected reclaim at depth four

In six disposable Linux trials, the Pool owner joined four hosted reads
to scheduled protected-file reclaim. The workers sealed all four transfers.
The owner parked the verified bytes and refused a fifth read with `EAGAIN`
before worker admission. That fifth caller kept its file descriptor open
until the fixture released reclaim, so closing the file could not affect
the test of read admission.

Each trial drained four reclaim entries and wrote zero checkpoint bytes.
The fixture matched each original FUSE request ID to a parked transfer
before settlement and one exact reply afterward. All four original
handles then read the same physical frames again. Both Pools in each
trial reopened and the fixture verified the retained files byte-for-byte.

The fixture exercised scheduled reclaim without a whole checkpoint. It
used diagnostic gates to order the events, not to measure throughput.
Runtime source did not change.

| Item | Revision or SHA-256 |
| --- | --- |
| Candidate runtime | `132901f3e0f574cb76093c9aec542b9b8106d13a` |
| Mounted reclaim fixture | `a0058168342505749ff9f67f7c0f8a9ad3a499ec` |
| Diagnostic CLI | `63d6b5678f8b432d8f1ac3df3ca5c3d9d819a19138b947a2e1f777b8fdc41604` |
| Diagnostic worker | `86b91185f7c107f0a3f1dd4a3f32f099ea383d9b6feee699eeeb80bf22bd99e6` |
| Six protected-reclaim trials | `1cbefa333c92d49439d13bdd5ad45ff91b02bb2c3ebcf9918d65c24963acd7ba` |

## Matched read scaling at four workers

Four clients increased TideFS throughput, but OpenZFS scaled faster.
At four clients, TideFS lost all six paired rounds to OpenZFS in both
open/close and preopened runs. The median paired gaps were 40.7% and
40.4%. Median p95 file latency was also higher: 2.720 vs. 2.200 ms
with open/close, and 2.085 vs. 1.704 ms with preopened handles.
The prototype does not meet the repository's performance target.

| Client count | Read slots and workers | Open/close MiB/s | Preopened MiB/s |
| ---: | --- | ---: | ---: |
| 1 | TideFS 2 | 129.1 | 201.1 |
| 1 | TideFS 4 | 135.5 | 197.9 |
| 1 | OpenZFS | 211.8 | 245.6 |
| 2 | TideFS 2 | 183.4 | 293.6 |
| 2 | TideFS 4 | 208.2 | 295.8 |
| 2 | OpenZFS | 312.7 | 417.7 |
| 4 | TideFS 4 | 227.6 | 315.3 |
| 4 | OpenZFS | 377.6 | 541.5 |

Each cell is the median of six batches on the same nine-vCPU Linux
guest. The four-worker TideFS configuration gained a median paired
8.1% with open/close and 9.7% with preopened handles from two to four
clients. OpenZFS gained 23.3% and 30.6%. At fixed two-client demand,
increasing the configured TideFS width yielded median paired gains of
0.9% and 1.0%. These small changes do not establish a fixed-load win.
The four-client TideFS ranges were 158.7–260.4 and 287.4–349.7 MiB/s;
OpenZFS ranged from 325.8–440.6 and 523.1–584.4 MiB/s. Coarse guest CPU
steal peaked at 13.3%; no samples were removed for steal.

Each batch reopened a disposable file-backed singleton and read the
first aligned 128 KiB from each of sixteen deterministic 1 MiB files
with `O_DIRECT`. TideFS used published views and mapped sealed worker
output. OpenZFS used 128 KiB records, BLAKE3, and no compression or
deduplication. Its direct-I/O counters matched the requested operations
and bytes. The harness compared every read and verified all files after
read-only reopen. It ran 96 complete timing batches with zero `EAGAIN`.
Ten separate trace batches counted exactly sixteen first-unit worker
requests and sixteen seals each. Those traces did not contribute to
throughput. The workload covers aligned first reads, not buffered
reads, burst fairness across Pools, or a full filesystem benchmark.

Keep the runtime on the experiment branch. Before increasing width
again, isolate dispatch and per-request transfer costs at depth four.
Require any replacement to reduce the paired throughput and p95 gaps
without losing the request-custody, failure, and exact-recovery checks.

| Item | Revision or SHA-256 |
| --- | --- |
| Candidate runtime | `132901f3e0f574cb76093c9aec542b9b8106d13a` |
| Mounted benchmark fixture | `8007acd38c9c6a68f4dea266cdf1926f17a6033f` |
| Clean TideFS CLI | `7b5733b9a0dbbb06f838130559f2b3c71160f8881a9eb3490c021f420a98f5ac` |
| Clean TideFS worker | `929eef9e61272b4b601b4d9ec2a1e28cfb3fc4b7705801ea8095dec33d256109` |
| Timing and routing rows | `ddceadc2fc5893f5bfd74232809361c8a292fe1d8bd22073ee3dac57b0311e24` |
| Validated summary | `497ec24a04eabbab519513d728e749af6b54216d8d4324e0c02f39ac02125b93` |

## Where completion wait grew

With preopened handles, the median wait from the start of the worker's
terminal status send to owner collection rose from 112 µs at two
clients to 244 µs at four. The open/close median did not grow, but its
p95 rose from 266 to 445 µs. Worker handoff, collection and verification,
and the FUSE reply call did not show a corresponding median increase.

| Diagnostic span, median / p95 (µs) | Open/close, 2 | Open/close, 4 | Preopened, 2 | Preopened, 4 |
| --- | ---: | ---: | ---: | ---: |
| Begin send to worker receipt | 23 / 53 | 26 / 50 | 27 / 59 | 25 / 50 |
| Worker splice and seal | 125 / 159 | 142 / 199 | 139 / 208 | 128 / 188 |
| Begin status send to collection | 131 / 266 | 120 / 445 | 112 / 330 | 244 / 496 |
| Collect and verify | 133 / 181 | 135 / 166 | 144 / 186 | 131 / 179 |
| FUSE reply call | 34 / 51 | 34 / 53 | 34 / 51 | 34 / 50 |
| Owner dispatch to end of reply | 594 / 754 | 583 / 909 | 619 / 833 | 698 / 936 |

The fixture joined 384 successful requests in 24 batches by output
memfd inode and checked unique FUSE IDs within each mount. It used the
same aligned direct-read workload as the clean timing trials. These
spans exclude client-side time before owner dispatch and after the
reply call. The status span includes the send and can also include
owner scheduling delay or time the owner spent dispatching another
request. The diagnostic logs can perturb that interval. None of these
samples contributes to the matched throughput result.

Next, account for the owner's time between worker status and collection:
separate waiting, kernel request dispatch, and earlier read completions.
If work ahead of a ready reply explains the growth, test a bounded
change to completion scheduling against both the clean two- and
four-client baseline and the cross-Pool lifetime cases. Do not change
the transport on these observations alone.

| Item | Revision or SHA-256 |
| --- | --- |
| Diagnostic fixture and analyzer | `db22bb91dfd0603dcd8fd487dcad6bb8373473ac` |
| Diagnostic CLI | `95ea36dc69be53b61a5cbfd302b1865f35fc4c4e7c48d38e5a38bd8ff9d68b1b` |
| Diagnostic worker | `a9e83a37917acc1dfe4d736e6b2404d5fe851ec168878d81ebfba9645b6d5c01` |
| Joined trace archive | `1ba0bc885e8a26bffd0afff18ad603e76ee17d5211a862ce96faac5a9107a1cf` |
| Validated summary | `7c5c514e46b7d3359605161316a08651b2f9c4622ae52355bd3eb03ad405647e` |

## What the owner does before collection

With preopened handles, the mean delay from the worker returning from
its status send to the owner starting collection rose from 107 to 208
µs at four clients. The owner spent 59 µs more finishing earlier
successful reads, 26 µs more visiting other read slots, and 22 µs
more dispatching kernel requests. Time inside `poll` fell by 8 µs.
These disjoint wall-clock spans describe what the owner was doing, not
how much CPU time it used. Scheduler delay within a span is possible.

| Mean µs after status send | Open/close, 2 | Open/close, 4 | Preopened, 2 | Preopened, 4 |
| --- | ---: | ---: | ---: | ---: |
| Earlier successful reads, collection through reply | 54.3 | 39.1 | 49.1 | 108.0 |
| Other time visiting read slots | 36.0 | 38.8 | 37.2 | 63.0 |
| Kernel request dispatch | 2.0 | 13.1 | 6.1 | 28.5 |
| Poll | 13.7 | 4.1 | 12.3 | 4.1 |
| All other owner time | 1.7 | 4.0 | 2.3 | 3.9 |
| **Total after status send** | **107.6** | **99.0** | **107.0** | **207.5** |

With open and close included, the mean delay did not grow, but p95
rose from 240 to 319 µs. With preopened handles, p95 rose from 297
to 397 µs. The next comparison needs both workloads.

The fixture joined 384 exact reads in 24 disposable Linux batches.
The owner recorded timestamps in a bounded thread-local buffer and
printed them only as the FUSE session exited. The analyzer intersected
the owner's activity with each request's wait after the worker's
status send returned. It matched the FUSE IDs to sealed transfers. The mounted fixture
also checked every returned read and the files after read-only reopen. No throughput sample used this
instrumentation.

Start by separating the work inside an earlier successful completion.
The previous trace places more time in collecting and verifying the
sealed unit than in rechecking the handle or replying to FUSE. A
scheduling-only change may redistribute waiting without removing that
work. Test reductions on the existing shared worker boundary; do not
trust an unverified worker result or move final publication authority
out of the Pool owner. Keep timeout, worker-loss, reclaim, cross-Pool
capacity, and clean OpenZFS comparisons as gates.

| Item | Revision or SHA-256 |
| --- | --- |
| Diagnostic fixture and analyzer | `9c986fece806decf3314beee89d2c0054728bf18` |
| Diagnostic CLI | `2c0cc972002dfb6c3ceb18f406b88ac884c118feeb95a5b96f7de4532bc8636f` |
| Diagnostic worker | `856fc87f7f2aaf0f1243cc409e1fdd1bebf3b570e8f3b175f8114d93d662ac4f` |
| Joined owner-loop archive | `1f41b4273888c9a961c8ceece977461eec3159c47111ac75d26e93e7a8b282b9` |
| Validated summary | `0783b6c87524df49b8ee3969fb243fb3c146240d10ef1679a2f863b6dfa9c892` |

## Cost of verifying the sealed unit

The median time to hash the 128 KiB unit was about 95 µs across
the four test groups. That was about two thirds of the median time from starting
collection to verifying the result. The audit found one payload hash,
not two. The mapped path already avoids copying the payload into a
separate buffer for verification.

| Median µs | Open/close, 2 | Open/close, 4 | Preopened, 2 | Preopened, 4 |
| --- | ---: | ---: | ---: | ---: |
| Collect and verify, total | 138.2 | 143.9 | 139.1 | 138.5 |
| Hash the selected unit | 94.6 | 94.7 | 94.9 | 95.0 |
| Check the receipt | 15.1 | 15.1 | 15.5 | 14.8 |
| Check seals and length, then map | 13.3 | 13.3 | 13.5 | 12.5 |
| Check unit framing | 4.8 | 4.9 | 5.7 | 4.8 |

The fixture used the same disposable Linux workload and deferred owner
logging to session exit. It used 368 joined reads from 23 complete
batches for those medians. One two-client preopened batch returned nine
exact reads and seven `EAGAIN` refusals. The nine exact replies matched
nine worker completions, but one did not have an ordered set of
verification timestamps. The table excludes that entire batch. The
cause of the refusals is unknown. Every batch passed read-only reopen
verification. These are diagnostic wall spans, not throughput or a new
matched OpenZFS result.

The owner binds the placement receipt to the selected record, checks the
frame and logical prefix, and compares the hash of the actual bytes with
the selected unit digest. The status and seals say that the transfer
retired and that its bytes cannot change; neither identifies the bytes.
Using only a digest reported by the transfer worker would remove that
independent check. Keep those guarantees and measure an equivalent hash
implementation first. Leave the runtime unchanged until an exact
candidate passes the clean paired benchmark and failure checks.

| Item | Revision or SHA-256 |
| --- | --- |
| Diagnostic fixture and analyzer | `b7011464cd015b794c9fbf985635479fec365f2c` |
| Diagnostic CLI | `b9507688e73c97bea5ae91d3b58064060836e7029b48309e294e18d148649c65` |
| Diagnostic worker | `9fa51c883dbee1d8ffd474c989ccd819d1fbad0dde1d24fbf5d0f9450d8ec328` |
| Verification trace archive | `a4ea76c9ebcacb7c05e5e99f828430c5277896bbab6b4792c99405f474cd77a3` |
| Validated summary | `448ca78b3eb27b2caea095316540e44ec4c847a6d2f7cf3b37d6d601738e0f0a` |

## First touch does not explain the hash cost

Touching every mapped unit page before hashing shifted about 5 µs out
of the measured hash span. The touch itself cost about 5 µs. At four
clients it did not shorten total collection and verification in either
workload. The remaining hash span was about 89.5 µs across the measured
groups. It still includes the cost of reading the resident bytes.

| Workload | Median paired change in hash span (µs) | Median paired change in total verification (µs) |
| --- | ---: | ---: |
| Open/close, 2 clients | -5.0 | -1.8 |
| Open/close, 4 clients | -4.7 | +0.9 |
| Preopened, 2 clients | -5.0 | -7.2 |
| Preopened, 4 clients | -4.7 | +5.7 |

Each comparison used six paired rounds and alternated arm order. Both
arms used the same diagnostic binary, immutable output, and exact
expected digest. The touch arm read one byte from every 4 KiB page
covered by the unit, including a partial final page if present. All 768
reads in 48 batches returned exact bytes, with no `EAGAIN` in this run.
Each batch also passed read-only reopen. No throughput sample used the
instrumentation. The result does not explain the earlier refusals.

The pinned BLAKE3 1.5.5 build contains the x86 SIMD implementations.
Its dispatch order and the QA guest flags select SSE4.1 on that guest;
the guest does not expose AVX2 or AVX-512. This does not compare the
cost on other processors or test a different hash implementation.
Keep lazy mapping and the owner digest check. To move that computation
out of serial completion, first define what a verifier can attest about
the exact sealed bytes and how the owner rejects missing or mismatched
results. Retain the mounted failure and paired OpenZFS checks.

| Item | Revision or SHA-256 |
| --- | --- |
| Diagnostic fixture and analyzer | `23248d2461ac99e3edd00ec54cb5e679a7e42d35` |
| Diagnostic CLI | `478d559aef3f3bb3265b75f687a5633f792b69f08fc5e3ad55ce6589f897f7e3` |
| Diagnostic worker | `c0347a8680eb3148adc3c2aea9b911ae841dff169179e20cd38fa1f088aa5e2c` |
| Paired trace archive | `e06704b579350b31baeba3f4b0af3efb04b68c03daa531a4bcad16cdb1a5784c` |
| Validated summary | `c6a4267b23b226b0d19432607f82ee5dc1437d5e3c78b4d7c51b313c040af6ba` |

## Verifier binding and handoff

A separate verifier added 92.5 µs median round-trip time in a
one-job-at-a-time Linux probe. The owner spent 13.0 µs submitting the
descriptor. The extra hop does not justify a synchronous change. An
asynchronous candidate would have to recover that cost through overlap.

| Span | Median (µs) | p95 (µs) |
| --- | ---: | ---: |
| Map and hash in the owner | 142.9 | 172.0 |
| Submit descriptor on a connected socket | 13.0 | 25.4 |
| Submit and collect the verifier result | 236.3 | 295.1 |
| Paired difference, verifier minus owner | 92.5 | 155.0 |

Both arms used fresh sealed anonymous files, the same 128 KiB byte
range, and the same pinned BLAKE3 implementation. The verifier arm
reused a connected Unix socket and passed only the anonymous file.
Six runs each returned 512 exact digests. The probe refused an
unsealed file, wrong range, substituted file, stale request ID, and
wrong digest. It does not exercise Pool admission, FUSE, worker loss,
production isolation, or multiple outstanding jobs. The numbers are
not mounted throughput or an OpenZFS comparison.

### Mounted experiment boundary

The existing read worker can transfer bytes but cannot attest to their
identity. The owner may delegate hashing only to a verifier whose
identity it established independently of the transfer service. Pin the
verifier to a supervised service instance and restrict its access to
sealed anonymous files. The probe checks the identity of its own child;
it does not establish that production isolation. Another root-owned
socket alone does not provide it. A claimed digest, even one accompanied
by matching metadata, is not evidence that an untrusted peer hashed
the bytes.

Keep the original output descriptor live in the owner and pass the
verifier that descriptor, not a path or a peer-supplied replacement.
Match verifier identity, live request, object, sealed size, and exact
byte range before comparing the digest with the owner's selected unit.
The verifier receives no raw member or import fence. The owner retains
the selected receipt, framing and prefix checks, current generation,
handle recheck, and final reply. A matching digest does not authorize
publication or physical reuse.

Use a bounded nonblocking attempt after transfer retirement. Check
that another Pool makes progress while a verifier job is held and that
a verifier does not occupy a read worker while waiting. A timed-out
caller cannot reclaim a verifier credit while the job remains outstanding.
Worker and verifier retirement are separate. Do not substitute inline
verification after an accepted job loses its result. Refuse missing,
late, or mismatched results. Preserve the existing rules for raw pins,
protected reclaim, export, and reopen.

The Rocq model checks exact result binding and separates transfer
retirement from verifier-credit release. It assumes correct kernel and
verifier behavior. Before any runtime promotion, exercise swapped and
corrupt output, verifier loss, saturation, deadline, reclaim and exact
reopen on real mounts. Compare one, two, and four clients with the
unchanged inline baseline and OpenZFS. If asynchronous overlap does not
pay for the extra hop, retain inline verification or test an equivalent
hash implementation instead.

| Item | Revision or SHA-256 |
| --- | --- |
| Probe and Rocq model | `253fdd4d4f9772569f29fc2b2aeee88ad9a0cd73` |
| Linux probe binary | `c26a3ba09c336d502e95c19bc6a29113baf5f3e9d3ae8390ffd4408e085585dd` |
| Six paired-run archive | `a5d5dc13b014d78f40b7b3c813bd2020a8c89eee5e4a1304f55bf71f423becbc` |
| Validated summary | `5bc63dc7a15d3f0bf3c27ddab234b05812b2f97ce99cc333312f4ca8218dfca7` |

## First mounted asynchronous verifier trial

In three disposable Linux trials, two mounted Pools shared four read
workers while a separate verifier process was stopped. One read worker
finished a transfer for the first Pool and took the second Pool's
request. All five transfers sealed while both Pools still waited for
verification. The first Pool refused a fifth local read with `EAGAIN`.
Resuming the verifier let the five pending reads return exact bytes.

In three more trials, killing the verifier returned `EIO` to all five
callers. A new read reached a transfer worker but also returned `EIO`;
the owner did not fall back to inline hashing. Both Pools in every trial
reopened and returned exact retained bytes. These runs show transfer
progress, not sustained verifier fairness or a throughput gain.

The opt-in prototype submits only after the read worker reports terminal
status. The verifier receives one sealed file descriptor and fixed byte
range. It never receives a member or import fence. The Pool uses its
original descriptor and still checks the receipt, framing, selected unit
digest, logical prefix, and live handle before replying. The fixture
starts a separate verifier under a dedicated non-root UID with no
effective capabilities. The owner checks both the configured PID and
UID and tracks process lifetime with a pidfd. The fixture supervises
bootstrap; this is not a production service identity or sandbox.

The prototype has a fixed verifier thread count and socket backlog.
The Pool charges the existing read slot while verification is pending.
Wrong service identity, wrong results, and incomplete status still need
mounted coverage. Caller deadline, reclaim, and ownership changes while
the verifier holds a request also remain open. The matched results below
rule out promoting this prototype on performance.

| Item | Revision or SHA-256 |
| --- | --- |
| Experimental runtime | `74f24d0f99a26faa09fdfed1bf2eceb244637e5f` |
| Mounted fixture | `dc7d2e1c9644763077ef4999f321e98c5fc0ad43` |
| Candidate CLI | `5980cd288f7ddf277299593672e67d62ea1df0aa253515dd4f70be65d432da87` |
| Verifier service | `55a07406ebb0c8b5d8daaa445abc73ea05716ccc046ecb39e30de257bee6e3ed` |
| Gated transfer worker | `86b91185f7c107f0a3f1dd4a3f32f099ea383d9b6feee699eeeb80bf22bd99e6` |
| Six mounted trials | `5037fa208e35b0f577ee068ac3ca54f76e9989d96f784091e81b4d8a28134cd4` |

## The async verifier misses the performance gate

The extra verifier hop did not pay for itself. At one and two clients,
throughput fell and p95 rose against inline verification. At four
clients, the small paired throughput gains did not offset the higher
p95. The asynchronous path lost all six throughput and latency
comparisons to OpenZFS at each tested client count and open mode.
Keep the second hop off master.

| Workload | Clients | Inline MiB/s | Async MiB/s | OpenZFS MiB/s | Inline p95 ms | Async p95 ms | OpenZFS p95 ms |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Open/close | 1 | 140.3 | 114.5 | 222.2 | 1.470 | 2.105 | 0.998 |
| Open/close | 2 | 214.4 | 178.1 | 323.4 | 1.675 | 2.209 | 1.340 |
| Open/close | 4 | 232.5 | 246.1 | 382.7 | 2.656 | 2.756 | 2.199 |
| Preopened | 1 | 198.7 | 155.1 | 248.3 | 1.087 | 1.315 | 0.817 |
| Preopened | 2 | 284.8 | 263.0 | 414.4 | 1.389 | 1.574 | 1.167 |
| Preopened | 4 | 337.1 | 336.8 | 548.8 | 1.905 | 2.141 | 1.775 |

The table reports medians of six runs per cell. In the four-client
paired ratios, async throughput rose 3.6% with open/close and 1.6%
with preopened handles against inline verification. Paired p95 rose
4.7% and 11.4%. Against OpenZFS, async throughput lagged by 38.0% and
39.2%, with p95 higher by 22.6% and 26.5%. These are medians of paired
ratios, not ratios of the table medians.

Both TideFS arms ran the same CLI and transfer-worker binary. The async
arm added a separate verifier with two threads at one and two clients
and four threads at four clients. All arms ran in rotated order on the
same nine-vCPU Linux guest. Each batch read the first aligned 128 KiB from
sixteen deterministic 1 MiB files with `O_DIRECT`. All 108 timed batches
returned exact bytes with zero `EAGAIN` and passed read-only reopen.
Twelve separate routing traces each counted sixteen first-unit transfer
requests and sixteen seals. The traces verify transfer routing; they do
not time the verifier or establish that a production service is isolated.

Retain the owner's independent digest check. Do not spend another
promotion round tightening this verifier's production identity or
failure behavior unless a candidate can first remove the measured
handoff cost. This result leaves open a single-handoff design with a
separately justified integrity boundary, or faster equivalent hashing
without a second process. It does not characterize buffered reads or
write-side concurrency.

| Item | Revision or SHA-256 |
| --- | --- |
| Experimental runtime | `74f24d0f99a26faa09fdfed1bf2eceb244637e5f` |
| Benchmark fixture and analyzer | `572680aee99753977fb118cd165c336e5db6037a` |
| Common CLI | `5980cd288f7ddf277299593672e67d62ea1df0aa253515dd4f70be65d432da87` |
| Transfer worker and verifier binary | `55a07406ebb0c8b5d8daaa445abc73ea05716ccc046ecb39e30de257bee6e3ed` |
| Timing and routing rows | `955f326191a011ae79455b2f0d5eabd8411758095c2c07d576dd9e388563f3d5` |
| Validated summary | `5c8a905d46e1306ba74d9c4ab703737935931ec29cbabf024d90440b8f1c56fa` |

## Buffered unit windows

**Keep the four-unit carrier off master.** A wider request reduced host
submissions but did not meet the OpenZFS target. The pilot only handles
exact 1 MiB plain files. The portable lesson is that the owner can verify
a contiguous set of existing unit digests without reading the rest of the
object. Do not change the default FUSE window to enable this pilot.

| Item | Value |
| --- | --- |
| Experimental runtime on `experiment/host-authenticated-first-unit` | `202e5c241` |
| Mounted fixture on that branch | `e5a28cae6` |
| Shipped TideFS baseline | `635b547be` with the patch shipped in `886bc12ef` |
| Linux and OpenZFS | `7.0.0-44-generic`; tools `2.2.2-0ubuntu9.5`, module `2.4.1-1ubuntu5.1` |
| Workload | Eight distinct 1 MiB files, one buffered 1 MiB `pread` per file, exact bytes and export/reopen |
| Matched timing rows, SHA-256 | `590afeaa031587a450195ec09dd977909d28e8a1848aa31080e92b4a72ce24f1` |

Six rotated rounds compared the pilot against the shipped read-only
TideFS path and OpenZFS on disposable file-backed Pools. The pilot used
a writable, no-atime singleton mount with read-only handles. Its test
set the per-mount readahead to 512 KiB and restored it before export.
The baseline used its default. OpenZFS used 128 KiB records, BLAKE3,
and no compression or deduplication. No timing run used `strace`.

| Arm | MiB/s, median | Per-file p95, median |
| --- | ---: | ---: |
| Shipped TideFS | 197.60 | 4.835 ms |
| Hosted pilot, 512 KiB | 280.04 | 3.521 ms |
| OpenZFS | 757.95 | 1.480 ms |

Against the shipped baseline the paired throughput gain was 40%, and
p95 fell by 27%. The pilot remained 63% below OpenZFS throughput and its
p95 was 2.37× as high. In a separate six-round comparison on the same
pilot layout, increasing the hosted window from 128 to 512 KiB gained
14% throughput and cut p95 by 9%.

Separate traces checked all 64 single-unit transfers and all 16
four-unit transfers. Each transferred the selected receipt, header and
prefix, requested payload span, and footer and trailer. No unrequested
payload unit crossed the host interface. When the fixture damaged an
unselected unit, the first window returned exact bytes, the selected
window containing the damage returned `EIO`, and scrub reported that
chunk unreadable. When the fixture killed a stopped worker, the original
512 KiB FUSE request received a header-only `EIO`. Linux retried with
ordinary strict 4 KiB requests and returned exact bytes to the caller.
The fixture restored its modified byte and verified exact reopen.
