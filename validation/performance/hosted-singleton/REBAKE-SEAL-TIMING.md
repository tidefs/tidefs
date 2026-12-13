# Signed singleton rebake staging time

The data barrier was the largest member syscall in both staging seals.
The six predecessor reads were not the main I/O cost on this carrier.
This diagnostic does not measure application latency or qualify mounted
rebake.

## Workload

Build the release `tidefs-local-filesystem` test binary at
`tidefs/tidefs@641c913e3` and run
`signed_serial_rebake_reopens_only_the_selected_filesystem_root --nocapture --test-threads=1`.
For each run, attach a fresh 64 MiB preallocated ext4 file to a Linux
loop device and pass it as `TIDEFS_TEST_SIGNED_REBAKE_MEMBER`. The guest
ran Linux `7.0.0-44-generic`. Use the fixture's private two-slot host
roster with `TIDEFS_TEST_SIGNED_REBAKE_HOST_SLOTS=1`. Do not install the
read-stall preload for this timing. All 14 runs passed the fixture's exact
reopen checks for the selected file, snapshot and foreground guard data.

Alternate the order of plain and traced runs across seven pairs. The
fixture's `Instant` samples surround only the two seal calls, while the
owner is held. They do not measure acquisition or the entire owner
borrow. For the traced runs, use `strace -f -qq -yy -ttt -T -s 160` with
`pread64,pwrite64,pwritev,fdatasync,fsync,write,writev`. Count block-device
calls on the test thread between the seal markers. The focused suite
passed 18 tests; the injected barrier case was not part of this timing.
After rebasing onto the intervening Store and filesystem changes at
`tidefs/tidefs@caf1b0b50`, the focused suite and one fresh pair passed
again. The pair repeated the exact syscall sequence; its plain seal
times were 3.153 ms and 1.959 ms. It is not included in the seven-pair
summary below.

## Results

| Run | Dependency seal, plain (ms) | Successor seal, plain (ms) | Dependency seal, traced (ms) | Successor seal, traced (ms) |
| --- | ---: | ---: | ---: | ---: |
| 1 | 3.591 | 2.097 | 6.976 | 7.961 |
| 2 | 2.931 | 1.881 | 7.434 | 8.345 |
| 3 | 2.928 | 2.058 | 6.912 | 7.851 |
| 4 | 2.834 | 1.810 | 6.752 | 7.683 |
| 5 | 3.021 | 1.973 | 6.731 | 8.038 |
| 6 | 2.965 | 1.977 | 7.017 | 7.665 |
| 7 | 3.074 | 2.147 | 7.249 | 8.654 |
| Median | 2.965 | 1.977 | 6.976 | 7.961 |

Each trace showed the same order: six predecessor reads, one coalesced
append, one 96-byte tail read, one `fdatasync`, then one full prefix
readback. The predecessor reads checked the three selector slots, exact
root and receipt, and generation marker. The dependency prefix was
132,778 bytes; the successor prefix was 4,787 bytes. Neither fresh batch
reused an existing input.

| Stage | Six predecessor reads (µs) | Append (µs) | Tail read (µs) | Data barrier (µs) | Prefix readback (µs) | Barrier share |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Dependency seal | 332 | 92 | 64 | 1,959 | 72 | 77.6% |
| Successor seal | 338 | 61 | 58 | 1,723 | 58 | 76.3% |

Each entry is the median across traced runs. Barrier share is the median
per-run share of summed member syscall time. Do not subtract these
traced durations from the plain timings or attribute the remainder to
CPU: tracing changed wall time substantially. The result does not cover
cold physical media, concurrent mounts, sustained queue depth, power
loss or matched OpenZFS/Ceph performance.

The measurements favor keeping the live checks and targeting the
barrier wait, not adding read-ahead for this fixture. A worker cannot
remove the conflicting writer's wait if it holds the same append cursor.
Any independent landing range needs recoverable allocation authority;
[withholding a raw header](RAW-HEADER-LAST.md) did not provide it.

| Evidence | SHA-256 |
| --- | --- |
| Test binary | `ad5c62444f3696ddddcf3a7ed6977560470f10c0224cf806bfb485d13f6ef4b0` |
| Focused suite and loop timing log | `d019d5c0d5dc413170bc8fee39eba0b7ffa57b5e70c4092848e341d55d43dfb6` |
| Per-run attribution summary | `4e413a048747414a58cc10a25e0ddcab292cdfafbd522d760999d99af32f2575` |
| Seven trace checksums | `a2dd263fad24f1b4c5e261bb1378c530a492b842e5bdedb585b5c0d95033f4f6` |

## Hold the first dependency barrier on a mounted owner

An unrelated mounted read waited while the supervised rebake held the
owner at the first dependency seal. This is separate from the seal
timing above: it uses the saved private supervised fixture,
not the in-process two-seal comparison or a released rebake command.

On Linux `7.0.0-44-generic`, use the private CLI from
`tidefs/tidefs@ffe67e0db` on a fresh 128 MiB loop member, in a disposable
mount namespace with fresh `/run`. Seed and sync the sparse rebake file
and an unrelated guard file, take a snapshot, then export and mount
again. Open the guard with `O_DIRECT` before triggering rebake. Verify
that an equal 4 KiB guard read finishes with exact bytes before arming
the hold.

The private preload matches the exact loop-device descriptor and the
`PoolRuntime::stage_filesystem_replacement_dependencies` frame in the
pinned CLI stack. It stops before the first matching call enters libc.
The captured frame also identifies `LocalObjectStore::append_record_once`
and `File::sync_data`. This is a hold **before** the member's `fdatasync`,
not a measuring probe for kernel barrier latency. While held, issue the
same 4 KiB read on the already-open guard descriptor. In all four runs,
the reader reached `__fuse_simple_request` from `preadv` and did not
return during a 300 ms observation window.

| Ending | Runs | Foreground read and fresh read-only mount |
| --- | ---: | --- |
| Release the hold | 2/2 | The read returned exact bytes, the fixture installed its successor, and the successor reopened exactly. |
| Kill the owner before the barrier syscall | 2/2 | The blocked read failed, no rebake reply was emitted, and the exact predecessor reopened without an export flush. |

The retained snapshot identity and data, sparse file and guard matched on
reopen. The owner-cut case is not device or power loss. The trace locates
a wait in the mounted path; it does not separate dispatch delay from
owner-lock delay or bound a real barrier. It also does not test the
successor seal or prove isolation on another backing queue.

Do not treat idle admission or an available worker slot as protection
against this wait. The [deferred service budget](../../../docs/design/deferred-service-budget.md)
should refuse the optional seal on a contested route until there is a
credible blocking bound or proven isolation. To qualify a detached seal,
show that this disjoint read finishes while the exact same barrier is
held, then repeat the release and pre-selection cut without weakening
publication or buffer custody. No runtime or raw allocation change.

| Artifact | SHA-256 |
| --- | --- |
| Pinned CLI | `0610c80a75a8e4e707480799f9e026164b9a7749c305b18b258e16e128d303c5` |
| Private hold driver | `f1d115458ee03de20507422ae6a43ab71be4eacb06dc8c07a08896872de6486a` |
| Private preload source | `5436a3cef91344377793ed2a727d5e18d97e66a0aa77016c03d869fdf0c725d4` |
| Four-run summary | `c19ead208a09a459fce0ce70c061269fff4977a0d663b54c3270603a339e847b` |

## Keep an unrelated open read eligible during the hold

A private mounted comparison let an already-open, unrelated 256 KiB
read finish while the same first dependency barrier was held. It did
not detach the seal, release the Pool owner, or let a new read of the
inode being moved use its old detached view.

Use the single release-profile QA binary from `tidefs/tidefs@e21d77a06`
on Linux `7.0.0-44-generic`. It reuses the earlier private root-mount
opt-in to the attached detached-read path. Run both arms on fresh
128 MiB loop members in separate mount namespaces. The control withdraws
all views in the mounted dataset at rebake entry. The scoped arm
withdraws the moved inode's view under the same owner borrow and keeps
unrelated views. No new view is published during the hold. The barrier,
append cursor, verification, installation and publication are the same
in both arms.

Open the unrelated guard and the moved file before triggering rebake.
For each file, use a 256 KiB direct read of initialized data. Before the
hold, verify the expected bytes and observe a detached read admission for
both files. Hold the first dependency `fdatasync` before libc, using the
exact loop device and staging frame as above. Submit the guard read,
then the moved-file read. Check the returned guard bytes before allowing
close or releasing the hold. A blocked reader must reach
`__fuse_simple_request` from `preadv` and stay outstanding through a
300 ms observation window. The fixture checks the detached admission log
to distinguish completion from a fallback into the held owner.

| View withdrawal | Ending | Runs | Guard read during hold | Moved-file read during hold | Fresh read-only mount |
| --- | --- | ---: | --- | --- | --- |
| Whole dataset | Release | 2 | Waited | Waited | Exact successor |
| Whole dataset | Owner cut | 2 | Waited | Waited | Exact predecessor |
| Moved inode only | Release | 2 | Exact reply | Waited | Exact successor |
| Moved inode only | Owner cut | 2 | Exact reply | Waited | Exact predecessor |

Every release let the waiting reads finish with exact bytes. Every cut
killed the owner before the barrier syscall, failed the reads still in
FUSE, and emitted no rebake reply. The fresh mount checked the sparse
file, the unrelated guard, and the retained snapshot. An old fixture
ticket could not change the reopened member. These process cuts do not
simulate power loss.

The result narrows the dispatch question: this FUSE session can return
an eligible read without taking the held owner lock. It does not
qualify 4 KiB reads, fresh opens, close, writes, or progress while the
kernel queue itself is stalled. In an exploratory run the read digest
arrived but the reader did not exit while the hold remained; do not
count close as part of the read result. The detached admission used the
existing exact handle and pinned member checks, not a bypass for a
mutable or unclassified inode. Do not enable a release route from this
fixture. A production candidate must prove the affected inode set and
withdraw all affected views before issue; unknown effects or fencing
still need the existing broader withdrawal. Test that boundary on the
integrated carrier before claiming foreground isolation.

| Artifact | SHA-256 |
| --- | --- |
| Pinned QA CLI | `e75ab9065f9d9a790247ea67e8d77f08d39cfd4fd6240b2a970efde5369ae42e` |
| Private hold driver | `f44ab5dd39cd80fd74c1ffdb63655dbf5b0df145d48ec7e4b35e2b4413d5dc1e` |
| Private preload source | `1fc3a47610e089d1ee4be94434ea7d50fdcd32fa6e1854e9becb9192d6e59770` |
| Eight-run summary | `8a8846846d3e8c6ebb5aa35038be10dd5ec2834ca813c0957df8e31b6aa80864` |

## Close new detached admission at the final staged-root read

The signed rebake fixture clears the shared read-view table before
calling the selector path and keeps the Pool owner through install.
It does not revoke a read that already acquired its member pin.

On fresh 64 MiB Linux loop members, the fixture opened detached views
for the moved file and a guard in the primary dataset. It acquired the
guard pin before selection, then used the existing interposer to hold
the exact staged-root `pread64` before entering libc. At the hold, both
existing handle bindings refused new detached reads. The guard read
that already held a pin returned the exact 256 KiB before release and
before the first selector write. The two held runs and an unheld
control selected and reopened the successor, guard, and retained
snapshot exactly. Ten focused signed rebake tests also passed; the
injected dependency-barrier failure was not run.

This test uses the real member and shared filesystem owner, not a
mounted FUSE caller. It does not cover a hold during selector writes,
fenced republishing, power loss, or foreground latency. Mounted rebake
remains disabled.

| Artifact | Revision or SHA-256 |
| --- | --- |
| Loop test source | `tidefs/tidefs@69422fde6` |
| Optimized test binary | `39cdc75f7f64d5168df8c6e147aef9ee519a860823d5487682d4681c41517006` |
| Linux test log | `03b322ee460e28c39cbec47bc398b8e64123abddf27ada8df65992fc9f6d5a7f` |
| Member traces | `24e64d30e675cc24a8fff1eca88d95066279afdac1f2d7c68b0ecadd8e261411` |

## Refuse fresh views after uncertain publication

On fresh 64 MiB Linux loop members, the signed fixture exercised two
different failure points after withdrawing the shared view table:

| Fault | Member trace | Live owner |
| --- | --- | --- |
| Return `EIO` after the first normal selector write | The exact 80-byte write completed; the other normal copy was not written. | Publication was uncertain. Neither dataset could publish a fresh detached view. |
| Inject a Runtime-only finalization error | Both normal selector writes completed. | The Runtime required reopen even though the Store could still provide a detached source. Neither dataset could publish a fresh view. |

Two runs per fault and a no-fault control passed. The old
owner was dropped without clean close in the fault arms. Read-only
reopen selected the successor and verified its file, sibling guard,
and retained snapshot identity. Removing only the new open-read check
made the Runtime-only test fail: the old owner published a view again.
The ten focused signed-rebake tests passed; the separate injected
dependency-barrier case was not run. The same focused tests and five
loop cases passed again after rebasing over intervening intent changes.

These are observed reopen outcomes, not promises that a failed selector
write committed or survived power loss. This test exercises the shared
filesystem owner's read-view path, not FUSE reply behavior or foreground
latency. Mounted rebake remains disabled.

| Artifact | Revision or SHA-256 |
| --- | --- |
| Loop test source | `tidefs/tidefs@46404485b` |
| Optimized test binary | `7b1cd761bd966585112f4d9ff907d35b40d8672b082a422ef9b3af26776b63f1` |
| Linux test log | `bf0096adc3617e3c18de1a755bbf559237ae955e242fc67fd7eb151b49f6a323` |
| Member traces | `55e6420811f911e0ab5ab63b0e3b4911893c8d3c69f48da2e915c14944cfb1d8` |
| Regression reproduced without the check | `b3a6c73557e3eefb9ba3e18d659ecd7f1ba2aa716a5e2ab0a81909f46d6c1188` |
| Rebased repeat at `tidefs/tidefs@675cd898e` | `7c3491d452de4394269470147872f16457a52abe84ba24f3f98609d7e235d740` |

## Preserve detached views on a stale Pool capture

Run `signed_serial_rebake_refuses_after_foreground_fsync` on a fresh
64 MiB Linux loop member without a preload shim. The fixture pauses the
validator while a sibling filesystem completes `fsync`. The source
dataset still names its predecessor, but the Pool capture is stale.
The installer returns `StaleCapture` with unchanged member operation
counters, append frontier, and publication credit. Both detached views
return exact bytes, and cold reopen verifies the predecessor, retained
snapshot root, and sibling write. Removing only the pre-withdrawal capture
check made the same test find zero views instead of two. This tests the
signed installer and Pool, not production mounted dispatch.

The focused loop pair ran at `tidefs/tidefs@effbe79e9` with the change
and removal control applied. Log SHA-256:
`36707891c0340b74c6072434b558185c829064ecf426e949385312c5112b31bc`.
The broader file-backed signed suite passed 14 cases; its injected
staging-barrier error case was not run.

## Resolve the exported source under the read grant

Run `signed_serial_rebake_cold_quote_funds_both_seals_and_selection` on a
fresh 64 MiB Linux loop member. The fixture enters under the ordinary
exported Pool claim and receives only an inode ID for source resolution.
A metadata grant for the signed envelope but not the inode rows, and a
nomination absent from the manifest, both leave the selected root, append
frontier, and write count unchanged. A funded nomination resolves the
signed inode, then the fixture checks predecessor semantics and intent
replay before writing. Cold reopen verifies the selected successor, sparse
file bytes, and retained snapshot. Mounted dispatch and release CLI are
unchanged.

The loop test and the file-backed signed suite ran at
`tidefs/tidefs@f310a545b` with the nomination change applied. The suite
passed 14 cases; its injected staging-barrier error case was not run.
Log SHA-256: `ebfc92dd896f498a355776567c5c14f48217d432db190bf4e04e15d286d80001`.

## Refuse an exported move with a covered intent head

On a fresh 64 MiB Linux loop member, seal one raw intent entry already
covered by the selected filesystem root. Release the claim, then try the
move under a fresh exported claim. The first-write gate refuses without
changing the append frontier, marker credit, or selected root. The marked
`strace` interval contained no loop-member reads, writes, or syncs. A cold
read-only reopen still found the log entry, predecessor, exact sparse
file, and snapshot root. An absent-head control selected and reopened
the successor.

The focused loop pair and the file-backed signed suite ran at
`tidefs/tidefs@549d17285` with the gate applied. The suite passed 15 cases;
its injected staging-barrier error case was not run. The refusal interval
SHA-256 was `1be7180eab1cb7d6293433ffe127f9ecf5d303dae86d4dfd6fa80eddf54d3804`.
The interval excludes import and predecessor validation and is not a
bound on total offline admission time.

## Verify the exported predecessor before reserving receipts

The funded cold-quote fixture now validates the signed predecessor graph
with the original source read grant. On a fresh 64 MiB Linux loop member,
one content read covered the nominated chunk but not the predecessor
graph. With a full grant, corruption in the other chunk also refused.
Neither attempt changed the selected root, append frontier, write count,
or receipt reservation. After restoring the injected byte, the funded
control selected and reopened the successor, exact file, and snapshot.
This verifies the signed fixture, not an operator command.

The loop cases and the file-backed signed suite ran at
`tidefs/tidefs@e7a927076` with the change applied. The suite passed 15 cases;
its injected staging-barrier error case was not run. Log SHA-256:
`bf7f9807d852ac71b2af6a4c86777ce30b1adbea280734dc42bfdef7ccfe107c`.

## Refuse either source of orphan recovery

On fresh 64 MiB Linux loop members, the exported signed fixture refused
two cases. One had a derivative orphan-index record for a linked inode;
the receipt-reservation check issued no member calls in the marked
`strace` interval and spent no marker credit. The other had a committed
zero-link inode with the derivative index retired; validating the signed
predecessor refused without writing. Both retained the append frontier
and selected root. Cold read-only reopen preserved the exact side record
or zero-link row, respectively, and the sparse file and snapshot root.

Both loop cases and the file-backed suite passed at
`tidefs/tidefs@fd3d42314` with the change applied. The suite passed 17
cases; the injected staging-barrier case was not run. The orphan-index
refusal interval SHA-256 was
`09852427bf17e2521c2d1cc0153471eee6aad455461d6c5834843982c022029c`.

## Preserve the prepared inode floor across an exported move

On a fresh 64 MiB Linux loop member, an ordinary symlink create left a
prepared inode reservation above the signed next-inode counter. The
exported signed move selected the successor without replacing either the
reservation payload or its receipt. A read-only reopen verified the
unchanged signed counter, sparse file, symlink target, and snapshot root.
A writable reopen allocated a new regular file at the reservation floor.
A second read-only reopen verified that file's inode ID and the moved file.

The loop case and file-backed signed suite ran at
`tidefs/tidefs@561b97734` with the regression test applied. The suite passed
18 cases; the injected staging-barrier case was not run. Log SHA-256:
`af435c8be57d883772e72ea0a63aa01c13a55f33bbf398bb9b43d368f21b76ad`.

## Preserve selected reclaim debt across an exported move

On a fresh 64 MiB Linux loop member, a normal overwrite queued an old
chunk still reachable from a snapshot. The exported signed move selected
the successor. A read-only reopen verified the exact Pool reclaim index
reference, all its entries, and the old chunk's original receipt. An
ordinary writable drain kept that entry and chunk while the snapshot was
readable. After deleting the snapshot, an ordinary drain completed
logical retirement. A second cold reopen found neither the entry nor
the receipted chunk, and read the exact moved file. This does not measure
physical space return.

The loop case and file-backed signed suite ran at
`tidefs/tidefs@df48b772d` with the regression test applied. The suite passed
19 cases; the injected staging-barrier case was not run. Log SHA-256:
`06321ca8c445e7ae8f45c8e1923d86c902f06dfbd57fc284f6579943677b9819`.

## Identify the objects displaced by a move

On a fresh 64 MiB Linux loop member, the funded exported move nominated
the old chunk, layout and replaced metadata from its checked predecessor
without extra member operations. The test read both authenticated graphs
independently, with the successor read after cold reopen. Their exact
key difference matched the nominations, including object families. The
inherited chunk stayed in both graphs. The snapshot root and sparse file
were unchanged. This test did not select reclaim debt or retire objects.

The loop case and file-backed signed suite ran at
`tidefs/tidefs@90f80c911` with the test changes applied. The suite passed
19 cases; the injected staging-barrier case was not run. Log SHA-256:
`00c1655b56209fb554447260a0116339077c0620102d882bfe87bdba41fd4df8`.

## Check inherited reclaim pages before the marker

On a fresh 64 MiB Linux loop member, one-byte-short reclaim read credit
paid only for reading the selected index and refused before page reads.
Flipping one byte in the last inherited page exhausted the exact quoted
read credit and refused without a Pool write, marker debit, or frontier
advance. After restoring the byte, the exact grant selected the move.
Cold reopen verified the unchanged queue and snapshot and the exact file.

The loop case and file-backed tests ran at `tidefs/tidefs@f8c294194`
with the change applied. The signed suite passed 19 cases (one injected
staging-barrier case was not run); all nine focused reclaim tests passed.
Log SHA-256:
`436eb5ae2239fd5c0eeffd9448cd8ea551e0626c5b48daf9011054dd347c4c10`.

## Refuse a nonzero replay stop

On a 64 MiB Linux loop member, a nonzero incomplete header at the replay
frontier refused `OfflineRebake` admission. Read-only inspection recovered
the exact predecessor and frontier. Comparing all member bytes before and
after each open confirmed that neither wrote. Restoring the zero stop made
rebake admission succeed again. The test exercised retained Pool admission;
it did not run native admission or write an attempt inventory.

The file-backed control, funded marker test, and 19 signed rebake tests also
passed at `tidefs/tidefs@6636375af` with the change applied. The injected
staging-barrier case was not run. Log SHA-256:
`9713acc7409a381f14463abb03bcfe863d67f69e4577b2e875dcb90647f644eb`.

## Refuse a visible attempt before userspace recovery writes

On a 64 MiB Linux loop member, a complete test-only raw record at the
reserved inventory key refused ordinary writable and exported rebake Pool
admission. Read-only inspection recovered the exact predecessor and
frontier. Whole-image comparison found no changes after either refusal
or inspection. Ordinary Pool and raw Store puts also refused the key.
This did not exercise native admission, torn records, or attempt cleanup.

The file-backed case, funded marker test, 19 signed rebake tests, and
funded signed selection on a fresh loop member also passed at
`tidefs/tidefs@ac4d9a473` with the change applied. The injected staging-barrier
case was not run. Log SHA-256:
`c6893104bc6508d074e81fc277e18392004aa3c8eeed7ecef40a4a1ffba1ef6b`.

## Legacy userspace refuses guarded-format fixtures

On Linux, `legacy_writers_refuse_guarded_format_fixture_without_writes`
ran on a regular file and a 64 MiB loop block device. The test binary used
`tidefs/tidefs@d49d12a6f` with only the test added; the Pool and raw Store
admission code was unchanged. It isolated the label feature and raw header
checks, tried mixed labels and a lone surviving legacy label, and tried
label-free writable Store open. Whole-image BLAKE3 hashes matched before and
after each refusal. The legacy-format control recovered the expected root,
and the existing pending-deletion refusal test passed.

The unknown label bit, unfamiliar magic, and tail sentinel are fixture
bytes, not a production format or a valid guard. This run did not exercise
native admission, creation retries, or label-only administration. Log
SHA-256: `4b6328517f73a88d6234cef90684ef03e074bd97ea8025cb50993e9f01937177`.

The focused checks also passed on `tidefs/tidefs@37cd494be` in a temporary
QA copy. The unmodified baseline test target did not compile: ten unrelated
`begin_raw_named_retirement` test calls omitted the new argument. The QA copy
supplied `None` at those sites. No production code or retirement tests were
changed in the delivered commit. QA log SHA-256:
`b68338d254877689a0377213b37e858d1700e9b1d25a44781617a377a30c5010`.

The exact wire identities were then tested: label incompatibility bit 11,
the `TFSBLK3` raw header and its bound clear sector. On a regular file and
a 64 MiB Linux loop device, the current build and a pre-guard source build
refused writable Pool and raw Store opens without changing member bytes.
The label and raw-header gates were exercised independently, including mixed
copies, a lone legacy label, and a label-free Store. The legacy root control
still recovered. The older build used `tidefs/tidefs@d49d12a6f` with only
the test added; it was not a shipped binary. The current build used
`tidefs/tidefs@f4cc97b58` with this change applied and also passed the guarded
read-only checkpoint control. Rocq checked the independent refusal rule.
Neither run covers native admission or guarded writes.

Log SHA-256, current: `093e7a6c449a055324e1aa6854e9becbafbf218d878449b35efaa3b5bbe80634`.
Pre-guard: `97b8e48bc754b02e7fb7fec0c66bd03c006cd92f764e9546e6eae6bf5f6f2a44`.

## Recognize the guarded raw header without replay

On a regular file and a 64 MiB Linux loop device, the valid `TFSBLK3`
header and a checksum-damaged copy both refused retained writable, unbound
writable, and unbound read-only Store opens and bootstrap retry. Whole-image
BLAKE3 hashes matched before and after each refusal. Restoring the legacy
header recovered the exact object. The checked geometry test and legacy
refusal controls passed. No guard was interpreted or written by the Store.

The focused checks used `tidefs/tidefs@d2c1ed355` with the change applied.
The QA copy supplied the missing argument at the same ten unrelated
retirement test calls noted above. Log SHA-256:
`a780b15ea131c97562ded1c97cef26dbad720c4dc1cd24e05974193fcc383a65`.

## Read the rebake guard without opening the log

On a regular file and a 64 MiB Linux loop device, the retained raw Store
recognized `Clear`, `Preparing`, and `Armed` without admitting replay. Zero,
torn, foreign-member, and wrong-offset sectors refused, as did a damaged
raw header. Whole-image BLAKE3 hashes matched after each retained writable,
unbound writable, unbound read-only, and bootstrap refusal. Restoring the
legacy raw header recovered the original object. Decoder checks also
rejected checksummed invalid phase, revision and reserved-byte cases.

The focused checks used `tidefs/tidefs@4755c256b` with the change applied.
The QA copy supplied the missing argument at the same ten unrelated
retirement test calls noted above. Log SHA-256:
`2fe43eb62d42ac6bffb25dc0f1e417aac5016237525b441a85f432c98aa5e400`.
The run did not test a guard writer, physical power loss or rollback of a
valid old sector.

## Keep the admitted log end in detached reads

On a regular file and a 64 MiB Linux loop device, direct and leased Store
reads accepted a frame ending exactly at the retained test bound. They
refused a one-byte overrun of the full frame and of the header. The test
narrowed the in-memory end after a legacy open; it did not replay guarded
media. Guard refusal, legacy bootstrap, and lease-through-checkpoint
regression checks also passed. All eight focused invocations ran on
`tidefs/tidefs@af9e2acea` without the earlier retirement test adjustments.
Log SHA-256: `c91f36513c42e5a44ba61469341a873007f47611bd1578abc94937d7365ebe89`.

## Read a settled guarded prefix without writing

On a regular file and a 64 MiB Linux loop device, explicit identity-bound
inspection recovered the exact object, selected receipt and replay frontier
under a clear guard. It reported the log end separately from the whole
member length. A wrong identity, held guard, damaged span or receipt
selector, torn stop, and a frame whose declared end crossed the guard by
one byte all refused. Full-image hashes matched before and after each
open; a put through the successful read-only handle also refused. Ordinary
preflight and guarded refusal controls remained unchanged.

Nine focused invocations passed on `tidefs/tidefs@a00ba7722` with this
change applied. The fixture did not provision a guarded Pool or exercise
guarded checkpoints, native admission, or a guard writer. Log SHA-256:
`9386414cc10e1d550758bd5db6b94ab9b342529ea793258f6671a4b2e3e94d72`.

## Read a settled guarded checkpoint at the log boundary

On a regular file and a 64 MiB Linux loop device, explicit inspection
recovered the exact checkpointed object, selected receipt and active suffix.
A zero stop ending exactly at the guard passed. A stop one byte too large
for the active window refused even with room left below the guard. Split
span selectors, a descriptor in the guard, inventory metadata and a row
crossing the guard, an out-of-range active window, and a serial seal all
refused. Whole-member hashes matched before and after each open.

Twelve focused invocations passed on `tidefs/tidefs@c08e6c1cd` with this
change applied. The fixture used the existing checkpoint wire encoders;
it did not publish a guarded checkpoint or qualify physical guard writes.
Log SHA-256: `056eb250153d89765f4c781069cdcf97dcab56f5d7f27ade72808ce80fd661cf`.

## Observe guard geometry on a retained Linux descriptor

Two read-only 64 MiB Linux loop mappings reported 512-byte logical and
physical units and zero alignment offset. The probe returned the guard
range translated by the aligned mapping's 4 KiB backing offset. It refused
the second mapping, which started 512 bytes into its backing file. It also
refused a regular-file descriptor and a mismatched capacity. Both backing
image hashes were unchanged. This test checks a Linux observation, not
physical write isolation or durability.

Four focused checks passed at `tidefs/tidefs@a8c95cfd2`. Log SHA-256:
`75515c54f159d468a9181b1285d5eb4fac0cd8a819ec9d497b790a2d156e692f`.

## Refuse guarded members in offline label administration

On a regular file and a 64 MiB Linux loop device, ordinary and forced
offline export, destroy, and zeroing refused guarded fixtures without
changing any member bytes. The labels deliberately used legacy-compatible
features. Zeroing also refused with both labels blank, and destroy refused
when the raw magic remained but its checksum was damaged. Legacy forced
export and redundant-label destroy controls passed.

Seven focused checks passed on the rebased change at
`tidefs/tidefs@4fb6797f2`. The Rocq model checks that raw-format refusal
overrides valid label authority. This is not a test of older shipped binaries or
physical power cuts. Log SHA-256:
`8e012341261a080f81e8fc4e417a78a01a4b90fb4c11f6fe706f4e63f293bc9f`.

## Refuse partial guarded creation before any legacy write

On a regular file and a 64 MiB Linux loop device, ordinary create and
`--zero` refused two unlabeled fixtures: a valid guarded raw header with
a missing guard, and a recognizable guard with no raw header. Whole-member
hashes matched after each refusal. Clean legacy creation and retry from one
valid discovery label still passed.

Seven focused checks passed on the rebased change at
`tidefs/tidefs@7f0c122ea`. Rocq checked
`GuardedCreatePublication.orphan_guard_is_not_blank`.
The test does not detect loss of both signatures or qualify guard writes.
Log SHA-256: `9e0b1fd9c255431a6eabb79648e6ffbef9b183b696e51afc237389cb646e534a`.

## Verify the exact initial guarded Store prefix

On a regular file and a 64 MiB Linux loop device, the retained-descriptor
check verified the exact initial guard and Store bytes. A wrong identity,
later clear revision, damaged span or receipt selector, zeroing witness,
changed marker trailer, or nonzero final byte of the stop each caused
refusal. Whole-member hashes matched after success and after each refusal.

Fourteen focused checks passed at `tidefs/tidefs@2fde687f4` with this
change applied. Rocq checked the required observations independently. The
fixture seeded the marker through the legacy Store and encoded the guard
separately. It did not publish labels, verify fixed-region roots, or run a
guarded writer. Log SHA-256:
`bc2e02dd3d86fe493106fd99a96e031d7a16493269f8f0cddc0712d5126d4aec`.

## Verify the initial guarded singleton label publication cut

On a regular file and a 64 MiB Linux loop device, the retained-descriptor
check distinguished a trailing-only initial publication from two exact
labels. It refused leading-only and unlabeled images, a wrong expected Pool
name, damage in either root representation, and unexpected bytes in a root
gap or either label-owned range. Whole-member hashes matched after every
inspection. The legacy creator supplied the initial Store and roots; the
fixture supplied the guarded header, sector, and labels.

Ten focused checks passed at `tidefs/tidefs@f2d49c804` with this change
applied. Rocq checked the prerequisites for both positive observations.
The run did not exercise a guarded writer or a power cut. Log SHA-256:
`fa8591be3a5d6a47092f5434d0e7caa0bcad26581f19cd7bc7b5130af588635c`.

## Refuse offline label administration when an orphan guard survives

On a regular file and a 64 MiB Linux loop device, offline export and
destroy refused when the raw header was blank and the guard magic survived
with a damaged checksum. Forced export, zeroing destroy, and zeroing
resume without labels also refused. In every refusal the whole-member
hash stayed unchanged. Label-only export succeeded with the guard absent.

Nine focused checks passed at `tidefs/tidefs@404822a21` with this change
applied. Rocq checked that legacy label authority cannot override this
fence. The run did not exercise a physical power cut. Log SHA-256:
`d3f323431c219f91144263dbf1db2f6887d3c8816d54c51271b801bcb7ca18b2`.

## Distinguish funded append from exact restage

A successful staging call does not prove that the funded append ran.
On Linux `7.0.0-44-generic`, the focused Store test
`replacement_staging_refuses_authority_renewal` passed on a regular
file and on two fresh 64 MiB loop members. Both loop traces showed the
same member calls between the test's `rebake-window` markers. Build the
release test binary for `tidefs-local-object-store` and supply the fresh
loop device in `TIDEFS_TEST_REPLACEMENT_WINDOW_MEMBER`. Trace
`pread64,pwrite64,pwritev,fdatasync,fsync,write,writev` with member fd
annotations. Count only the exact loop-device calls in each window.

| Staging case | Member reads | Member writes | Data barriers |
| --- | ---: | ---: | ---: |
| Insufficient predecessor-read credit | 0 | 0 | 0 |
| One byte short of the append debit | 6 | 0 | 0 |
| Fresh funded pair | 8 | 1 | 1 |
| Fresh pair plus exact reuse | 14 | 1 | 1 |
| Would renew receipt generation | 6 | 0 | 0 |
| All-existing exact restage | 9 | 0 | 1 |
| Would cross the raw append window | 6 | 0 | 0 |

The six authority reads were three selector slots, the selected receipt
and root, and the generation marker. Both append cases issued one
positioned write including the terminal header, checked its 96-byte
end, called `fdatasync`, then reread exactly the prefix written. The
mixed case also read the reused pair before and after the append; its
receipt and birth stayed unchanged. The all-existing case used one
standalone `fdatasync` with no change to receipt generation or frontier.
No observed staging window repaired a selector or entered a broader
append. Reopen recovered the same selected predecessor and exact staged
receipts. This is diagnostic Store evidence, not mounted progress or a
bound on barrier time.

For scoped read admission, bind to the funded issue of **all-new** pairs,
not the public staging return. Keep reuse on the existing serial path.
Do not enable a mounted caller based on this evidence.

| Pinned artifact | Revision or SHA-256 |
| --- | --- |
| Tested source | `tidefs/tidefs@a3cda6f69` |
| Release test binary | `ffc02bcaea1f871e7f72173599cdcdc0e568213026265d8d87b46af71cb0692c` |
| Trace summary | `a2ff8b9ce39a19d77a6c45ae1a7b6e184fed1f45cc4dfc0fc6b49d96e9ef5007` |
